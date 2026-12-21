use crate::types::{Command, PacketType};
use crate::{HEADER, MAX_DATA_LENGTH, PROTOCOL_VERSION};

/// Error returned when parsing a packet or RPC payload fails.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("parse error: {0}")]
pub struct ParseError(pub &'static str);

/// A parsed Improv serial packet.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RawPacket {
    pub packet_type: PacketType,
    pub data: Vec<u8>,
}

/// Incremental packet parser that accumulates bytes and emits complete packets.
///
/// Handles header synchronization, checksum validation, and partial packet
/// reassembly. Feed bytes one at a time via [`PacketParser::feed`] or in bulk via [`PacketParser::feed_all`].
pub struct PacketParser {
    buf: Vec<u8>,
    state: ParseState,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ParseState {
    /// Scanning for header byte at position 0..6.
    Header(usize),
    /// Reading version byte.
    Version,
    /// Reading type byte.
    Type,
    /// Reading length byte.
    Length,
    /// Reading data bytes (remaining count).
    Data(usize),
    /// Reading checksum byte.
    Checksum,
}

impl PacketParser {
    #[must_use]
    pub fn new() -> Self {
        Self {
            buf: Vec::with_capacity(HEADER.len() + 3 + MAX_DATA_LENGTH + 1),
            state: ParseState::Header(0),
        }
    }

    /// Reset parser state, discarding any partial packet.
    pub fn reset(&mut self) {
        self.buf.clear();
        self.state = ParseState::Header(0);
    }

    /// Feed a single byte into the parser.
    ///
    /// Returns `Some(RawPacket)` when a complete, valid packet has been parsed.
    /// Returns `None` if more bytes are needed or the byte was discarded.
    pub fn feed(&mut self, byte: u8) -> Option<RawPacket> {
        match self.state {
            ParseState::Header(pos) => {
                if byte == HEADER[pos] {
                    self.buf.push(byte);
                    if pos + 1 == HEADER.len() {
                        self.state = ParseState::Version;
                    } else {
                        self.state = ParseState::Header(pos + 1);
                    }
                } else {
                    // Resync: check if this byte starts a new header
                    self.buf.clear();
                    if byte == HEADER[0] {
                        self.buf.push(byte);
                        self.state = ParseState::Header(1);
                    } else {
                        self.state = ParseState::Header(0);
                    }
                }
                None
            }
            ParseState::Version => {
                self.buf.push(byte);
                if byte == PROTOCOL_VERSION {
                    self.state = ParseState::Type;
                } else {
                    log::warn!("unsupported protocol version: {byte}");
                    self.reset();
                }
                None
            }
            ParseState::Type => {
                self.buf.push(byte);
                if PacketType::try_from(byte).is_ok() {
                    self.state = ParseState::Length;
                } else {
                    log::warn!("unknown packet type: 0x{byte:02X}");
                    self.reset();
                }
                None
            }
            ParseState::Length => {
                self.buf.push(byte);
                let len = byte as usize;
                if len == 0 {
                    self.state = ParseState::Checksum;
                } else {
                    self.state = ParseState::Data(len);
                }
                None
            }
            ParseState::Data(remaining) => {
                self.buf.push(byte);
                if remaining <= 1 {
                    self.state = ParseState::Checksum;
                } else {
                    self.state = ParseState::Data(remaining - 1);
                }
                None
            }
            ParseState::Checksum => {
                let expected: u8 = self.buf.iter().fold(0u8, |acc, &b| acc.wrapping_add(b));
                if byte == expected {
                    // Type byte was validated in ParseState::Type, so this cannot fail.
                    let Ok(packet_type) = PacketType::try_from(self.buf[HEADER.len() + 1]) else {
                        self.reset();
                        return None;
                    };
                    let data_start = HEADER.len() + 3; // header + version + type + length
                    let data = self.buf[data_start..].to_vec();
                    self.reset();
                    Some(RawPacket { packet_type, data })
                } else {
                    log::warn!("checksum mismatch: expected 0x{expected:02X}, got 0x{byte:02X}");
                    self.reset();
                    None
                }
            }
        }
    }

    /// Feed multiple bytes, returning the first complete packet found (if any).
    pub fn feed_all(&mut self, bytes: &[u8]) -> Option<RawPacket> {
        for &byte in bytes {
            if let Some(packet) = self.feed(byte) {
                return Some(packet);
            }
        }
        None
    }
}

impl Default for PacketParser {
    fn default() -> Self {
        Self::new()
    }
}

/// Build a complete wire-format Improv serial packet.
///
/// Data length is truncated to the 1-byte length field (max 255 bytes),
/// which is enforced by [`MAX_DATA_LENGTH`].
///
/// # Examples
///
/// A `CURRENT_STATE` packet reporting `Ready`, parsed back:
///
/// ```
/// use esp_idf_improv_wifi::packet::{build_packet, PacketParser};
/// use esp_idf_improv_wifi::PacketType;
///
/// let wire = build_packet(PacketType::CurrentState, &[0x02]);
/// assert_eq!(wire, [0x49, 0x4D, 0x50, 0x52, 0x4F, 0x56, 0x01, 0x01, 0x01, 0x02, 0xE2]);
///
/// let packet = PacketParser::new().feed_all(&wire).unwrap();
/// assert_eq!(packet.packet_type, PacketType::CurrentState);
/// assert_eq!(packet.data, [0x02]);
/// ```
#[must_use]
#[allow(clippy::cast_possible_truncation)] // Protocol uses 1-byte length field
pub fn build_packet(packet_type: PacketType, data: &[u8]) -> Vec<u8> {
    let mut packet = Vec::with_capacity(HEADER.len() + 3 + data.len() + 1);
    packet.extend_from_slice(&HEADER);
    packet.push(PROTOCOL_VERSION);
    packet.push(packet_type as u8);
    packet.push(data.len() as u8);
    packet.extend_from_slice(data);
    let checksum: u8 = packet.iter().fold(0u8, |acc, &b| acc.wrapping_add(b));
    packet.push(checksum);
    packet
}

/// Build an RPC Result payload with length-prefixed UTF-8 strings.
///
/// Format: `command_id`, `total_data_length`, `[len, string_bytes...]...`
#[must_use]
#[allow(clippy::cast_possible_truncation)] // Protocol uses 1-byte length fields
pub fn build_rpc_result(command: Command, strings: &[&str]) -> Vec<u8> {
    let mut payload = Vec::new();
    // String data (length-prefixed)
    let mut string_data = Vec::new();
    for s in strings {
        string_data.push(s.len() as u8);
        string_data.extend_from_slice(s.as_bytes());
    }
    payload.push(command as u8);
    payload.push(string_data.len() as u8);
    payload.extend_from_slice(&string_data);
    payload
}

/// Parse an RPC command from packet data.
///
/// Returns the command type and the remaining payload bytes.
///
/// # Errors
///
/// Returns [`ParseError`] if the data is empty, the command byte is
/// unrecognized, or the payload is truncated.
pub fn parse_rpc_command(data: &[u8]) -> Result<(Command, Vec<u8>), ParseError> {
    if data.is_empty() {
        return Err(ParseError("empty RPC data"));
    }
    let cmd = Command::try_from(data[0]).map_err(|_| ParseError("unknown command"))?;
    if data.len() < 2 {
        return Ok((cmd, Vec::new()));
    }
    let payload_len = data[1] as usize;
    if data.len() < 2 + payload_len {
        return Err(ParseError("truncated RPC payload"));
    }
    Ok((cmd, data[2..2 + payload_len].to_vec()))
}

/// Parse length-prefixed strings from an RPC payload (e.g., `WIFI_SETTINGS`).
///
/// # Errors
///
/// Returns [`ParseError`] if a string is truncated or contains invalid UTF-8.
pub fn parse_string_list(data: &[u8]) -> Result<Vec<String>, ParseError> {
    let mut strings = Vec::new();
    let mut pos = 0;
    while pos < data.len() {
        let len = data[pos] as usize;
        pos += 1;
        if pos + len > data.len() {
            return Err(ParseError("truncated string"));
        }
        let s = String::from_utf8(data[pos..pos + len].to_vec())
            .map_err(|_| ParseError("invalid UTF-8"))?;
        strings.push(s);
        pos += len;
    }
    Ok(strings)
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::cast_possible_truncation)]
mod tests {
    use super::*;
    use proptest::prelude::*;
    use proptest::test_runner::RngSeed;

    /// Fixed seed, so PR runs replay the same inputs. Random exploration
    /// belongs to the fuzz tier (`tests/fuzz_packet.rs`).
    fn seeded(cases: u32) -> ProptestConfig {
        ProptestConfig {
            cases,
            rng_seed: RngSeed::Fixed(0x1A9B_0051),
            ..ProptestConfig::default()
        }
    }

    /// Wire bytes of a spec-conformant frame carrying a valid Improv message:
    /// `IMPROV`, version 1, type, length, data, then the low byte of the sum of
    /// all preceding bytes. The vectors below were computed by hand from that
    /// rule, not by `build_packet`. Messages follow
    /// <https://www.improv-wifi.com/serial/>, including the four-string minimum
    /// of a Get Device Info result.
    const SPEC_VECTORS: &[(&str, PacketType, &[u8], &[u8])] = &[
        (
            "current state Ready",
            PacketType::CurrentState,
            &[0x02],
            &[
                0x49, 0x4D, 0x50, 0x52, 0x4F, 0x56, 0x01, 0x01, 0x01, 0x02, 0xE2,
            ],
        ),
        (
            "error state UnableToConnect",
            PacketType::ErrorState,
            &[0x03],
            &[
                0x49, 0x4D, 0x50, 0x52, 0x4F, 0x56, 0x01, 0x02, 0x01, 0x03, 0xE4,
            ],
        ),
        (
            "RPC command REQUEST_CURRENT_STATE",
            PacketType::RpcCommand,
            &[0x02, 0x00],
            &[
                0x49, 0x4D, 0x50, 0x52, 0x4F, 0x56, 0x01, 0x03, 0x02, 0x02, 0x00, 0xE5,
            ],
        ),
        (
            "RPC command WIFI_SETTINGS ab/cd",
            PacketType::RpcCommand,
            &[0x01, 0x06, 0x02, 0x61, 0x62, 0x02, 0x63, 0x64],
            &[
                0x49, 0x4D, 0x50, 0x52, 0x4F, 0x56, 0x01, 0x03, 0x08, 0x01, 0x06, 0x02, 0x61, 0x62,
                0x02, 0x63, 0x64, 0x7E,
            ],
        ),
        (
            "RPC result GET_DEVICE_INFO FW/1.0/S3/Node",
            PacketType::RpcResult,
            &[
                0x03, 0x0F, 0x02, 0x46, 0x57, 0x03, 0x31, 0x2E, 0x30, 0x02, 0x53, 0x33, 0x04, 0x4E,
                0x6F, 0x64, 0x65,
            ],
            &[
                0x49, 0x4D, 0x50, 0x52, 0x4F, 0x56, 0x01, 0x04, 0x11, 0x03, 0x0F, 0x02, 0x46, 0x57,
                0x03, 0x31, 0x2E, 0x30, 0x02, 0x53, 0x33, 0x04, 0x4E, 0x6F, 0x64, 0x65, 0x48,
            ],
        ),
    ];

    /// Raw framing boundaries. These frames are well formed at the framing
    /// layer only: an Error State or Current State packet is one byte long, and
    /// `0xFF` is not a Current State value. They pin the length-0 and
    /// checksum-wrap cases of the parser, not Improv messages.
    const FRAMING_BOUNDARIES: &[(&str, PacketType, &[u8], &[u8])] = &[
        (
            "empty data (length 0)",
            PacketType::ErrorState,
            &[],
            &[0x49, 0x4D, 0x50, 0x52, 0x4F, 0x56, 0x01, 0x02, 0x00, 0xE0],
        ),
        (
            "checksum wraps past 0xFF",
            PacketType::CurrentState,
            &[0xFF],
            &[
                0x49, 0x4D, 0x50, 0x52, 0x4F, 0x56, 0x01, 0x01, 0x01, 0xFF, 0xDF,
            ],
        ),
    ];

    /// `(name, input, expected command and payload or error message)`
    type RpcCase = (
        &'static str,
        &'static [u8],
        Result<(Command, &'static [u8]), &'static str>,
    );
    /// `(name, input, expected strings or error message)`
    type StringListCase = (
        &'static str,
        &'static [u8],
        Result<&'static [&'static str], &'static str>,
    );

    fn parse_one(bytes: &[u8]) -> Option<RawPacket> {
        PacketParser::new().feed_all(bytes)
    }

    #[test]
    fn spec_vectors_encode_and_parse() {
        for &(name, packet_type, data, wire) in SPEC_VECTORS.iter().chain(FRAMING_BOUNDARIES) {
            assert_eq!(build_packet(packet_type, data), wire, "encode: {name}");
            assert_eq!(
                parse_one(wire),
                Some(RawPacket {
                    packet_type,
                    data: data.to_vec()
                }),
                "parse: {name}"
            );
        }
    }

    #[test]
    fn maximum_length_frame_parses() {
        let data = vec![0xFF; MAX_DATA_LENGTH];
        let wire = build_packet(PacketType::RpcCommand, &data);
        assert_eq!(wire.len(), HEADER.len() + 3 + MAX_DATA_LENGTH + 1);
        assert_eq!(wire[HEADER.len() + 2], 0xFF);
        assert_eq!(*wire.last().unwrap(), 0xE1); // 6 + 1 + 3 + 255 * 0xFF, mod 256
        assert_eq!(parse_one(&wire).unwrap().data, data);
    }

    /// Frames the parser must drop. Each must yield no packet, and a valid
    /// frame fed afterwards must still parse.
    const REJECTED: &[(&str, &[u8])] = &[
        (
            "bad checksum",
            &[
                0x49, 0x4D, 0x50, 0x52, 0x4F, 0x56, 0x01, 0x01, 0x01, 0x02, 0xE3,
            ],
        ),
        (
            "unsupported version 2",
            &[
                0x49, 0x4D, 0x50, 0x52, 0x4F, 0x56, 0x02, 0x01, 0x01, 0x02, 0xE3,
            ],
        ),
        (
            "packet type 0x00",
            &[
                0x49, 0x4D, 0x50, 0x52, 0x4F, 0x56, 0x01, 0x00, 0x01, 0x02, 0xE1,
            ],
        ),
        (
            "packet type 0x05",
            &[
                0x49, 0x4D, 0x50, 0x52, 0x4F, 0x56, 0x01, 0x05, 0x01, 0x02, 0xE6,
            ],
        ),
        (
            "lowercase header",
            &[
                0x69, 0x6D, 0x70, 0x72, 0x6F, 0x76, 0x01, 0x01, 0x01, 0x02, 0xA2,
            ],
        ),
    ];

    #[test]
    fn frame_without_checksum_yields_no_packet() {
        let (_, _, _, ready) = SPEC_VECTORS[0];
        assert_eq!(parse_one(&ready[..ready.len() - 1]), None);
    }

    #[test]
    fn rejected_frames_do_not_poison_the_parser() {
        let (_, _, _, ready) = SPEC_VECTORS[0];
        for &(name, bytes) in REJECTED {
            let mut parser = PacketParser::new();
            assert_eq!(parser.feed_all(bytes), None, "{name}");
            let packet = parser
                .feed_all(ready)
                .unwrap_or_else(|| panic!("{name}: no recovery"));
            assert_eq!(packet.data, [0x02], "{name}");
        }
    }

    #[test]
    fn resync_after_partial_header() {
        // "IMPR" then a full frame: the second 'I' must restart the header match.
        let (_, _, _, ready) = SPEC_VECTORS[0];
        let mut stream = b"IMPR".to_vec();
        stream.extend_from_slice(ready);
        assert_eq!(parse_one(&stream).unwrap().data, [0x02]);
    }

    #[test]
    fn two_frames_back_to_back() {
        let mut stream = build_packet(PacketType::CurrentState, &[0x02]);
        stream.extend(build_packet(PacketType::CurrentState, &[0x04]));
        let mut parser = PacketParser::new();
        let packets: Vec<_> = stream.iter().filter_map(|&b| parser.feed(b)).collect();
        let data: Vec<_> = packets.iter().map(|p| p.data.clone()).collect();
        assert_eq!(data, [vec![0x02], vec![0x04]]);
    }

    #[test]
    fn reset_discards_partial_frame() {
        let (_, _, _, ready) = SPEC_VECTORS[0];
        let mut parser = PacketParser::new();
        assert_eq!(parser.feed_all(&ready[..8]), None);
        parser.reset();
        // Without the reset, these bytes would be read as the tail of the old frame.
        assert_eq!(parser.feed_all(&ready[8..]), None);
        assert_eq!(parser.feed_all(ready).unwrap().data, [0x02]);
    }

    #[test]
    fn rpc_result_spec_vectors() {
        assert_eq!(
            build_rpc_result(Command::GetDeviceInfo, &["FW", "1.0", "S3", "Node"]),
            [
                0x03, 0x0F, 0x02, 0x46, 0x57, 0x03, 0x31, 0x2E, 0x30, 0x02, 0x53, 0x33, 0x04, 0x4E,
                0x6F, 0x64, 0x65
            ]
        );
        assert_eq!(
            build_rpc_result(Command::GetWifiNetworks, &[]),
            [0x04, 0x00]
        );
        assert_eq!(
            build_rpc_result(Command::GetWifiNetworks, &["Home", "-45", "YES"]),
            [
                0x04, 0x0D, 0x04, 0x48, 0x6F, 0x6D, 0x65, 0x03, 0x2D, 0x34, 0x35, 0x03, 0x59, 0x45,
                0x53
            ]
        );
    }

    #[test]
    fn parse_rpc_command_cases() {
        let cases: &[RpcCase] = &[
            ("empty", &[], Err("empty RPC data")),
            (
                "unassigned command 0x00",
                &[0x00, 0x00],
                Err("unknown command"),
            ),
            // Get/Set Device Name and Get Network State are in the spec but
            // this crate does not implement them.
            (
                "unsupported command 0x06 (Get/Set Device Name)",
                &[0x06, 0x00],
                Err("unknown command"),
            ),
            (
                "unsupported command 0x07 (Get Network State)",
                &[0x07, 0x00],
                Err("unknown command"),
            ),
            (
                "unassigned command 0x08",
                &[0x08, 0x00],
                Err("unknown command"),
            ),
            (
                "command byte only",
                &[0x02],
                Ok((Command::RequestCurrentState, &[])),
            ),
            (
                "zero-length payload",
                &[0x03, 0x00],
                Ok((Command::GetDeviceInfo, &[])),
            ),
            // The parser treats the payload as opaque bytes.
            (
                "exact payload",
                &[0x05, 0x02, 0x01, 0x61],
                Ok((Command::GetSetHostname, &[0x01, 0x61])),
            ),
            (
                "trailing bytes are ignored",
                &[0x05, 0x01, 0x07, 0x09, 0x09],
                Ok((Command::GetSetHostname, &[0x07])),
            ),
            (
                "payload one byte short",
                &[0x05, 0x02, 0x01],
                Err("truncated RPC payload"),
            ),
            (
                "length byte only",
                &[0x05, 0x01],
                Err("truncated RPC payload"),
            ),
        ];
        for &(name, data, ref expected) in cases {
            let expected = expected
                .as_ref()
                .map(|&(cmd, payload)| (cmd, payload.to_vec()))
                .map_err(|&msg| ParseError(msg));
            assert_eq!(parse_rpc_command(data), expected, "{name}");
        }
    }

    #[test]
    fn parse_string_list_cases() {
        let cases: &[StringListCase] = &[
            ("empty list", &[], Ok(&[])),
            ("empty string", &[0x00], Ok(&[""])),
            (
                "two strings",
                &[0x02, b'h', b'i', 0x01, b'!'],
                Ok(&["hi", "!"]),
            ),
            ("multibyte", &[0x02, 0xC3, 0xA9], Ok(&["é"])),
            (
                "length past end",
                &[0x05, b'H', b'e'],
                Err("truncated string"),
            ),
            ("length byte only", &[0x01], Err("truncated string")),
            (
                "second string truncated",
                &[0x01, b'a', 0x02, b'b'],
                Err("truncated string"),
            ),
            ("invalid UTF-8", &[0x01, 0xFF], Err("invalid UTF-8")),
            ("split multibyte", &[0x01, 0xC3], Err("invalid UTF-8")),
        ];
        for &(name, data, ref expected) in cases {
            let expected = expected
                .as_ref()
                .map(|list| list.iter().map(|s| (*s).to_owned()).collect::<Vec<_>>())
                .map_err(|&msg| ParseError(msg));
            assert_eq!(parse_string_list(data), expected, "{name}");
        }
    }

    fn packet_type() -> impl Strategy<Value = PacketType> {
        prop_oneof![
            Just(PacketType::CurrentState),
            Just(PacketType::ErrorState),
            Just(PacketType::RpcCommand),
            Just(PacketType::RpcResult),
        ]
    }

    fn command() -> impl Strategy<Value = Command> {
        prop_oneof![
            Just(Command::WifiSettings),
            Just(Command::RequestCurrentState),
            Just(Command::GetDeviceInfo),
            Just(Command::GetWifiNetworks),
            Just(Command::GetSetHostname),
        ]
    }

    /// Up to `max_strings` strings of up to ten chars (40 bytes). With at
    /// most six strings the encoded list is at most 246 bytes and fits the
    /// 1-byte length field.
    fn string_list(max_strings: usize) -> impl Strategy<Value = Vec<String>> {
        prop::collection::vec("\\PC{0,10}", 0..=max_strings)
    }

    proptest! {
        #![proptest_config(seeded(256))]

        /// `parse(build(x)) == x`, and the frame has the spec layout and checksum.
        #[test]
        fn frame_round_trip(
            ty in packet_type(),
            data in prop::collection::vec(any::<u8>(), 0..=MAX_DATA_LENGTH),
        ) {
            let wire = build_packet(ty, &data);
            prop_assert_eq!(wire.len(), HEADER.len() + 3 + data.len() + 1);
            prop_assert_eq!(&wire[..HEADER.len()], &HEADER);
            prop_assert_eq!(wire[HEADER.len()], PROTOCOL_VERSION);
            prop_assert_eq!(wire[HEADER.len() + 1], ty as u8);
            prop_assert_eq!(usize::from(wire[HEADER.len() + 2]), data.len());
            let (body, checksum) = wire.split_at(wire.len() - 1);
            let sum = body.iter().fold(0u8, |acc, &b| acc.wrapping_add(b));
            prop_assert_eq!(checksum[0], sum, "checksum is the sum of all preceding bytes mod 256");
            prop_assert_eq!(parse_one(&wire), Some(RawPacket { packet_type: ty, data }));
        }

        /// Garbage without the header's first byte never hides a frame, and
        /// a frame after it is still found.
        #[test]
        fn frame_found_after_garbage(
            garbage in prop::collection::vec(any::<u8>().prop_filter("not 'I'", |b| *b != HEADER[0]), 0..64),
            ty in packet_type(),
            data in prop::collection::vec(any::<u8>(), 0..=32),
        ) {
            let mut stream = garbage;
            stream.extend(build_packet(ty, &data));
            prop_assert_eq!(parse_one(&stream), Some(RawPacket { packet_type: ty, data }));
        }

        /// Frames fed back to back all come out, in order.
        #[test]
        fn frames_in_sequence(
            frames in prop::collection::vec(
                (packet_type(), prop::collection::vec(any::<u8>(), 0..=16)),
                1..=4,
            ),
        ) {
            let stream: Vec<u8> = frames.iter().flat_map(|(ty, d)| build_packet(*ty, d)).collect();
            let mut parser = PacketParser::new();
            let got: Vec<_> = stream.iter().filter_map(|&b| parser.feed(b)).collect();
            let want: Vec<_> = frames
                .into_iter()
                .map(|(packet_type, data)| RawPacket { packet_type, data })
                .collect();
            prop_assert_eq!(got, want);
        }

        /// Changing any data or checksum byte breaks the sum, so the parser
        /// rejects the frame. Header, version and type changes are the
        /// controlled cases in `REJECTED`: a corrupt outer header can
        /// legitimately resynchronize on a frame inside the payload.
        #[test]
        fn corrupted_data_or_checksum_is_rejected(
            ty in packet_type(),
            data in prop::collection::vec(any::<u8>(), 0..=32),
            index in any::<prop::sample::Index>(),
            flip in 1u8..=255,
        ) {
            let mut wire = build_packet(ty, &data);
            let first_data = HEADER.len() + 3;
            let i = first_data + index.index(wire.len() - first_data);
            wire[i] ^= flip;
            prop_assert_eq!(parse_one(&wire), None);
        }

        /// Any byte string either parses to a list that re-encodes to the same bytes, or errors.
        #[test]
        fn string_list_is_canonical(data in prop::collection::vec(any::<u8>(), 0..=64)) {
            if let Ok(strings) = parse_string_list(&data) {
                let again: Vec<u8> = strings
                    .iter()
                    .flat_map(|s| std::iter::once(s.len() as u8).chain(s.bytes()))
                    .collect();
                prop_assert_eq!(again, data);
            }
        }

        /// A known command with a declared payload length parses to exactly that payload.
        #[test]
        fn rpc_command_payload_length(
            cmd in command(),
            payload in prop::collection::vec(any::<u8>(), 0..=32),
            trailing in prop::collection::vec(any::<u8>(), 0..=4),
        ) {
            let mut data = vec![cmd as u8, payload.len() as u8];
            data.extend(&payload);
            data.extend(&trailing);
            prop_assert_eq!(parse_rpc_command(&data), Ok((cmd, payload.clone())));
            if !payload.is_empty() {
                data.truncate(2 + payload.len() - 1);
                prop_assert!(parse_rpc_command(&data).is_err());
            }
        }
    }

    // Unicode string generation is slow in debug builds; 64 cases keep each under 100 ms.
    proptest! {
        #![proptest_config(seeded(64))]

        #[test]
        fn rpc_result_round_trip(cmd in command(), strings in string_list(6)) {
            let refs: Vec<&str> = strings.iter().map(String::as_str).collect();
            let encoded = build_rpc_result(cmd, &refs);
            let (parsed_cmd, payload) = parse_rpc_command(&encoded).unwrap();
            prop_assert_eq!(parsed_cmd, cmd);
            prop_assert_eq!(parse_string_list(&payload).unwrap(), strings);
        }

        /// Dropping the last byte of a list whose final string is non-empty
        /// truncates it. Five strings plus the last one stay within 246 bytes.
        #[test]
        fn truncated_string_list_is_rejected(
            mut strings in string_list(5),
            last in "\\PC{1,10}",
        ) {
            strings.push(last);
            let refs: Vec<&str> = strings.iter().map(String::as_str).collect();
            let encoded = build_rpc_result(Command::WifiSettings, &refs);
            let (_, mut payload) = parse_rpc_command(&encoded).unwrap();
            payload.pop();
            prop_assert!(parse_string_list(&payload).is_err());
        }
    }
}
