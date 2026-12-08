//! Device-bound GPU observations, tuning and standalone compute jobs.
mod tuning;
mod validation;
mod worker;

pub use tuning::*;
pub use worker::*;

use crate::{IsgError, IsgResult, PciBdf, Reading, Request, RpcError, SampleStatus, TimeBasis};
use serde::{de::DeserializeOwned, Deserialize, Serialize};
use std::collections::BTreeSet;

/// Each work unit is one u32 compared after fence completion and readback.
pub const MAX_EXPECTED_WORK: u64 = 1 << 30;
pub const MAX_STRESS_TIMEOUT_MS: u64 = 3_600_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GpuVendor {
    Nvidia,
    Amd,
}

/// The daemon issues the generation for this instance of the observed device.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GpuBinding {
    pub bdf: PciBdf,
    pub uuid: Option<String>,
    pub generation: u64,
    pub vendor: GpuVendor,
}

#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct GpuQuery {
    pub device: Option<PciBdf>,
    pub require_sim: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GpuObservation {
    pub binding: GpuBinding,
    pub provider: String,
    pub readings: Vec<Reading>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GpuObservations {
    pub simulated: bool,
    pub devices: Vec<GpuObservation>,
}

impl GpuObservation {
    pub fn validate(&self) -> IsgResult<()> {
        self.binding.validate()?;
        if self.provider.trim().is_empty() {
            return Err(IsgError::invalid("GPU observation lacks a provider"));
        }
        let mut streams = BTreeSet::new();
        for reading in &self.readings {
            let key = &reading.key;
            if key.device_id != self.binding.bdf.as_str()
                && Some(key.device_id.as_str()) != self.binding.uuid.as_deref()
            {
                return Err(IsgError::invalid("GPU reading belongs to another device"));
            }
            if [
                &key.provider,
                &key.channel_id,
                &key.metric,
                &key.unit,
                &reading.provider_epoch,
            ]
            .iter()
            .any(|value| value.trim().is_empty())
                || reading.ttl_ns == 0
            {
                return Err(IsgError::invalid(
                    "GPU reading lacks provenance, unit or TTL",
                ));
            }
            if reading.value.is_some_and(|value| !value.is_finite()) {
                return Err(IsgError::invalid("GPU reading has a non-finite value"));
            }
            if reading.status == SampleStatus::Ok
                && (reading.value.is_none()
                    || reading.collected_at_mono_ns.is_none()
                    || reading.time_basis == TimeBasis::Unknown)
            {
                return Err(IsgError::invalid(
                    "successful GPU reading lacks a timed value",
                ));
            }
            if !streams.insert(key) {
                return Err(IsgError::invalid("duplicate GPU reading stream"));
            }
        }
        Ok(())
    }
}

impl GpuObservations {
    pub fn validate(&self) -> IsgResult<()> {
        let mut addresses = BTreeSet::new();
        for device in &self.devices {
            device.validate()?;
            if !addresses.insert(&device.binding.bdf) {
                return Err(IsgError::invalid("duplicate GPU PCI address in inventory"));
            }
        }
        Ok(())
    }
}

impl GpuQuery {
    /// Inventory returns the verified identity and provider for each card without sampling it.
    pub fn validate_inventory_response(&self, observations: &GpuObservations) -> IsgResult<()> {
        if observations
            .devices
            .iter()
            .any(|gpu| !gpu.readings.is_empty())
        {
            return Err(IsgError::invalid("GPU inventory includes sensor readings"));
        }
        self.validate_response(observations)
    }

    pub fn validate_response(&self, observations: &GpuObservations) -> IsgResult<()> {
        observations.validate()?;
        if self.require_sim && !observations.simulated {
            return Err(IsgError::invalid(
                "GPU response did not use the requested simulator",
            ));
        }
        if let Some(bdf) = &self.device {
            if observations
                .devices
                .iter()
                .any(|gpu| &gpu.binding.bdf != bdf)
            {
                return Err(IsgError::invalid(
                    "GPU response contains an unrequested device",
                ));
            }
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StressWorkload {
    Vram,
    Interconnect,
}

impl StressWorkload {
    /// VRAM reads and writes one word. Interconnect uploads and downloads one word.
    pub fn bytes_for_work(self, completed_work: u64) -> Option<u64> {
        completed_work.checked_mul(8)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StressPlan {
    pub binding: GpuBinding,
    pub workload: StressWorkload,
    pub expected_min_work: u64,
    pub timeout_ms: u64,
    pub seed: u32,
    #[serde(default)]
    pub require_sim: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StressLookup {
    pub binding: GpuBinding,
    pub run_id: u64,
    #[serde(default)]
    pub require_sim: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TerminationReason {
    Completed,
    Cancelled,
    TimedOut,
    GpuHang,
    DeviceLost,
    DriverReset,
    OutOfMemory,
    DataMismatch,
    WorkerExit,
    ProtocolError,
    Unsupported,
    InsufficientWork,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ComputeBackend {
    Simulator,
    VulkanHardware,
    VulkanSoftware,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BandwidthTimeBasis {
    DeviceTimestamp,
    HostRoundTrip,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BandwidthSample {
    pub bytes: u64,
    pub elapsed_ns: u64,
    pub time_basis: BandwidthTimeBasis,
}

/// Public job state. Its wire representation includes the derived `passed` field.
#[derive(Debug, Clone, PartialEq)]
pub struct StressStatus {
    pub run_id: u64,
    pub binding: GpuBinding,
    pub simulated: bool,
    pub workload: StressWorkload,
    pub expected_min_work: u64,
    pub completed_work: u64,
    pub data_errors: u64,
    pub termination_reason: Option<TerminationReason>,
    pub vram_gib_s: Option<f64>,
    pub interconnect_gb_s: Option<f64>,
    pub backend: Option<ComputeBackend>,
    pub measurement: Option<BandwidthSample>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "method", content = "params", deny_unknown_fields)]
pub enum V04Command {
    #[serde(rename = "gpu.inventory")]
    GpuInventory(GpuQuery),
    #[serde(rename = "gpu.observations")]
    GpuObservations(GpuQuery),
    #[serde(rename = "stress.start")]
    StressStart(StressPlan),
    #[serde(rename = "stress.status")]
    StressStatus(StressLookup),
    #[serde(rename = "stress.cancel")]
    StressCancel(StressLookup),
    #[serde(rename = "vf.read")]
    VfRead(VfRead),
    #[serde(rename = "vf.write")]
    VfWrite(VfWrite),
    #[serde(rename = "amd.tuning.read")]
    AmdTuningRead(AmdTuningRead),
    #[serde(rename = "amd.tuning.write")]
    AmdTuningWrite(AmdTuningWrite),
}

impl V04Command {
    /// Unclaimed methods continue through the existing v0.3 and legacy dispatchers.
    pub fn decode(request: &Request) -> Option<Result<Self, RpcError>> {
        fn params<T: DeserializeOwned>(request: &Request) -> Result<T, RpcError> {
            if request.jsonrpc != "2.0" || request.id == 0 {
                return Err(RpcError::new(
                    -32600,
                    "expected JSON-RPC 2.0 and a positive id",
                ));
            }
            let value = match &request.params {
                serde_json::Value::Null => serde_json::json!({}),
                serde_json::Value::Object(_) => request.params.clone(),
                _ => return Err(RpcError::new(-32602, "expected named GPU parameters")),
            };
            // Serde can decode a struct from positional elements. These RPCs use
            // named objects for identity, tuning and individual control points.
            for field in ["binding", "tuning"] {
                if value.get(field).is_some_and(|item| !item.is_object()) {
                    return Err(RpcError::new(-32602, format!("{field} must be an object")));
                }
            }
            for path in ["/points", "/tuning/fan_curve"] {
                if let Some(rows) = value.pointer(path).and_then(serde_json::Value::as_array) {
                    if rows.iter().any(|row| !row.is_object()) {
                        return Err(RpcError::new(-32602, "expected named control points"));
                    }
                }
            }
            serde_json::from_value(value).map_err(|error| RpcError::new(-32602, error.to_string()))
        }
        let decoded = match request.method.as_str() {
            "gpu.inventory" => params(request).map(Self::GpuInventory),
            "gpu.observations" => params(request).map(Self::GpuObservations),
            "stress.start" => params(request).map(Self::StressStart),
            "stress.status" => params(request).map(Self::StressStatus),
            "stress.cancel" => params(request).map(Self::StressCancel),
            "vf.read" => params(request).map(Self::VfRead),
            "vf.write" => params(request).map(Self::VfWrite),
            "amd.tuning.read" => params(request).map(Self::AmdTuningRead),
            "amd.tuning.write" => params(request).map(Self::AmdTuningWrite),
            _ => return None,
        };
        Some(decoded.and_then(|command| {
            command.validate()?;
            Ok(command)
        }))
    }

    pub fn validate(&self) -> IsgResult<()> {
        match self {
            Self::GpuInventory(_) | Self::GpuObservations(_) => Ok(()),
            Self::StressStart(plan) => plan.validate(),
            Self::StressStatus(request) | Self::StressCancel(request) => request.validate(),
            Self::VfRead(request) => request.validate(),
            Self::VfWrite(request) => request.validate(),
            Self::AmdTuningRead(request) => request.validate(),
            Self::AmdTuningWrite(request) => request.validate(),
        }
    }

    pub fn requires_write(&self) -> bool {
        matches!(
            self,
            Self::StressStart(_)
                | Self::StressCancel(_)
                | Self::VfWrite(_)
                | Self::AmdTuningWrite(_)
        )
    }
}
