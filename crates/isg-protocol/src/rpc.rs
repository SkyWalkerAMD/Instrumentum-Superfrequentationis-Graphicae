use crate::{FanPolicy, PciBdf, Profile, SafeguardPolicy, Setting, SimFault, VfCurve, VfEdit};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::io::{self, ErrorKind as IoKind};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

pub const MAX_FRAME: usize = 65_536;
pub const DEFAULT_SOCKET: &str = "/run/isg/isgd.sock";
pub const DEFAULT_STATE: &str = "/var/lib/isg";
pub const DEFAULT_SIM_SOCKET: &str = "/run/isg-sim/device.sock";
pub const SCHEMA_VERSION: u32 = 1;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Request {
    pub jsonrpc: String,
    pub id: u64,
    pub method: String,
    #[serde(default)]
    pub params: Value,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RpcError {
    pub code: i32,
    pub message: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub data: Option<Value>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Query {
    pub device: Option<PciBdf>,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ApplyParams {
    pub device: PciBdf,
    pub settings: Vec<Setting>,
    pub transaction: String,
    #[serde(default = "trial_seconds")]
    pub timeout_s: u32,
}
pub fn trial_seconds() -> u32 {
    30
}
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ConfirmParams {
    pub device: PciBdf,
    pub transaction: String,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DeviceParams {
    pub device: PciBdf,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
pub enum VfRequest {
    Edit {
        curve: VfCurve,
        edit: VfEdit,
    },
    Plan {
        device: PciBdf,
        curve: VfCurve,
        #[serde(default = "crate::automatic_clock_pstate")]
        pstate: u32,
    },
    Apply {
        device: PciBdf,
        curve: VfCurve,
        #[serde(default = "crate::automatic_clock_pstate")]
        pstate: u32,
        transaction: String,
        #[serde(default)]
        accept_driver_ack_and_default_reset: bool,
    },
}
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
pub enum FanRequest {
    Status {
        device: PciBdf,
    },
    Configure {
        device: PciBdf,
        index: u32,
        policy: FanPolicy,
    },
    Manual {
        device: PciBdf,
        index: u32,
        percent: u8,
    },
    Auto {
        device: PciBdf,
        index: u32,
    },
}
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
pub enum SafeguardRequest {
    Status {
        device: PciBdf,
    },
    Configure {
        device: PciBdf,
        policy: SafeguardPolicy,
    },
}
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
pub enum ProfileRequest {
    List {
        device: PciBdf,
    },
    Save {
        profile: Profile,
    },
    Show {
        device: PciBdf,
        name: String,
    },
    Apply {
        device: PciBdf,
        name: String,
        transaction: String,
    },
    SetStartup {
        device: PciBdf,
        name: Option<String>,
    },
    Maintenance {
        device: PciBdf,
        enabled: bool,
    },
}
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct InjectParams {
    pub device: PciBdf,
    pub fault: SimFault,
}

pub async fn read_frame<R: AsyncRead + Unpin>(io: &mut R) -> io::Result<Option<Vec<u8>>> {
    let mut size = [0_u8; 4];
    if io.read(&mut size[..1]).await? == 0 {
        return Ok(None);
    }
    io.read_exact(&mut size[1..]).await?;
    let length = u32::from_be_bytes(size) as usize;
    if !(1..=MAX_FRAME).contains(&length) {
        return Err(io::Error::new(
            IoKind::InvalidData,
            "invalid JSON frame size",
        ));
    }
    let mut data = vec![0; length];
    io.read_exact(&mut data).await?;
    Ok(Some(data))
}
pub async fn write_frame<W: AsyncWrite + Unpin, T: Serialize>(
    io: &mut W,
    value: &T,
) -> io::Result<()> {
    let data = serde_json::to_vec(value).map_err(io::Error::other)?;
    if data.len() > MAX_FRAME {
        return Err(io::Error::new(
            IoKind::InvalidData,
            "JSON frame exceeds limit",
        ));
    }
    io.write_all(&(data.len() as u32).to_be_bytes()).await?;
    io.write_all(&data).await?;
    io.flush().await
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProbeResult {
    pub mode: String,
    pub devices: Vec<crate::DeviceCaps>,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DeviceStatus {
    pub identity: crate::DeviceIdentity,
    pub settings: Vec<Setting>,
    pub pending_transaction: Option<String>,
    pub maintenance: bool,
    pub diagnostics: Vec<crate::IsgError>,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StatusResult {
    pub mode: String,
    pub sleeping: bool,
    pub devices: Vec<DeviceStatus>,
    pub telemetry: crate::TelemetryFrame,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WatchParams {
    pub device: Option<PciBdf>,
    #[serde(default = "watch_interval")]
    pub interval_ms: u64,
}
fn watch_interval() -> u64 {
    1000
}

#[derive(Debug, Clone)]
pub enum Command {
    ProbeCaps(Query),
    Status(Query),
    Watch(WatchParams),
    Apply(ApplyParams),
    Confirm(ConfirmParams),
    Reset(DeviceParams),
    Vf(VfRequest),
    Fan(FanRequest),
    Safeguard(SafeguardRequest),
    Profile(ProfileRequest),
    SimInject(InjectParams),
}
impl Command {
    pub fn decode(request: Request) -> Result<Self, RpcError> {
        if request.jsonrpc != "2.0" || request.id == 0 {
            return Err(RpcError::new(
                -32600,
                "expected JSON-RPC 2.0 and a positive integer id",
            ));
        }
        let p = if request.params.is_null() {
            serde_json::json!({})
        } else {
            request.params
        };
        macro_rules! params {
            ($variant:ident) => {
                serde_json::from_value(p)
                    .map(Self::$variant)
                    .map_err(|e| RpcError::new(-32602, e.to_string()))
            };
        }
        match request.method.as_str() {
            "probe-caps" => params!(ProbeCaps),
            "status" => params!(Status),
            "watch" => params!(Watch),
            "apply" => params!(Apply),
            "confirm" => params!(Confirm),
            "reset" => params!(Reset),
            "vf" => params!(Vf),
            "fan" => params!(Fan),
            "safeguard" => params!(Safeguard),
            "profile" => params!(Profile),
            "sim-inject" => params!(SimInject),
            _ => Err(RpcError::new(-32601, "unknown method")),
        }
    }
    pub fn requires_write(&self) -> bool {
        !matches!(
            self,
            Self::ProbeCaps(_)
                | Self::Status(_)
                | Self::Watch(_)
                | Self::Vf(VfRequest::Edit { .. } | VfRequest::Plan { .. })
                | Self::Fan(FanRequest::Status { .. })
                | Self::Safeguard(SafeguardRequest::Status { .. })
                | Self::Profile(ProfileRequest::List { .. } | ProfileRequest::Show { .. })
        )
    }
}
impl RpcError {
    pub fn new(code: i32, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
            data: None,
        }
    }
}
impl From<crate::IsgError> for RpcError {
    fn from(e: crate::IsgError) -> Self {
        use crate::ErrorKind::*;
        let code = match e.kind {
            Invalid => -32602,
            Unsupported => -32004,
            Permission => -32003,
            Unavailable => -32001,
            DeviceLost => -32005,
            Conflict => -32009,
            Timeout => -32011,
            Stale => -32010,
            Readback => -32012,
            Io => -32013,
            Internal => -32603,
        };
        Self {
            code,
            message: e.message,
            data: Some(serde_json::json!({"kind":e.kind})),
        }
    }
}
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(untagged)]
pub enum Response {
    Success(SuccessResponse),
    Failure(ErrorResponse),
}
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SuccessResponse {
    pub jsonrpc: String,
    pub id: u64,
    pub result: Value,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ErrorResponse {
    pub jsonrpc: String,
    pub id: Option<u64>,
    pub error: RpcError,
}
impl Response {
    pub fn ok(id: u64, result: Value) -> Self {
        Self::Success(SuccessResponse {
            jsonrpc: "2.0".into(),
            id,
            result,
        })
    }
    pub fn error(id: Option<u64>, error: RpcError) -> Self {
        Self::Failure(ErrorResponse {
            jsonrpc: "2.0".into(),
            id,
            error,
        })
    }
}
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Notification {
    pub jsonrpc: String,
    pub method: String,
    pub params: Value,
}
