// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Shared test double and builders for the protocol handler tests.
//!
//! [`Wire`] is an in-memory transport: bytes the test queues are read by the
//! handler, bytes the handler writes are collected for inspection. [`Session`]
//! wraps a handler on a `Wire` and returns what each batch of input made it
//! write, parsed back into packets.

#![allow(dead_code, clippy::unwrap_used, clippy::expect_used)]

use std::cell::RefCell;
use std::collections::VecDeque;
use std::io::{self, Read, Write};
use std::rc::Rc;

use esp_idf_improv_wifi::packet::{build_packet, PacketParser, RawPacket};
use esp_idf_improv_wifi::{
    Command, DeviceInfo, ImprovError, ImprovState, ImprovWifi, ImprovWifiBuilder, PacketType,
    HEADER,
};

#[derive(Default)]
struct WireState {
    input: VecDeque<u8>,
    output: Vec<u8>,
    read_error: Option<io::ErrorKind>,
    fail_writes: bool,
}

/// In-memory transport shared between a test and the handler it drives.
#[derive(Clone, Default)]
pub struct Wire(Rc<RefCell<WireState>>);

impl Wire {
    pub fn queue_input(&self, bytes: &[u8]) {
        self.0.borrow_mut().input.extend(bytes);
    }

    pub fn has_input(&self) -> bool {
        !self.0.borrow().input.is_empty()
    }

    /// Take everything the handler wrote since the last call.
    pub fn take_output(&self) -> Vec<u8> {
        std::mem::take(&mut self.0.borrow_mut().output)
    }

    /// Make every `read` fail with `kind`.
    pub fn fail_reads(&self, kind: io::ErrorKind) {
        self.0.borrow_mut().read_error = Some(kind);
    }

    /// Make every `write` fail with `BrokenPipe`.
    pub fn fail_writes(&self) {
        self.0.borrow_mut().fail_writes = true;
    }
}

impl Read for Wire {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let mut state = self.0.borrow_mut();
        if let Some(kind) = state.read_error {
            return Err(kind.into());
        }
        let n = buf.len().min(state.input.len());
        for slot in &mut buf[..n] {
            *slot = state.input.pop_front().expect("length checked");
        }
        Ok(n)
    }
}

impl Write for Wire {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let mut state = self.0.borrow_mut();
        if state.fail_writes {
            return Err(io::ErrorKind::BrokenPipe.into());
        }
        state.output.extend_from_slice(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

pub fn device_info() -> DeviceInfo {
    DeviceInfo {
        firmware_name: "Nightwatch".into(),
        firmware_version: "1.0.0".into(),
        chip_family: "ESP32-S3".into(),
        device_name: "Safety Monitor".into(),
    }
}

/// Parse a byte stream into packets, asserting that it is made of whole frames.
pub fn parse_frames(bytes: &[u8]) -> Vec<RawPacket> {
    let mut parser = PacketParser::new();
    let packets: Vec<_> = bytes.iter().filter_map(|&b| parser.feed(b)).collect();
    let consumed: usize = packets
        .iter()
        .map(|p| HEADER.len() + 3 + p.data.len() + 1)
        .sum();
    assert_eq!(
        consumed,
        bytes.len(),
        "output is not a sequence of whole frames"
    );
    packets
}

pub struct Session {
    pub handler: ImprovWifi<Wire>,
    pub wire: Wire,
}

impl Session {
    pub fn new(builder: ImprovWifiBuilder) -> Self {
        let wire = Wire::default();
        Self {
            handler: builder.build(wire.clone()),
            wire,
        }
    }

    /// A session whose handler has device info and no callbacks.
    pub fn bare() -> Self {
        Self::new(ImprovWifiBuilder::new(device_info()))
    }

    /// Queue `bytes`, run the handler until it has read them all, and return
    /// the packets it wrote.
    pub fn send(&mut self, bytes: &[u8]) -> Vec<RawPacket> {
        self.wire.queue_input(bytes);
        // Each call reads at least one byte, so `bytes.len()` calls are enough.
        for _ in 0..bytes.len() {
            if !self.wire.has_input() {
                break;
            }
            self.handler.process().expect("transport does not fail");
        }
        assert!(!self.wire.has_input(), "handler stopped reading its input");
        parse_frames(&self.wire.take_output())
    }
}

pub fn state_packet(state: ImprovState) -> RawPacket {
    RawPacket {
        packet_type: PacketType::CurrentState,
        data: vec![state as u8],
    }
}

pub fn error_packet(error: ImprovError) -> RawPacket {
    RawPacket {
        packet_type: PacketType::ErrorState,
        data: vec![error as u8],
    }
}

/// An RPC result packet carrying length-prefixed `strings`, written out byte by byte.
pub fn result_packet(command: Command, strings: &[&str]) -> RawPacket {
    let body: Vec<u8> = strings
        .iter()
        .flat_map(|s| std::iter::once(u8::try_from(s.len()).unwrap()).chain(s.bytes()))
        .collect();
    let mut data = vec![command as u8, u8::try_from(body.len()).unwrap()];
    data.extend(body);
    RawPacket {
        packet_type: PacketType::RpcResult,
        data,
    }
}

/// Length-prefixed strings, the payload shape of `WIFI_SETTINGS` and hostname set.
pub fn string_payload(strings: &[&str]) -> Vec<u8> {
    strings
        .iter()
        .flat_map(|s| std::iter::once(u8::try_from(s.len()).unwrap()).chain(s.bytes()))
        .collect()
}

/// A client-to-device RPC command frame.
pub fn command_frame(command: Command, payload: &[u8]) -> Vec<u8> {
    let mut data = vec![command as u8, u8::try_from(payload.len()).unwrap()];
    data.extend_from_slice(payload);
    build_packet(PacketType::RpcCommand, &data)
}

pub fn wifi_settings_frame(ssid: &str, password: &str) -> Vec<u8> {
    command_frame(Command::WifiSettings, &string_payload(&[ssid, password]))
}
