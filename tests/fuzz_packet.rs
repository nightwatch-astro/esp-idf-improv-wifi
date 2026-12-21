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
//! - `parse_string_list` and `parse_rpc_command` agree with an independent
//!   decoder on arbitrary bytes, and decode every valid encoding exactly;
//! - after a known request followed by any input, the handler answers the
//!   known request with the exact reply, everything it wrote is a sequence of
//!   whole frames, and `state()`/`error()` equal the last state/error packet sent.

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use common::{command_frame, error_packet, result_packet, state_packet, string_payload, Session};
use esp_idf_improv_wifi::packet::{
    build_packet, parse_rpc_command, parse_string_list, PacketParser,
};
use esp_idf_improv_wifi::{
    Command, ImprovError, ImprovState, ImprovWifiBuilder, PacketType, WifiNetwork, HEADER,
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

/// Reference decoder for length-prefixed strings, as raw bytes.
fn reference_string_list(mut data: &[u8]) -> Option<Vec<&[u8]>> {
    let mut list = Vec::new();
    while let Some((&len, rest)) = data.split_first() {
        let len = usize::from(len);
        if rest.len() < len {
            return None;
        }
        let (string, tail) = rest.split_at(len);
        list.push(string);
        data = tail;
    }
    Some(list)
}

/// On arbitrary bytes both parsers accept exactly what the reference decoder
/// accepts, with the same decoded values.
#[test]
fn fuzz_rpc_parsers_agree_with_reference() {
    bolero::check!()
        .with_iterations(ITERATIONS)
        .for_each(|bytes: &[u8]| {
            let expected_list = reference_string_list(bytes).and_then(|list| {
                list.into_iter()
                    .map(|s| String::from_utf8(s.to_vec()).ok())
                    .collect::<Option<Vec<String>>>()
            });
            assert_eq!(parse_string_list(bytes).ok(), expected_list);

            let expected_rpc = match bytes {
                [cmd] => Command::try_from(*cmd).ok().map(|c| (c, Vec::new())),
                [cmd, len, rest @ ..] if usize::from(*len) <= rest.len() => Command::try_from(*cmd)
                    .ok()
                    .map(|c| (c, rest[..usize::from(*len)].to_vec())),
                _ => None,
            };
            assert_eq!(parse_rpc_command(bytes).ok(), expected_rpc);
        });
}

/// Valid encodings always decode to the strings they were built from, with
/// trailing bytes after the RPC payload ignored.
#[test]
fn fuzz_rpc_parsers_decode_valid_encodings() {
    bolero::check!()
        .with_type::<(u8, Vec<String>, Vec<u8>)>()
        .with_iterations(ITERATIONS)
        .for_each(|(command, strings, trailing)| {
            let command = Command::try_from(command % 5 + 1).unwrap();
            let mut kept: Vec<String> = Vec::new();
            let mut encoded_len = 0;
            for s in strings {
                let s: String = s.chars().take(10).collect();
                if encoded_len + 1 + s.len() > 200 {
                    break;
                }
                encoded_len += 1 + s.len();
                kept.push(s);
            }
            let refs: Vec<&str> = kept.iter().map(String::as_str).collect();
            let payload = string_payload(&refs);
            assert_eq!(parse_string_list(&payload), Ok(kept.clone()));

            let mut data = vec![command as u8, u8::try_from(payload.len()).unwrap()];
            data.extend(&payload);
            data.extend(trailing);
            assert_eq!(parse_rpc_command(&data), Ok((command, payload)));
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

            // Two known requests first, so a handler that ignores commands fails.
            let mut input = command_frame(Command::RequestCurrentState, &[]);
            input.extend(command_frame(Command::GetDeviceInfo, &[]));
            input.extend(packets.iter().take(8).flat_map(client_frame));
            let out = session.send(&input);

            assert_eq!(
                out[..4],
                [
                    error_packet(ImprovError::None),
                    state_packet(ImprovState::Ready),
                    error_packet(ImprovError::None),
                    result_packet(
                        Command::GetDeviceInfo,
                        &["Nightwatch", "1.0.0", "ESP32-S3", "Safety Monitor"]
                    ),
                ]
            );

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
        });
}
