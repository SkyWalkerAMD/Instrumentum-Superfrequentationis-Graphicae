//! Version 2 read-only telemetry providers and passive HID capture/replay.
//!
//! A provider connects to its supervisor's Unix socket. Only the supervisor
//! issues requests. The external provider namespace is for display telemetry.
//! Capture files use independently designed synthetic input reports.

mod bridge;
mod hid;
#[cfg(target_os = "linux")]
mod linux;
mod provider;
mod replay;

pub use bridge::{hid_sources, run_hid_bridge, HidBridgeSource};
pub use hid::{
    software_alarm, HidInput, HidInputKind, InputDecoder, PassiveV1, PASSIVE_DESCRIPTOR,
};
pub use provider::{serve_provider, HostCredentials, TelemetryProvider};
pub use replay::{
    verify_hid_replay, HidConnectorState, HidObservation, HidRecord, HidReplay, HidReplayReport,
};

use std::io;

/// Wire version shared by the v2 provider SDK and host endpoint.
pub const PLUGIN_PROTOCOL_VERSION: u32 = 2;

fn invalid(message: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}

fn identifier(s: &str) -> bool {
    (1..=64).contains(&s.len())
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
}
