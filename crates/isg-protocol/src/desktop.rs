use crate::{
    DeviceParams, PciBdf, PsuFrame, Request, RpcError, SafeguardPolicy, Sample, StreamKey,
    TrialPhase, VfCurve, VfPlan,
};
use serde::{de::DeserializeOwned, Deserialize, Serialize};

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EmptyParams {}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EffectiveRole {
    Administrator,
    Monitor,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WhoAmI {
    pub can_write: bool,
    pub effective_role: EffectiveRole,
    pub sim_mode: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TelemetryCursor {
    pub bus_epoch: u64,
    pub frame_seq: u64,
}

#[derive(Debug, Default, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DeltaParams {
    pub device: Option<PciBdf>,
    pub cursor: Option<TelemetryCursor>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TelemetryDelta {
    pub cursor: TelemetryCursor,
    pub reset: bool,
    pub published_at_mono_ns: u64,
    pub samples: Vec<Sample>,
    pub removed: Vec<StreamKey>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct VfPreviewParams {
    pub device: PciBdf,
    pub curve: VfCurve,
    #[serde(default = "crate::automatic_clock_pstate")]
    pub pstate: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VfPreview {
    pub device: PciBdf,
    pub voltage_mv: Vec<f64>,
    pub target_mhz: Vec<f64>,
    pub plan: VfPlan,
    pub clamp_notes: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WatchdogStatus {
    pub device: PciBdf,
    pub observed_mono_ns: u64,
    pub transaction: Option<String>,
    pub phase: Option<TrialPhase>,
    pub deadline_mono_ns: Option<u64>,
    pub remaining_ms: Option<u64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum SimScenario {
    ThermalCycle,
    PinImbalance,
    StaleTelemetry,
    WatchdogTimeout,
    ExternalFan,
    DriverMix,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ScenarioParams {
    pub device: PciBdf,
    pub scenario: SimScenario,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ScenarioResult {
    pub device: PciBdf,
    pub scenario: SimScenario,
    pub applied_steps: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GuardEvent {
    pub at_mono_ns: u64,
    pub connector: String,
    pub message: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ConnectorStatus {
    pub connector: String,
    pub policy: Option<SafeguardPolicy>,
    pub latest: Option<PsuFrame>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GuardDetail {
    pub device: PciBdf,
    pub connectors: Vec<ConnectorStatus>,
    pub device_min_mw: Option<u32>,
    pub default_mw: Option<u32>,
    pub protection_ceiling_mw: Option<u32>,
    pub acknowledged: bool,
    pub events: Vec<GuardEvent>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BootGuardStatus {
    pub device: PciBdf,
    pub startup_profile: Option<String>,
    pub maintenance: bool,
    pub pending_transaction: Option<String>,
    pub inhibited: bool,
}

/// Additive 0.2 methods share the original length-prefixed JSON-RPC envelope.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "method", content = "params", rename_all = "kebab-case")]
pub enum DesktopCommand {
    Whoami(EmptyParams),
    TelemetryDelta(DeltaParams),
    VfPreview(VfPreviewParams),
    WatchdogStatus(DeviceParams),
    SimScenario(ScenarioParams),
    SafeguardDetail(DeviceParams),
    SafeguardAck(DeviceParams),
    BootguardStatus(DeviceParams),
}

impl DesktopCommand {
    pub fn decode(request: &Request) -> Option<Result<Self, RpcError>> {
        fn params<T: DeserializeOwned>(request: &Request) -> Result<T, RpcError> {
            if request.jsonrpc != "2.0" || request.id == 0 {
                return Err(RpcError::new(-32600, "invalid JSON-RPC version or id"));
            }
            let value = if request.params.is_null() {
                serde_json::json!({})
            } else {
                request.params.clone()
            };
            serde_json::from_value(value).map_err(|e| RpcError::new(-32602, e.to_string()))
        }
        Some(match request.method.as_str() {
            "whoami" => params(request).map(Self::Whoami),
            "telemetry-delta" => params(request).map(Self::TelemetryDelta),
            "vf-preview" => params(request).map(Self::VfPreview),
            "watchdog-status" => params(request).map(Self::WatchdogStatus),
            "sim-scenario" => params(request).map(Self::SimScenario),
            "safeguard-detail" => params(request).map(Self::SafeguardDetail),
            "safeguard-ack" => params(request).map(Self::SafeguardAck),
            "bootguard-status" => params(request).map(Self::BootguardStatus),
            _ => return None,
        })
    }

    pub fn requires_write(&self) -> bool {
        matches!(self, Self::SimScenario(_) | Self::SafeguardAck(_))
    }
}
