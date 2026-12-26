use super::{DraftKey, GpuRoute, Poll};
use isg_protocol::{
    Command, DesktopCommand, PciBdf, ProfileRequest, Request, RpcError, TelemetryCursor, V03Command,
};
use serde_json::Value;
use std::io::{self, Write};
use std::sync::{atomic::AtomicBool, Arc};
use std::time::Instant;

#[derive(Debug, Clone)]
pub struct RpcCall {
    pub key: String,
    pub method: String,
    pub params: Value,
    pub write: bool,
}

impl RpcCall {
    pub(crate) fn request(&self, id: u64) -> Request {
        Request {
            jsonrpc: "2.0".into(),
            id,
            method: self.method.clone(),
            params: self.params.clone(),
        }
    }
}

#[derive(Debug)]
pub(crate) enum Route {
    View,
    Poll(Poll, Option<TelemetryCursor>),
    Gpu(Box<GpuRoute>),
}

#[derive(Debug)]
pub(crate) struct Queued {
    pub call: RpcCall,
    pub route: Route,
    pub connection: u64,
    pub selection: u64,
    pub device: Option<DraftKey>,
    pub cancelled: Arc<AtomicBool>,
    pub readonly: bool,
    pub queued_at: Instant,
}

pub(crate) struct Policy {
    pub write: bool,
    pub sim_only: bool,
    pub global: bool,
    pub amd_sim_inject: bool,
}

const SIM_AMD_BDF: &str = "0000:7e:00.0";

/// Count the encoded frame without retaining another copy of a curve or profile.
pub(crate) fn fits_frame(request: &Request) -> bool {
    struct Remaining(usize);
    impl Write for Remaining {
        fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
            self.0 = self
                .0
                .checked_sub(bytes.len())
                .ok_or(io::ErrorKind::WriteZero)?;
            Ok(bytes.len())
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }
    serde_json::to_writer(Remaining(isg_protocol::MAX_FRAME), request).is_ok()
}

/// Decode the actual protocol operation, including nested profile/fan/VF operations.
/// Both the UI queue and the connected transport perform this check.
pub(crate) fn classify(call: &RpcCall, device: Option<&DraftKey>) -> Result<Policy, RpcError> {
    let request = call.request(1);
    if !fits_frame(&request) {
        return Err(RpcError::new(
            -32602,
            "Request exceeds the RPC frame limit.",
        ));
    }
    let mut target = call
        .params
        .get("device")
        .and_then(Value::as_str)
        .map(str::parse::<PciBdf>)
        .transpose()
        .map_err(|e| RpcError::new(-32602, e))?;
    let mut global = false;
    let mut amd_sim_inject = false;
    let (write, sim_only) = if let Some(cmd) = V03Command::decode(&request) {
        let cmd = cmd?;
        global = matches!(
            cmd,
            V03Command::PluginRegister(_) | V03Command::RecordStart(_) | V03Command::RecordStop(_)
        );
        (cmd.requires_write(), false)
    } else if let Some(cmd) = DesktopCommand::decode(&request) {
        let cmd = cmd?;
        (
            cmd.requires_write(),
            matches!(cmd, DesktopCommand::SimScenario(_)),
        )
    } else {
        let cmd = Command::decode(request)?;
        match &cmd {
            Command::Watch(_) => {
                return Err(RpcError::new(
                    -32602,
                    "Use the desktop telemetry subscription.",
                ));
            }
            Command::Profile(ProfileRequest::Save { profile }) => {
                if device.is_none_or(|d| d.uuid != profile.uuid) {
                    return Err(RpcError::new(
                        -32010,
                        "Profile UUID differs from selected GPU.",
                    ));
                }
                target = Some(profile.bdf.clone());
            }
            Command::SimInject(inject) => {
                amd_sim_inject = inject.device.as_str() == SIM_AMD_BDF;
            }
            _ => {}
        }
        (cmd.requires_write(), matches!(cmd, Command::SimInject(_)))
    };
    if (write && !global && !amd_sim_inject && target.is_none())
        || (!amd_sim_inject
            && target
                .as_ref()
                .is_some_and(|bdf| device.is_none_or(|d| &d.bdf != bdf)))
    {
        return Err(RpcError::new(
            -32010,
            "Request does not identify the selected GPU.",
        ));
    }
    Ok(Policy {
        write,
        sim_only,
        global,
        amd_sim_inject,
    })
}

impl Queued {
    pub(crate) fn check_result(&self, result: Value) -> Result<Value, RpcError> {
        if let Some(device) = &self.device {
            for name in ["device", "bdf"] {
                if let Some(raw) = result.get(name) {
                    let matches = raw
                        .as_str()
                        .and_then(|s| s.parse::<PciBdf>().ok())
                        .is_some_and(|bdf| bdf == device.bdf);
                    if !matches {
                        return Err(RpcError::new(-32010, "Reply identifies a different GPU."));
                    }
                }
            }
            if result
                .get("uuid")
                .is_some_and(|v| v.as_str() != Some(device.uuid.as_str()))
            {
                return Err(RpcError::new(
                    -32010,
                    "Reply contains a different GPU UUID.",
                ));
            }
        }
        if let Some(transaction) = self.call.params.get("transaction") {
            if result.get("transaction") != Some(transaction) {
                return Err(RpcError::new(
                    -32010,
                    "Reply identifies a different transaction.",
                ));
            }
        }
        Ok(result)
    }
}
