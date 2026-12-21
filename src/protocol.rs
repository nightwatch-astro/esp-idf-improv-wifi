use std::io::{self, Read, Write};

use crate::packet::{
    build_packet, build_rpc_result, parse_rpc_command, parse_string_list, PacketParser, RawPacket,
};
use crate::types::{Command, DeviceInfo, ImprovError, ImprovState, PacketType, WifiNetwork};

type ConnectCb = Box<dyn FnMut(&str, &str) -> Result<String, ()>>;
type ScanCb = Box<dyn FnMut() -> Vec<WifiNetwork>>;
type HostnameCb = Box<dyn FnMut(Option<&str>) -> Result<String, ()>>;

/// Builder for configuring an [`ImprovWifi`] handler.
pub struct ImprovWifiBuilder {
    device_info: DeviceInfo,
    redirect_url: Option<String>,
    on_connect: Option<ConnectCb>,
    on_scan: Option<ScanCb>,
    on_hostname: Option<HostnameCb>,
}

impl ImprovWifiBuilder {
    /// Create a new builder with required device info.
    #[must_use]
    pub fn new(device_info: DeviceInfo) -> Self {
        Self {
            device_info,
            redirect_url: None,
            on_connect: None,
            on_scan: None,
            on_hostname: None,
        }
    }

    /// Set redirect URL sent after successful provisioning.
    #[must_use]
    pub fn redirect_url(mut self, url: impl Into<String>) -> Self {
        self.redirect_url = Some(url.into());
        self
    }

    /// Set Wi-Fi connect callback: `(ssid, password) -> Result<url, ()>`.
    #[must_use]
    pub fn on_connect(mut self, f: impl FnMut(&str, &str) -> Result<String, ()> + 'static) -> Self {
        self.on_connect = Some(Box::new(f));
        self
    }

    /// Set Wi-Fi scan callback: `() -> Vec<WifiNetwork>`.
    #[must_use]
    pub fn on_scan(mut self, f: impl FnMut() -> Vec<WifiNetwork> + 'static) -> Self {
        self.on_scan = Some(Box::new(f));
        self
    }

    /// Set hostname get/set callback: `None`=get, `Some(name)`=set.
    #[must_use]
    pub fn on_hostname(
        mut self,
        f: impl FnMut(Option<&str>) -> Result<String, ()> + 'static,
    ) -> Self {
        self.on_hostname = Some(Box::new(f));
        self
    }

    /// Build the handler with the given transport.
    pub fn build<T: Read + Write>(self, transport: T) -> ImprovWifi<T> {
        ImprovWifi {
            transport,
            state: ImprovState::Ready,
            error: ImprovError::None,
            device_info: self.device_info,
            redirect_url: self.redirect_url,
            on_connect: self.on_connect,
            on_scan: self.on_scan,
            on_hostname: self.on_hostname,
            parser: PacketParser::new(),
            read_buf: [0u8; 256],
        }
    }
}

/// Main `ImprovWiFi` protocol handler, generic over transport.
pub struct ImprovWifi<T: Read + Write> {
    transport: T,
    state: ImprovState,
    error: ImprovError,
    device_info: DeviceInfo,
    redirect_url: Option<String>,
    on_connect: Option<ConnectCb>,
    on_scan: Option<ScanCb>,
    on_hostname: Option<HostnameCb>,
    parser: PacketParser,
    read_buf: [u8; 256],
}

impl<T: Read + Write> ImprovWifi<T> {
    /// Get current provisioning state.
    #[must_use]
    pub const fn state(&self) -> ImprovState {
        self.state
    }

    /// Get current error state.
    #[must_use]
    pub const fn error(&self) -> ImprovError {
        self.error
    }

    /// Send current state packet (for periodic advertisement).
    ///
    /// # Errors
    ///
    /// Returns an I/O error if writing to the transport fails.
    pub fn advertise_state(&mut self) -> io::Result<()> {
        self.send_current_state()
    }

    /// Process available data from transport.
    ///
    /// Reads bytes, parses packets, executes commands, writes responses.
    /// Returns `Ok(true)` if a packet was processed, `Ok(false)` if no data.
    ///
    /// # Errors
    ///
    /// Returns an I/O error if reading from or writing to the transport fails.
    pub fn process(&mut self) -> io::Result<bool> {
        let n = match self.transport.read(&mut self.read_buf) {
            Ok(0) => return Ok(false),
            Ok(n) => n,
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => return Ok(false),
            Err(e) => return Err(e),
        };

        let mut processed = false;
        for i in 0..n {
            if let Some(packet) = self.parser.feed(self.read_buf[i]) {
                self.handle_packet(&packet)?;
                processed = true;
            }
        }
        Ok(processed)
    }

    fn handle_packet(&mut self, packet: &RawPacket) -> io::Result<()> {
        if packet.packet_type == PacketType::RpcCommand {
            self.handle_rpc_command(&packet.data)
        } else {
            log::debug!("ignoring non-RPC packet: {}", packet.packet_type);
            Ok(())
        }
    }

    fn handle_rpc_command(&mut self, data: &[u8]) -> io::Result<()> {
        // Clear error state before processing (FR-016)
        self.set_error(ImprovError::None)?;

        let (cmd, payload) = match parse_rpc_command(data) {
            Ok(result) => result,
            Err(e) => {
                log::warn!("invalid RPC packet: {e}");
                return self.set_error(ImprovError::InvalidRpc);
            }
        };

        log::info!("RPC command: {cmd}");

        match cmd {
            Command::WifiSettings => self.handle_wifi_settings(&payload),
            Command::RequestCurrentState => self.handle_request_current_state(),
            Command::GetDeviceInfo => self.handle_get_device_info(),
            Command::GetWifiNetworks => self.handle_get_wifi_networks(),
            Command::GetSetHostname => self.handle_get_set_hostname(&payload),
        }
    }

    fn handle_wifi_settings(&mut self, payload: &[u8]) -> io::Result<()> {
        // Reject if already provisioning
        if self.state == ImprovState::Provisioning {
            return self.set_error(ImprovError::InvalidRpc);
        }

        let strings = match parse_string_list(payload) {
            Ok(s) if s.len() >= 2 => s,
            _ => {
                log::warn!("invalid WIFI_SETTINGS payload");
                return self.set_error(ImprovError::InvalidRpc);
            }
        };

        let ssid = &strings[0];
        let password = &strings[1];

        // Validate SSID non-empty (FR-020)
        if ssid.is_empty() {
            log::warn!("empty SSID in WIFI_SETTINGS");
            return self.set_error(ImprovError::InvalidRpc);
        }

        log::info!("WiFi credentials received for SSID: {ssid}");

        // Transition to Provisioning
        self.set_state(ImprovState::Provisioning)?;

        // Invoke connect callback
        let result = self.on_connect.as_mut().map_or_else(
            || {
                log::warn!("no connect callback configured");
                Err(())
            },
            |cb| cb(ssid, password),
        );

        if let Ok(url) = result {
            log::info!("connected successfully, URL: {url}");
            let redirect = self.redirect_url.clone().unwrap_or(url);
            let rpc_data = build_rpc_result(Command::WifiSettings, &[&redirect]);
            self.send_packet(PacketType::RpcResult, &rpc_data)?;
            self.set_state(ImprovState::Provisioned)
        } else {
            log::warn!("Wi-Fi connection failed");
            self.set_error(ImprovError::UnableToConnect)?;
            self.set_state(ImprovState::Ready)
        }
    }

    fn handle_request_current_state(&mut self) -> io::Result<()> {
        self.send_current_state()
    }

    fn handle_get_device_info(&mut self) -> io::Result<()> {
        let info = &self.device_info;
        let rpc_data = build_rpc_result(
            Command::GetDeviceInfo,
            &[
                &info.firmware_name,
                &info.firmware_version,
                &info.chip_family,
                &info.device_name,
            ],
        );
        self.send_packet(PacketType::RpcResult, &rpc_data)
    }

    fn handle_get_wifi_networks(&mut self) -> io::Result<()> {
        let Some(scan_cb) = &mut self.on_scan else {
            log::warn!("no scan callback configured");
            return self.set_error(ImprovError::UnknownRpc);
        };
        let networks = scan_cb();

        for network in &networks {
            let rssi_str = network.rssi.to_string();
            let auth_str = if network.auth_required { "YES" } else { "NO" };
            let rpc_data = build_rpc_result(
                Command::GetWifiNetworks,
                &[&network.ssid, &rssi_str, auth_str],
            );
            self.send_packet(PacketType::RpcResult, &rpc_data)?;
        }

        // Empty terminator
        let rpc_data = build_rpc_result(Command::GetWifiNetworks, &[]);
        self.send_packet(PacketType::RpcResult, &rpc_data)
    }

    fn handle_get_set_hostname(&mut self, payload: &[u8]) -> io::Result<()> {
        let Some(cb) = &mut self.on_hostname else {
            log::warn!("no hostname callback configured");
            return self.set_error(ImprovError::UnknownRpc);
        };

        if payload.is_empty() {
            // GET hostname
            match cb(None) {
                Ok(hostname) => {
                    let rpc_data = build_rpc_result(Command::GetSetHostname, &[&hostname]);
                    self.send_packet(PacketType::RpcResult, &rpc_data)
                }
                Err(()) => self.set_error(ImprovError::Unknown),
            }
        } else {
            // SET hostname — parse and validate
            let strings = match parse_string_list(payload) {
                Ok(s) if !s.is_empty() => s,
                _ => return self.set_error(ImprovError::InvalidRpc),
            };

            let hostname = &strings[0];
            if !is_valid_hostname(hostname) {
                return self.set_error(ImprovError::BadHostname);
            }

            match cb(Some(hostname)) {
                Ok(result) => {
                    let rpc_data = build_rpc_result(Command::GetSetHostname, &[&result]);
                    self.send_packet(PacketType::RpcResult, &rpc_data)
                }
                Err(()) => self.set_error(ImprovError::Unknown),
            }
        }
    }

    fn set_state(&mut self, state: ImprovState) -> io::Result<()> {
        self.state = state;
        log::info!("state → {state}");
        self.send_current_state()
    }

    fn set_error(&mut self, error: ImprovError) -> io::Result<()> {
        self.error = error;
        if error != ImprovError::None {
            log::warn!("error → {error}");
        }
        self.send_error_state()
    }

    fn send_current_state(&mut self) -> io::Result<()> {
        self.send_packet(PacketType::CurrentState, &[self.state as u8])
    }

    fn send_error_state(&mut self) -> io::Result<()> {
        self.send_packet(PacketType::ErrorState, &[self.error as u8])
    }

    fn send_packet(&mut self, packet_type: PacketType, data: &[u8]) -> io::Result<()> {
        let bytes = build_packet(packet_type, data);
        self.transport.write_all(&bytes)
    }
}

/// Validate a hostname per RFC 1123.
fn is_valid_hostname(hostname: &str) -> bool {
    if hostname.is_empty() || hostname.len() > 253 {
        return false;
    }
    for label in hostname.split('.') {
        if label.is_empty() || label.len() > 63 {
            return false;
        }
        if label.starts_with('-') || label.ends_with('-') {
            return false;
        }
        if !label.chars().all(|c| c.is_ascii_alphanumeric() || c == '-') {
            return false;
        }
    }
    true
}

/// The handler's behaviour is tested through the public API in `tests/protocol.rs`.
/// Only the private hostname validator is tested here, because the 1-byte
/// frame length stops a wire client from sending a 253-byte hostname.
#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;
    use proptest::test_runner::RngSeed;

    /// Fixed seed, so PR runs replay the same inputs.
    fn seeded(cases: u32) -> ProptestConfig {
        ProptestConfig {
            cases,
            rng_seed: RngSeed::Fixed(0x1A9B_0051),
            ..ProptestConfig::default()
        }
    }

    fn labels(lengths: &[usize]) -> String {
        lengths
            .iter()
            .map(|&n| "a".repeat(n))
            .collect::<Vec<_>>()
            .join(".")
    }

    #[test]
    fn hostname_rfc1123_cases() {
        let valid = [
            "nightwatch",
            "my-device",
            "a.b.c",
            "host-01.local",
            "123",
            "A-Z",
        ];
        let long_ok = [
            labels(&[63]),
            labels(&[63, 63, 63, 61]), // 253 bytes: the longest allowed
        ];
        let invalid = [
            "",
            "-leading",
            "trailing-",
            "a.-b",
            "a-.b",
            "invalid hostname!",
            "has space",
            "under_score",
            "café",
            ".",
            "a..b",
            "a.",
            ".a",
        ];
        let long_bad = [
            labels(&[64]),
            labels(&[63, 63, 63, 62]), // 254 bytes
            "a".repeat(254),
        ];
        for h in valid.iter().map(|s| (*s).to_owned()).chain(long_ok) {
            assert!(is_valid_hostname(&h), "should be valid: {h:?}");
        }
        for h in invalid.iter().map(|s| (*s).to_owned()).chain(long_bad) {
            assert!(!is_valid_hostname(&h), "should be invalid: {h:?}");
        }
    }

    proptest! {
        #![proptest_config(seeded(256))]

        /// Any dot-joined list of well-formed labels is valid (up to 253 bytes).
        #[test]
        fn well_formed_hostnames_are_valid(
            labels in prop::collection::vec("[a-zA-Z0-9]([a-zA-Z0-9-]{0,10}[a-zA-Z0-9])?", 1..=6),
        ) {
            let host = labels.join(".");
            prop_assert!(is_valid_hostname(&host), "{host:?}");
        }

        /// Inserting one character outside `[A-Za-z0-9.-]` anywhere makes it invalid.
        #[test]
        fn foreign_character_is_rejected(
            host in "[a-z]{1,8}(\\.[a-z]{1,8}){0,3}",
            bad in prop::sample::select(vec![' ', '_', '!', '/', 'é', '\0']),
            at in any::<prop::sample::Index>(),
        ) {
            let mut chars: Vec<char> = host.chars().collect();
            chars.insert(at.index(chars.len() + 1), bad);
            let bad_host: String = chars.into_iter().collect();
            prop_assert!(!is_valid_hostname(&bad_host), "{bad_host:?}");
        }
    }
}
