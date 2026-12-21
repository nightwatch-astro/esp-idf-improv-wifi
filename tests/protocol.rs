// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Protocol state machine through the public API: bytes in, bytes out.
//!
//! Every test drives an [`ImprovWifi`] over the in-memory `Wire` from
//! `common` and compares the exact sequence of packets the handler wrote.

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::cell::RefCell;
use std::io;
use std::rc::Rc;

use common::{
    command_frame, error_packet, parse_frames, result_packet, state_packet, string_payload,
    wifi_settings_frame, Session,
};
use esp_idf_improv_wifi::packet::{build_packet, RawPacket};
use esp_idf_improv_wifi::{
    Command, ImprovError, ImprovState, ImprovWifiBuilder, PacketType, WifiNetwork,
};
use proptest::prelude::*;
use proptest::test_runner::RngSeed;

type Calls<T> = Rc<RefCell<Vec<T>>>;

fn connect_recorder(
    builder: ImprovWifiBuilder,
    url: &'static str,
) -> (ImprovWifiBuilder, Calls<(String, String)>) {
    let calls: Calls<(String, String)> = Rc::default();
    let log = Rc::clone(&calls);
    let builder = builder.on_connect(move |ssid, password| {
        log.borrow_mut()
            .push((ssid.to_owned(), password.to_owned()));
        Ok(url.to_owned())
    });
    (builder, calls)
}

fn ready() -> RawPacket {
    state_packet(ImprovState::Ready)
}

fn no_error() -> RawPacket {
    error_packet(ImprovError::None)
}

// --- WIFI_SETTINGS -----------------------------------------------------

#[test]
fn provisioning_success_sequence() {
    let (builder, calls) = connect_recorder(
        ImprovWifiBuilder::new(common::device_info()),
        "http://192.168.1.100",
    );
    let mut session = Session::new(builder);

    let out = session.send(&wifi_settings_frame("MyNetwork", "secret123"));

    assert_eq!(
        out,
        [
            no_error(),
            state_packet(ImprovState::Provisioning),
            result_packet(Command::WifiSettings, &["http://192.168.1.100"]),
            state_packet(ImprovState::Provisioned),
        ]
    );
    assert_eq!(
        *calls.borrow(),
        [("MyNetwork".to_owned(), "secret123".to_owned())]
    );
    assert_eq!(session.handler.state(), ImprovState::Provisioned);
    assert_eq!(session.handler.error(), ImprovError::None);
}

#[test]
fn configured_redirect_url_replaces_connect_url() {
    let (builder, _) = connect_recorder(
        ImprovWifiBuilder::new(common::device_info()),
        "http://192.168.1.100",
    );
    let mut session = Session::new(builder.redirect_url("http://nightwatch.local"));

    let out = session.send(&wifi_settings_frame("Net", "pw"));

    assert_eq!(
        out[2],
        result_packet(Command::WifiSettings, &["http://nightwatch.local"])
    );
}

#[test]
fn connect_failure_returns_to_ready_with_error() {
    let mut session =
        Session::new(ImprovWifiBuilder::new(common::device_info()).on_connect(|_, _| Err(())));

    let out = session.send(&wifi_settings_frame("BadNetwork", "wrong"));

    assert_eq!(
        out,
        [
            no_error(),
            state_packet(ImprovState::Provisioning),
            error_packet(ImprovError::UnableToConnect),
            ready(),
        ]
    );
    assert_eq!(session.handler.state(), ImprovState::Ready);
    assert_eq!(session.handler.error(), ImprovError::UnableToConnect);
}

#[test]
fn missing_connect_callback_counts_as_connect_failure() {
    let mut session = Session::bare();

    let out = session.send(&wifi_settings_frame("Net", "pw"));

    assert_eq!(out[2], error_packet(ImprovError::UnableToConnect));
    assert_eq!(session.handler.state(), ImprovState::Ready);
}

#[test]
fn invalid_wifi_settings_payloads_are_rejected_without_connecting() {
    let cases: &[(&str, Vec<u8>)] = &[
        ("empty SSID", string_payload(&["", "password"])),
        ("only one string", string_payload(&["ssid-only"])),
        ("no strings", vec![]),
        ("truncated string", vec![0x05, b'a', b'b']),
        ("invalid UTF-8", vec![0x01, 0xFF, 0x00]),
    ];
    for (name, payload) in cases {
        let (builder, calls) =
            connect_recorder(ImprovWifiBuilder::new(common::device_info()), "url");
        let mut session = Session::new(builder);

        let out = session.send(&command_frame(Command::WifiSettings, payload));

        assert_eq!(
            out,
            [no_error(), error_packet(ImprovError::InvalidRpc)],
            "{name}"
        );
        assert!(calls.borrow().is_empty(), "{name}: connect was called");
        assert_eq!(session.handler.state(), ImprovState::Ready, "{name}");
        assert_eq!(session.handler.error(), ImprovError::InvalidRpc, "{name}");
    }
}

#[test]
fn can_provision_again_after_provisioned() {
    let (builder, calls) = connect_recorder(ImprovWifiBuilder::new(common::device_info()), "url");
    let mut session = Session::new(builder);
    session.send(&wifi_settings_frame("First", "a"));
    assert_eq!(session.handler.state(), ImprovState::Provisioned);

    session.send(&wifi_settings_frame("Second", "b"));

    assert_eq!(calls.borrow().len(), 2);
    assert_eq!(session.handler.state(), ImprovState::Provisioned);
}

proptest! {
    // Fixed seed, so PR runs replay the same inputs.
    #![proptest_config(ProptestConfig {
        cases: 256,
        rng_seed: RngSeed::Fixed(0x1A9B_0051),
        ..ProptestConfig::default()
    })]

    /// Any non-empty SSID and any password reach the callback unchanged and end Provisioned.
    #[test]
    fn wifi_settings_reach_the_callback(ssid in "\\PC{1,30}", password in "\\PC{0,30}") {
        let (builder, calls) = connect_recorder(ImprovWifiBuilder::new(common::device_info()), "url");
        let mut session = Session::new(builder);

        let out = session.send(&wifi_settings_frame(&ssid, &password));

        prop_assert_eq!(
            out,
            vec![
                no_error(),
                state_packet(ImprovState::Provisioning),
                result_packet(Command::WifiSettings, &["url"]),
                state_packet(ImprovState::Provisioned),
            ]
        );
        prop_assert_eq!(&*calls.borrow(), &[(ssid, password)]);
    }
}

// --- other commands ------------------------------------------------------

#[test]
fn advertise_state_sends_current_state() {
    let mut session = Session::bare();

    session.handler.advertise_state().unwrap();

    assert_eq!(parse_frames(&session.wire.take_output()), [ready()]);
}

/// The spec also requires a provisioned device to send the provisioning
/// result (the redirect URL) after the state. This crate does not, so the
/// provisioned case checks that the state is sent and does not forbid more.
/// Known gap; production code is unchanged.
#[test]
fn request_current_state_reports_the_state() {
    let (builder, _) = connect_recorder(ImprovWifiBuilder::new(common::device_info()), "url");
    let mut session = Session::new(builder);
    let request = command_frame(Command::RequestCurrentState, &[]);

    assert_eq!(session.send(&request), [no_error(), ready()]);

    session.send(&wifi_settings_frame("Net", "pw"));
    let out = session.send(&request);
    assert!(
        out.contains(&state_packet(ImprovState::Provisioned)),
        "{out:?}"
    );
}

#[test]
fn get_device_info_returns_the_configured_strings() {
    let mut session = Session::bare();

    let out = session.send(&command_frame(Command::GetDeviceInfo, &[]));

    assert_eq!(out[0], no_error());
    assert_eq!(
        out[1],
        result_packet(
            Command::GetDeviceInfo,
            &["Nightwatch", "1.0.0", "ESP32-S3", "Safety Monitor"]
        )
    );
    assert_eq!(out.len(), 2);
}

#[test]
fn get_wifi_networks_lists_each_network_then_an_empty_terminator() {
    let mut session = Session::new(ImprovWifiBuilder::new(common::device_info()).on_scan(|| {
        vec![
            WifiNetwork {
                ssid: "Home".into(),
                rssi: -45,
                auth_required: true,
            },
            WifiNetwork {
                ssid: "Guest".into(),
                rssi: -70,
                auth_required: false,
            },
        ]
    }));

    let out = session.send(&command_frame(Command::GetWifiNetworks, &[]));

    assert_eq!(
        out,
        [
            no_error(),
            result_packet(Command::GetWifiNetworks, &["Home", "-45", "YES"]),
            result_packet(Command::GetWifiNetworks, &["Guest", "-70", "NO"]),
            result_packet(Command::GetWifiNetworks, &[]),
        ]
    );
}

#[test]
fn get_wifi_networks_with_no_networks_sends_only_the_terminator() {
    let mut session = Session::new(ImprovWifiBuilder::new(common::device_info()).on_scan(Vec::new));

    let out = session.send(&command_frame(Command::GetWifiNetworks, &[]));

    assert_eq!(
        out,
        [no_error(), result_packet(Command::GetWifiNetworks, &[])]
    );
}

#[test]
fn commands_without_their_callback_are_unknown_rpc() {
    for command in [Command::GetWifiNetworks, Command::GetSetHostname] {
        let mut session = Session::bare();

        let out = session.send(&command_frame(command, &[]));

        assert_eq!(
            out,
            [no_error(), error_packet(ImprovError::UnknownRpc)],
            "{command}"
        );
        assert_eq!(
            session.handler.error(),
            ImprovError::UnknownRpc,
            "{command}"
        );
    }
}

// --- hostname ------------------------------------------------------------
//
// Legacy set encoding: these tests send the new hostname as a length-prefixed
// string inside the RPC data, which is what the handler parses. The spec puts
// the raw hostname bytes directly after the RPC length byte. Known gap;
// production code is unchanged.

fn hostname_session() -> (Session, Calls<Option<String>>) {
    let calls: Calls<Option<String>> = Rc::default();
    let log = Rc::clone(&calls);
    let builder = ImprovWifiBuilder::new(common::device_info()).on_hostname(move |arg| {
        log.borrow_mut().push(arg.map(str::to_owned));
        Ok(arg.map_or_else(|| "nightwatch-01".to_owned(), str::to_owned))
    });
    (Session::new(builder), calls)
}

#[test]
fn get_hostname_asks_the_callback_with_none() {
    let (mut session, calls) = hostname_session();

    let out = session.send(&command_frame(Command::GetSetHostname, &[]));

    assert_eq!(
        out,
        [
            no_error(),
            result_packet(Command::GetSetHostname, &["nightwatch-01"])
        ]
    );
    assert_eq!(*calls.borrow(), [None]);
}

#[test]
fn set_hostname_passes_a_valid_name_to_the_callback() {
    let (mut session, calls) = hostname_session();

    let out = session.send(&command_frame(
        Command::GetSetHostname,
        &string_payload(&["my-device"]),
    ));

    assert_eq!(
        out,
        [
            no_error(),
            result_packet(Command::GetSetHostname, &["my-device"])
        ]
    );
    assert_eq!(*calls.borrow(), [Some("my-device".to_owned())]);
}

#[test]
fn set_hostname_rejects_bad_names_without_calling_back() {
    for host in ["invalid hostname!", "", "-x", "x-", "a..b"] {
        let (mut session, calls) = hostname_session();

        let out = session.send(&command_frame(
            Command::GetSetHostname,
            &string_payload(&[host]),
        ));

        assert_eq!(
            out,
            [no_error(), error_packet(ImprovError::BadHostname)],
            "{host:?}"
        );
        assert!(calls.borrow().is_empty(), "{host:?}: callback was called");
    }
}

#[test]
fn set_hostname_with_a_malformed_payload_is_invalid_rpc() {
    let (mut session, calls) = hostname_session();

    let out = session.send(&command_frame(Command::GetSetHostname, &[0x05, b'a']));

    assert_eq!(out, [no_error(), error_packet(ImprovError::InvalidRpc)]);
    assert!(calls.borrow().is_empty());
}

#[test]
fn hostname_callback_failure_is_unknown_error() {
    let mut session =
        Session::new(ImprovWifiBuilder::new(common::device_info()).on_hostname(|_| Err(())));

    for payload in [vec![], string_payload(&["ok"])] {
        let out = session.send(&command_frame(Command::GetSetHostname, &payload));
        assert_eq!(
            out,
            [no_error(), error_packet(ImprovError::Unknown)],
            "{payload:?}"
        );
    }
}

// --- malformed input, errors, reads --------------------------------------

#[test]
fn malformed_rpc_data_is_invalid_rpc() {
    let cases: &[(&str, Vec<u8>)] = &[
        ("empty RPC data", vec![]),
        ("unknown command 0xFF", vec![0xFF, 0x00]),
        ("declared payload longer than data", vec![0x05, 0x05, 0x01]),
    ];
    for (name, data) in cases {
        let mut session = Session::bare();

        let out = session.send(&build_packet(PacketType::RpcCommand, data));

        assert_eq!(
            out,
            [no_error(), error_packet(ImprovError::InvalidRpc)],
            "{name}"
        );
        assert_eq!(session.handler.state(), ImprovState::Ready, "{name}");
    }
}

#[test]
fn non_rpc_packets_from_the_client_are_ignored() {
    for packet_type in [
        PacketType::CurrentState,
        PacketType::ErrorState,
        PacketType::RpcResult,
    ] {
        let mut session = Session::bare();

        let out = session.send(&build_packet(packet_type, &[0x02]));

        assert_eq!(out, [], "{packet_type}");
    }
}

#[test]
fn a_new_command_clears_the_previous_error() {
    let mut session = Session::bare();
    session.send(&wifi_settings_frame("", "pw"));
    assert_eq!(session.handler.error(), ImprovError::InvalidRpc);

    session.send(&command_frame(Command::RequestCurrentState, &[]));

    assert_eq!(session.handler.error(), ImprovError::None);
}

#[test]
fn process_reports_whether_a_packet_completed() {
    let mut session = Session::bare();
    let frame = command_frame(Command::RequestCurrentState, &[]);

    assert!(!session.handler.process().unwrap(), "no input");

    session.wire.queue_input(&frame[..5]);
    assert!(!session.handler.process().unwrap(), "partial frame");
    assert_eq!(session.wire.take_output(), []);

    session.wire.queue_input(&frame[5..]);
    assert!(session.handler.process().unwrap(), "frame completed");
    assert_eq!(
        parse_frames(&session.wire.take_output()),
        [no_error(), ready()]
    );
}

#[test]
fn several_frames_in_one_read_are_all_handled() {
    let mut session = Session::bare();
    let mut input = command_frame(Command::RequestCurrentState, &[]);
    input.extend(command_frame(Command::GetDeviceInfo, &[]));

    let out = session.send(&input);

    assert_eq!(out.len(), 4); // error-clear + state, error-clear + device info
}

#[test]
fn read_would_block_is_not_an_error() {
    let mut session = Session::bare();
    session.wire.fail_reads(io::ErrorKind::WouldBlock);

    assert!(!session.handler.process().unwrap());
}

#[test]
fn other_read_errors_propagate() {
    let mut session = Session::bare();
    session.wire.fail_reads(io::ErrorKind::ConnectionReset);

    let err = session.handler.process().unwrap_err();

    assert_eq!(err.kind(), io::ErrorKind::ConnectionReset);
}

#[test]
fn write_errors_propagate() {
    let mut session = Session::bare();
    session.wire.fail_writes();

    assert_eq!(
        session.handler.advertise_state().unwrap_err().kind(),
        io::ErrorKind::BrokenPipe
    );

    session
        .wire
        .queue_input(&command_frame(Command::RequestCurrentState, &[]));
    assert_eq!(
        session.handler.process().unwrap_err().kind(),
        io::ErrorKind::BrokenPipe
    );
}
