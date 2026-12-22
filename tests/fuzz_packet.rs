// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Bolero harnesses for the packet parser, the RPC parsers, and the handler.
//!
//! Each harness body is a plain function. Under `cargo test`/`cargo nextest`
//! (PR runs) a `replay_*` test feeds it a fixed, committed input list, so the
//! run is deterministic, and a `fuzz_*` test runs `bolero::check!` with
//! `with_iterations(0)`: it replays only files in bolero's corpus directory and
//! draws no random input. `cargo bolero test fuzz_<name>` fuzzes the same body
//! without that bound (the bolero setting overrides `with_iterations`).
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
    build_packet, parse_rpc_command, parse_string_list, PacketParser, RawPacket,
};
use esp_idf_improv_wifi::{
    Command, ImprovError, ImprovState, ImprovWifiBuilder, PacketType, WifiNetwork, HEADER,
};

/// Random inputs per `fuzz_*` test on PR runs: none. Random exploration is
/// left to `cargo bolero test`.
const ITERATIONS: usize = 0;
/// A valid frame: `CurrentState` carrying state `0x02`, checksum `0xE2`.
const KNOWN_FRAME: [u8; 11] = [
    0x49, 0x4D, 0x50, 0x52, 0x4F, 0x56, 0x01, 0x01, 0x01, 0x02, 0xE2,
];
/// Bound on the bytes bolero draws per input, so each iteration stays small.
const MAX_INPUT_LEN: usize = 256;

/// Feed `bytes` to a parser; return every packet it emits after checking each
/// is a contiguous, re-encodable slice of the input.
fn check_packet_parser(bytes: &[u8]) -> Vec<RawPacket> {
    let mut parser = PacketParser::new();
    let mut emitted = Vec::new();
    for &byte in bytes {
        if let Some(packet) = parser.feed(byte) {
            let frame = build_packet(packet.packet_type, &packet.data);
            assert!(
                bytes.windows(frame.len()).any(|w| w == frame),
                "emitted packet is not in the input"
            );
            emitted.push(packet);
        }
    }
    emitted
}

#[test]
fn fuzz_packet_parser_arbitrary_bytes() {
    bolero::check!()
        .with_iterations(ITERATIONS)
        .for_each(|bytes: &[u8]| {
            check_packet_parser(bytes);
        });
}

#[test]
fn replay_packet_parser_corpus() {
    let state = RawPacket {
        packet_type: PacketType::CurrentState,
        data: vec![0x02],
    };
    let mut bad_checksum = KNOWN_FRAME;
    bad_checksum[10] ^= 1;
    let mut after_garbage = vec![0x00, 0x49, 0x49, 0x4D, 0xFF];
    after_garbage.extend(KNOWN_FRAME);
    let mut twice = KNOWN_FRAME.to_vec();
    twice.extend(KNOWN_FRAME);

    // (input, packets the parser must emit)
    let corpus: [(&[u8], Vec<RawPacket>); 8] = [
        (&[], vec![]),
        (&[0xFF; 32], vec![]),
        (&HEADER, vec![]),
        (&KNOWN_FRAME[..10], vec![]),
        (&bad_checksum, vec![]),
        (&KNOWN_FRAME, vec![state.clone()]),
        (&after_garbage, vec![state.clone()]),
        (&twice, vec![state.clone(), state]),
    ];
    for (input, expected) in corpus {
        assert_eq!(check_packet_parser(input), expected, "input {input:02X?}");
    }
}

/// Arbitrary bytes rarely form a valid frame, so wrap one in garbage.
/// The garbage has no `I` (the header's first byte), so the frame must be found.
fn check_frame_in_garbage(garbage: &[u8], kind: u8, data: &[u8]) {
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
}

#[test]
fn fuzz_packet_parser_frame_in_garbage() {
    bolero::check!()
        .with_type::<(Vec<u8>, u8, Vec<u8>)>()
        .with_iterations(ITERATIONS)
        .for_each(|(garbage, kind, data)| check_frame_in_garbage(garbage, *kind, data));
}

#[test]
fn replay_packet_parser_frame_in_garbage_corpus() {
    // Garbage of every type value, with and without `I`, empty and maximal data.
    let corpus: [(&[u8], u8, Vec<u8>); 6] = [
        (&[], 0, vec![]),
        (&[0x00, 0xFF], 1, vec![0x02]),
        (&[0x49, 0x49, 0x4D, 0x50], 2, vec![0x01, 0x02, 0x03]),
        (&HEADER, 3, vec![0xAA; 255]),
        (&[0x49; 20], 4, vec![0x49; 40]),
        (&[0x01], 7, vec![0x00; 300]),
    ];
    for (garbage, kind, data) in &corpus {
        check_frame_in_garbage(garbage, *kind, data);
    }
}

/// A stream of one frame between runs of bytes that cannot start a frame, fed in
/// chunks cut at arbitrary points, yields the same single packet as one unbroken feed:
/// the parser keeps its state across `feed_all` calls. Exactly one chunk reports it.
fn check_split_invariance(before: &[u8], kind: u8, data: &[u8], after: &[u8], cuts: &[u16]) {
    let packet_type = PacketType::try_from(kind % 4 + 1).unwrap();
    let data = &data[..data.len().min(255)];
    let no_header_start = |bytes: &[u8]| -> Vec<u8> {
        bytes
            .iter()
            .map(|&b| if b == HEADER[0] { b'H' } else { b })
            .collect()
    };
    let mut stream = no_header_start(before);
    stream.extend(build_packet(packet_type, data));
    stream.extend(no_header_start(after));

    let mut cuts: Vec<usize> = cuts
        .iter()
        .map(|&c| usize::from(c) % (stream.len() + 1))
        .collect();
    cuts.sort_unstable();
    let mut chunks = Vec::new();
    let mut start = 0;
    for cut in cuts {
        chunks.push(&stream[start..cut]);
        start = cut;
    }
    chunks.push(&stream[start..]);

    let whole = PacketParser::new().feed_all(&stream);
    assert_eq!(
        whole,
        Some(RawPacket {
            packet_type,
            data: data.to_vec()
        })
    );

    let mut parser = PacketParser::new();
    let found: Vec<RawPacket> = chunks
        .iter()
        .filter_map(|chunk| parser.feed_all(chunk))
        .collect();
    assert_eq!(
        found,
        vec![whole.unwrap()],
        "chunk lengths {:?}",
        chunks.iter().map(|c| c.len()).collect::<Vec<_>>()
    );
}

#[test]
fn fuzz_packet_parser_split_invariance() {
    bolero::check!()
        .with_type::<(Vec<u8>, u8, Vec<u8>, Vec<u8>, Vec<u16>)>()
        .with_iterations(ITERATIONS)
        .for_each(|(before, kind, data, after, cuts)| {
            check_split_invariance(before, *kind, data, after, cuts);
        });
}

#[test]
fn replay_packet_parser_split_invariance_corpus() {
    // Cuts inside the header, the version, the length, the data and the checksum,
    // at both ends, and many cuts at once.
    let every_byte: Vec<u16> = (0..20).collect();
    check_split_invariance(&[], 0, &[], &[], &[]);
    check_split_invariance(&[], 1, &[0x02], &[], &[3]);
    check_split_invariance(&[0x00, 0xFF], 2, &[0x01, 0x02, 0x03], &[0x00], &[8, 10]);
    check_split_invariance(&[], 3, &[0xAA; 255], &[], &[0, 6, 7, 8, 9]);
    check_split_invariance(&[0x49, 0x49], 4, &[0x49; 5], &[0x01, 0x02], &every_byte);
    check_split_invariance(&[0x01], 7, &[0x00; 300], &[], &[u16::MAX]);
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
fn check_rpc_parsers_agree_with_reference(bytes: &[u8]) {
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
}

#[test]
fn fuzz_rpc_parsers_agree_with_reference() {
    bolero::check!()
        .with_iterations(ITERATIONS)
        .for_each(check_rpc_parsers_agree_with_reference);
}

#[test]
fn replay_rpc_parsers_corpus() {
    let corpus: [&[u8]; 12] = [
        &[],
        &[0x01],
        &[0x00],
        &[0x02, 0x00],
        &[0x01, 0x05, 0x02, b'a', b'b'],
        &[0x01, 0x04, 0x02, b'a', b'b', 0x00, 0xEE],
        &[0x01, 0x02, 0x02, b'a'],
        &[0x02, b'a', b'b', 0x01, b'c'],
        &[0x02, b'a'],
        &[0x01, 0xFF, 0xFE],
        &[0x03, b'x', b'y', b'z'],
        &[0x09, 0x00],
    ];
    for input in corpus {
        check_rpc_parsers_agree_with_reference(input);
    }

    // Known answers, so a parser that rejects everything fails here.
    assert_eq!(
        parse_string_list(&[0x02, b'a', b'b', 0x01, b'c']),
        Ok(vec!["ab".to_owned(), "c".to_owned()])
    );
    assert_eq!(
        parse_rpc_command(&[0x01, 0x04, 0x02, b'a', b'b', 0x00, 0xEE]),
        Ok((Command::WifiSettings, vec![0x02, b'a', b'b', 0x00]))
    );
}

/// Valid encodings always decode to the strings they were built from, with
/// trailing bytes after the RPC payload ignored.
fn check_rpc_parsers_decode_valid_encoding(command: u8, strings: &[String], trailing: &[u8]) {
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
}

#[test]
fn fuzz_rpc_parsers_decode_valid_encodings() {
    bolero::check!()
        .with_type::<(u8, Vec<String>, Vec<u8>)>()
        .with_iterations(ITERATIONS)
        .for_each(|(command, strings, trailing)| {
            check_rpc_parsers_decode_valid_encoding(*command, strings, trailing);
        });
}

#[test]
fn replay_rpc_valid_encodings_corpus() {
    let strings = |list: &[&str]| list.iter().map(|s| (*s).to_owned()).collect::<Vec<_>>();
    let corpus: [(u8, Vec<String>, Vec<u8>); 6] = [
        (0, vec![], vec![]),
        (0, strings(&["ssid", "pass"]), vec![]),
        (1, strings(&["", "x"]), vec![0xAA, 0xBB]),
        (4, strings(&["a-very-long-string-to-truncate"]), vec![0x00]),
        (7, strings(&["h\u{e9}llo", "w\u{f6}rld"]), vec![]),
        (2, vec!["abcdefghij".to_owned(); 30], vec![0xFF; 8]),
    ];
    for (command, strings, trailing) in &corpus {
        check_rpc_parsers_decode_valid_encoding(*command, strings, trailing);
    }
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

/// After two known requests, send `packets`; see the module invariants.
fn check_handler_output_is_whole_frames_matching_state(packets: &[ClientPacket]) {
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
}

#[test]
fn fuzz_handler_output_is_whole_frames_matching_state() {
    bolero::check!()
        .with_type::<Vec<ClientPacket>>()
        .with_max_len(MAX_INPUT_LEN)
        .with_iterations(ITERATIONS)
        .for_each(|packets| check_handler_output_is_whole_frames_matching_state(packets));
}

#[test]
fn replay_handler_corpus() {
    let strings = |list: &[&str]| list.iter().map(|s| (*s).to_owned()).collect::<Vec<_>>();
    // `(kind, command, skew, strings)`: kind 3.. is an RPC command, command 1..=5
    // is known, skew 3 declares one byte more than present.
    let corpus: [Vec<ClientPacket>; 6] = [
        vec![],
        vec![(3, 1, 0, strings(&["even", "pw"]))],
        vec![(3, 1, 0, strings(&["odd", "pw"]))],
        vec![
            (3, 4, 0, vec![]),
            (3, 5, 0, strings(&["name"])),
            (3, 5, 0, vec![]),
        ],
        vec![
            (3, 2, 3, vec![]),
            (3, 0, 0, vec![]),
            (3, 7, 0, vec![]),
            (3, 1, 3, strings(&["x"])),
        ],
        vec![
            (0, 1, 0, vec![]),
            (1, 2, 0, vec![]),
            (2, 3, 0, vec![]),
            (4, 3, 0, vec![]),
            (5, 2, 0, vec![]),
        ],
    ];
    for packets in &corpus {
        check_handler_output_is_whole_frames_matching_state(packets);
    }
}
