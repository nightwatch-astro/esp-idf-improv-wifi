// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Bolero harnesses for the packet parser, the RPC parsers, and the handler.
//!
//! Under `cargo test`/`cargo nextest` each harness replays its corpus and runs
//! a bounded number of random inputs. `cargo bolero test <name>` fuzzes it
//! without that bound.
//!
//! Invariants:
//! - nothing panics on arbitrary bytes;
//! - a packet the parser emits is a contiguous, re-encodable slice of its input;
//! - `parse_string_list` is canonical: `Ok` means re-encoding gives the input;
//! - after any input, everything the handler wrote is a sequence of whole
//!   frames, and `state()`/`error()` equal the last state/error packet sent.

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use common::{parse_frames, Session};
use esp_idf_improv_wifi::packet::{
    build_packet, parse_rpc_command, parse_string_list, PacketParser,
};
use esp_idf_improv_wifi::{
    ImprovError, ImprovState, ImprovWifiBuilder, PacketType, WifiNetwork, HEADER,
};

const ITERATIONS: usize = 300;
/// Bound on the bytes bolero draws per input, so each iteration stays small.
const MAX_INPUT_LEN: usize = 256;

#[test]
fn fuzz_packet_parser_arbitrary_bytes() {
    bolero::check!()
        .with_iterations(ITERATIONS)
        .for_each(|bytes: &[u8]| {
            let mut parser = PacketParser::new();
            for &byte in bytes {
                if let Some(packet) = parser.feed(byte) {
                    let frame = build_packet(packet.packet_type, &packet.data);
                    assert!(
                        bytes.windows(frame.len()).any(|w| w == frame),
                        "emitted packet is not in the input"
                    );
                }
            }
        });
}

/// Arbitrary bytes rarely form a valid frame, so wrap one in garbage.
/// The garbage has no `I` (the header's first byte), so the frame must be found.
#[test]
fn fuzz_packet_parser_frame_in_garbage() {
    bolero::check!()
        .with_type::<(Vec<u8>, u8, Vec<u8>)>()
        .with_iterations(ITERATIONS)
        .for_each(|(garbage, kind, data)| {
            let packet_type = PacketType::try_from(kind % 4 + 1).unwrap();
            let data = &data[..data.len().min(255)];
            let mut stream: Vec<u8> = garbage
                .iter()
                .map(|&b| if b == HEADER[0] { b'H' } else { b })
                .collect();
            stream.extend(build_packet(packet_type, data));

            let got = PacketParser::new().feed_all(&stream).unwrap();

            assert_eq!(got.packet_type, packet_type);
            assert_eq!(got.data, data);
        });
}

#[test]
fn fuzz_rpc_parsers() {
    bolero::check!()
        .with_iterations(ITERATIONS)
        .for_each(|bytes: &[u8]| {
            if let Ok((_, payload)) = parse_rpc_command(bytes) {
                assert!(payload.len() <= bytes.len());
            }
            if let Ok(strings) = parse_string_list(bytes) {
                let again: Vec<u8> = strings
                    .iter()
                    .flat_map(|s| std::iter::once(u8::try_from(s.len()).unwrap()).chain(s.bytes()))
                    .collect();
                assert_eq!(again, bytes);
            }
        });
}

/// One generated client packet: `(kind, command, length skew, strings)`.
type ClientPacket = (u8, u8, u8, Vec<String>);

fn client_frame((kind, command, skew, strings): &ClientPacket) -> Vec<u8> {
    let packet_type = match kind % 6 {
        0 => PacketType::CurrentState,
        1 => PacketType::ErrorState,
        2 => PacketType::RpcResult,
        _ => PacketType::RpcCommand,
    };
    let payload: Vec<u8> = strings
        .iter()
        .take(4)
        .flat_map(|s| {
            let s: String = s.chars().take(10).collect();
            std::iter::once(u8::try_from(s.len()).unwrap())
                .chain(s.into_bytes())
                .collect::<Vec<_>>()
        })
        .collect();
    // Command 0..=7 covers every known command and some unknown ones; a
    // non-zero skew declares more payload than is present.
    let declared = u8::try_from(payload.len()).unwrap() + skew % 4 / 3;
    let mut data = vec![command % 8, declared];
    data.extend(payload);
    build_packet(packet_type, &data)
}

#[test]
fn fuzz_handler_output_is_whole_frames_matching_state() {
    bolero::check!()
        .with_type::<Vec<ClientPacket>>()
        .with_max_len(MAX_INPUT_LEN)
        .with_iterations(ITERATIONS)
        .for_each(|packets| {
            let builder = ImprovWifiBuilder::new(common::device_info())
                .redirect_url("http://nightwatch.local")
                .on_connect(|ssid, _| {
                    if ssid.len() % 2 == 0 {
                        Ok("http://x".into())
                    } else {
                        Err(())
                    }
                })
                .on_scan(|| {
                    vec![WifiNetwork {
                        ssid: "n".into(),
                        rssi: -1,
                        auth_required: true,
                    }]
                })
                .on_hostname(|arg| Ok(arg.unwrap_or("host").to_owned()));
            let mut session = Session::new(builder);

            let input: Vec<u8> = packets.iter().take(8).flat_map(client_frame).collect();
            let out = session.send(&input);

            let last_state = out
                .iter()
                .rev()
                .find(|p| p.packet_type == PacketType::CurrentState);
            let last_error = out
                .iter()
                .rev()
                .find(|p| p.packet_type == PacketType::ErrorState);
            for p in &out {
                match p.packet_type {
                    PacketType::CurrentState => {
                        assert!(ImprovState::try_from(p.data[0]).is_ok() && p.data.len() == 1);
                    }
                    PacketType::ErrorState => {
                        assert!(ImprovError::try_from(p.data[0]).is_ok() && p.data.len() == 1);
                    }
                    PacketType::RpcResult => {}
                    PacketType::RpcCommand => panic!("device sent a client-only packet"),
                }
            }
            assert_eq!(
                session.handler.state(),
                last_state.map_or(ImprovState::Ready, |p| ImprovState::try_from(p.data[0])
                    .unwrap())
            );
            assert_eq!(
                session.handler.error(),
                last_error.map_or(ImprovError::None, |p| ImprovError::try_from(p.data[0])
                    .unwrap())
            );
            // The output is also well-formed when parsed afresh.
            let _ = parse_frames(&session.wire.take_output());
        });
}
