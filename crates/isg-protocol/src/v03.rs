//! Additive daemon methods and telemetry provider version 2.
use crate::{
    DeviceParams, EmptyParams, IsgError, IsgResult, PciBdf, PluginStatus, Request, RpcError,
    Sample, TimeBasis, VfCurve,
};
use serde::{Deserialize, Serialize};

pub const RECORDING_VERSION_V1: u32 = 1;
pub const RECORDING_VERSION_V2: u32 = 2;

fn default_recording_version() -> u32 {
    RECORDING_VERSION_V1
}

fn is_recording_v1(version: &u32) -> bool {
    *version == RECORDING_VERSION_V1
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct ScanLimits {
    pub max_temp_mc: u32,
    pub max_power_mw: u32,
    pub max_voltage_mv: u32,
}

impl Default for ScanLimits {
    fn default() -> Self {
        Self {
            max_temp_mc: 80_000,
            max_power_mw: 250_000,
            max_voltage_mv: 1_100,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ScanStartParams {
    pub device: PciBdf,
    #[serde(default)]
    pub limits: ScanLimits,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ScanJobParams {
    pub device: PciBdf,
    pub job_id: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ScanApplyParams {
    pub device: PciBdf,
    pub job_id: u64,
    pub transaction: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ScanPhase {
    Idle,
    MeasureQuantum,
    Probe,
    Stress,
    Restoring,
    Completed,
    Cancelled,
    Aborted,
    RestoreFailed,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScanAnchor {
    pub index: u16,
    pub voltage_mv: u32,
    pub offset_mhz: i32,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ScanProgress {
    pub device: PciBdf,
    pub job_id: Option<u64>,
    pub phase: ScanPhase,
    pub limits: ScanLimits,
    pub anchor: Option<u8>,
    pub voltage_mv: Option<u32>,
    pub frequency_mhz: Option<i32>,
    pub quantum_mhz: Option<u32>,
    pub anchors: Vec<ScanAnchor>,
    pub confidence_pct: Option<u8>,
    pub restored: bool,
    pub reason: Option<String>,
    pub curve: Option<VfCurve>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProviderParams {
    pub provider: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProviderHealth {
    pub provider: String,
    pub protocol_version: u32,
    pub online: bool,
    pub stale: bool,
    pub source_count: u32,
    pub last_poll_mono_ns: Option<u64>,
    pub latency_ms: Option<u64>,
}

/// Provider identity and TTL are cross-checked against the authenticated session and catalogue.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PluginSampleV2 {
    pub id: String,
    pub provider: String,
    pub status: PluginStatus,
    pub value: Option<f64>,
    pub sample_seq: Option<u64>,
    pub collected_at_mono_ns: Option<u64>,
    pub time_basis: TimeBasis,
    pub ttl_ms: u64,
    pub stale: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PluginPollV2 {
    pub provider_epoch: String,
    pub revision: u32,
    pub samples: Vec<PluginSampleV2>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct RecordStartParams {
    pub max_duration_secs: u32,
    pub max_bytes: u64,
    #[serde(
        default = "default_recording_version",
        skip_serializing_if = "is_recording_v1"
    )]
    pub version: u32,
}

impl Default for RecordStartParams {
    fn default() -> Self {
        Self {
            max_duration_secs: 300,
            max_bytes: 8 * 1024 * 1024,
            version: RECORDING_VERSION_V1,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RecordStatus {
    pub recording_id: u64,
    pub active: bool,
    pub bytes: u64,
    pub dropped: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<u32>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RecordReadParams {
    pub recording_id: u64,
    pub offset: u64,
    pub limit: u16,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RecordPage {
    pub recording_id: u64,
    pub next_offset: u64,
    pub data: Vec<u8>,
    pub eof: bool,
}

/// Local replay cursor, measured from the first recording entry.
#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct ReplayControl {
    pub position_ns: u64,
    pub paused: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RecordedSample {
    #[serde(flatten)]
    pub sample: Sample,
    pub ttl_ms: u64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RecordingLine {
    pub version: u32,
    pub at_mono_ns: u64,
    #[serde(flatten)]
    pub event: RecordingEvent,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum RecordingEvent {
    Frame {
        bus_epoch: u64,
        frame_seq: u64,
        samples: Vec<RecordedSample>,
    },
    Safeguard {
        device: PciBdf,
        connector: String,
        ceiling_mw: Option<u32>,
    },
    Scanner {
        progress: Box<ScanProgress>,
    },
    Gap {
        dropped: u64,
    },
    GpuObservations {
        observations: Box<crate::v04::GpuObservations>,
    },
    StressStatus {
        status: Box<crate::v04::StressStatus>,
    },
}

impl RecordingEvent {
    pub fn min_version(&self) -> u32 {
        match self {
            Self::Frame { .. }
            | Self::Safeguard { .. }
            | Self::Scanner { .. }
            | Self::Gap { .. } => RECORDING_VERSION_V1,
            Self::GpuObservations { .. } | Self::StressStatus { .. } => RECORDING_VERSION_V2,
        }
    }

    pub fn validate(&self) -> IsgResult<()> {
        match self {
            Self::Frame { .. } | Self::Safeguard { .. } | Self::Scanner { .. } => Ok(()),
            Self::Gap { dropped } => {
                if *dropped == 0 {
                    return Err(IsgError::invalid(
                        "recording gap must account for at least one dropped entry",
                    ));
                }
                Ok(())
            }
            Self::GpuObservations { observations } => observations.validate(),
            Self::StressStatus { status } => status.validate(),
        }
    }
}

impl RecordingLine {
    pub fn validate(&self) -> IsgResult<()> {
        if !matches!(self.version, RECORDING_VERSION_V1 | RECORDING_VERSION_V2) {
            return Err(IsgError::invalid("recording version must be 1 or 2"));
        }
        if self.event.min_version() > self.version {
            return Err(IsgError::invalid(
                "recording event requires a newer recording version",
            ));
        }
        self.event.validate()
    }
}

/// Recorded GPU observations snapshot returned by offline replay queries.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RecordedObservations {
    pub captured_at_mono_ns: u64,
    pub observations: crate::v04::GpuObservations,
}

/// Standalone stress run projection at an offline replay playhead position.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ReplayedStressRun {
    pub at_mono_ns: u64,
    pub position_ns: u64,
    pub status: crate::v04::StressStatus,
    pub gap_after: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AcceptanceMode {
    Sim,
    Hardware,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AcceptanceProfile {
    AmdV04,
    V04Readonly,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StepOutcome {
    Passed,
    Failed,
    Unsupported,
    Skipped,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AcceptanceStep {
    pub step: String,
    pub outcome: StepOutcome,
    /// Stable reason code suitable for public evidence.
    pub reason: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AcceptanceReport {
    pub version: u32,
    pub mode: AcceptanceMode,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub profile: Option<AcceptanceProfile>,
    pub reversible_trial_secs: u32,
    pub passed: bool,
    pub steps: Vec<AcceptanceStep>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "method", content = "params", rename_all = "kebab-case")]
pub enum V03Command {
    ScanStart(ScanStartParams),
    ScanStatus(DeviceParams),
    ScanCancel(ScanJobParams),
    ScanApplyResult(ScanApplyParams),
    PluginList(EmptyParams),
    PluginStatus(ProviderParams),
    PluginRegister(ProviderParams),
    RecordStart(RecordStartParams),
    RecordStop(EmptyParams),
    RecordStatus(EmptyParams),
    RecordRead(RecordReadParams),
}

impl V03Command {
    pub fn decode(request: &Request) -> Option<Result<Self, RpcError>> {
        use serde::de::DeserializeOwned;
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
            "scan-start" => params(request).map(Self::ScanStart),
            "scan-status" => params(request).map(Self::ScanStatus),
            "scan-cancel" => params(request).map(Self::ScanCancel),
            "scan-apply-result" => params(request).map(Self::ScanApplyResult),
            "plugin-list" => params(request).map(Self::PluginList),
            "plugin-status" => params(request).map(Self::PluginStatus),
            "plugin-register" => params(request).map(Self::PluginRegister),
            "record-start" => params::<RecordStartParams>(request).and_then(|p| {
                if !matches!(p.version, RECORDING_VERSION_V1 | RECORDING_VERSION_V2) {
                    return Err(RpcError::new(-32602, "recording version must be 1 or 2"));
                }
                Ok(Self::RecordStart(p))
            }),
            "record-stop" => params(request).map(Self::RecordStop),
            "record-status" => params(request).map(Self::RecordStatus),
            "record-read" => params(request).map(Self::RecordRead),
            _ => return None,
        })
    }

    pub fn requires_write(&self) -> bool {
        matches!(
            self,
            Self::ScanStart(_)
                | Self::ScanCancel(_)
                | Self::ScanApplyResult(_)
                | Self::PluginRegister(_)
                | Self::RecordStart(_)
                | Self::RecordStop(_)
        )
    }
}
