use super::{
    BandwidthSample, BandwidthTimeBasis, ComputeBackend, GpuBinding, StressLookup, StressPlan,
    StressStatus, StressWorkload, TerminationReason, MAX_EXPECTED_WORK, MAX_STRESS_TIMEOUT_MS,
};
use crate::{IsgError, IsgResult};
use serde::{ser::SerializeStruct, Deserialize, Deserializer, Serialize, Serializer};

impl GpuBinding {
    pub fn validate(&self) -> IsgResult<()> {
        // PciBdf already guarantees a canonical bus address. UUIDs are opaque to the protocol.
        if self.generation == 0 {
            return Err(IsgError::invalid("GPU generation must be nonzero"));
        }
        if let Some(uuid) = &self.uuid {
            if uuid.is_empty()
                || uuid.len() > 256
                || uuid.trim() != uuid
                || uuid.chars().any(char::is_control)
            {
                return Err(IsgError::invalid("invalid GPU UUID"));
            }
        }
        Ok(())
    }
}

fn validate_expected_work(work: u64) -> IsgResult<()> {
    if !(1..=MAX_EXPECTED_WORK).contains(&work) {
        return Err(IsgError::invalid(
            "stress minimum work is outside its bounds",
        ));
    }
    Ok(())
}

fn validate_run_id(id: u64) -> IsgResult<()> {
    if id == 0 {
        return Err(IsgError::invalid("stress run ID must be nonzero"));
    }
    Ok(())
}

impl StressPlan {
    pub fn validate(&self) -> IsgResult<()> {
        self.binding.validate()?;
        validate_expected_work(self.expected_min_work)?;
        if !(1..=MAX_STRESS_TIMEOUT_MS).contains(&self.timeout_ms) {
            return Err(IsgError::invalid("stress timeout is outside its bounds"));
        }
        Ok(())
    }
}

impl StressLookup {
    pub fn validate(&self) -> IsgResult<()> {
        self.binding.validate()?;
        validate_run_id(self.run_id)
    }
}

impl BandwidthSample {
    /// Return the workload's published unit for an interval with the matching time basis.
    pub fn rate(&self, workload: StressWorkload) -> Option<f64> {
        if self.elapsed_ns == 0 {
            return None;
        }
        let bytes_per_ns = self.bytes as f64 / self.elapsed_ns as f64;
        match (workload, self.time_basis) {
            (StressWorkload::Vram, BandwidthTimeBasis::DeviceTimestamp) => {
                Some(bytes_per_ns * (1_000_000_000.0 / 1_073_741_824.0))
            }
            (StressWorkload::Interconnect, BandwidthTimeBasis::HostRoundTrip) => Some(bytes_per_ns),
            _ => None,
        }
    }
}

impl StressStatus {
    pub fn new(run_id: u64, plan: &StressPlan, simulated: bool) -> Self {
        Self {
            run_id,
            binding: plan.binding.clone(),
            simulated,
            workload: plan.workload,
            expected_min_work: plan.expected_min_work,
            completed_work: 0,
            data_errors: 0,
            termination_reason: None,
            vram_gib_s: None,
            interconnect_gb_s: None,
            backend: simulated.then_some(ComputeBackend::Simulator),
            measurement: None,
        }
    }

    pub fn passed(&self) -> bool {
        self.termination_reason == Some(TerminationReason::Completed)
            && self.expected_min_work != 0
            && self.completed_work >= self.expected_min_work
            && self.data_errors == 0
    }

    pub fn validate(&self) -> IsgResult<()> {
        self.binding.validate()?;
        validate_run_id(self.run_id)?;
        validate_expected_work(self.expected_min_work)?;
        if self.data_errors > self.completed_work {
            return Err(IsgError::invalid("more mismatches than compared work"));
        }
        if let Some(backend) = self.backend {
            if self.simulated != (backend == ComputeBackend::Simulator) {
                return Err(IsgError::invalid(
                    "stress backend disagrees with simulation mode",
                ));
            }
        }
        let rate = if let Some(sample) = &self.measurement {
            if !matches!(
                self.backend,
                Some(ComputeBackend::VulkanHardware | ComputeBackend::VulkanSoftware)
            ) {
                return Err(IsgError::invalid(
                    "bandwidth measurement requires a Vulkan backend",
                ));
            }
            if self.completed_work == 0 || sample.bytes == 0 {
                return Err(IsgError::invalid(
                    "bandwidth measurement requires compared work",
                ));
            }
            if self.workload.bytes_for_work(self.completed_work) != Some(sample.bytes) {
                return Err(IsgError::invalid(
                    "bandwidth bytes disagree with compared work",
                ));
            }
            let computed = sample
                .rate(self.workload)
                .filter(|value| value.is_finite() && *value > 0.0)
                .ok_or_else(|| {
                    IsgError::invalid(
                        "bandwidth measurement requires positive duration and matching time basis",
                    )
                })?;
            Some(computed)
        } else {
            None
        };
        let (vram_rate, interconnect_rate) = match self.workload {
            StressWorkload::Vram => (rate, None),
            StressWorkload::Interconnect => (None, rate),
        };
        if !rates_match(self.vram_gib_s, vram_rate)
            || !rates_match(self.interconnect_gb_s, interconnect_rate)
        {
            return Err(IsgError::invalid(
                "stress bandwidth disagrees with measurement or workload",
            ));
        }
        Ok(())
    }
}

fn rates_match(reported: Option<f64>, measured: Option<f64>) -> bool {
    match (reported, measured) {
        (None, None) => true,
        // Allow rounding through JSON or equivalent orders of floating-point conversion.
        (Some(value), Some(expected)) if value.is_finite() && value >= 0.0 => {
            (value - expected).abs() <= 4.0 * f64::EPSILON * expected
        }
        _ => false,
    }
}

impl Serialize for StressStatus {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        self.validate().map_err(serde::ser::Error::custom)?;
        let mut wire = serializer.serialize_struct("StressStatus", 13)?;
        wire.serialize_field("run_id", &self.run_id)?;
        wire.serialize_field("binding", &self.binding)?;
        wire.serialize_field("simulated", &self.simulated)?;
        wire.serialize_field("workload", &self.workload)?;
        wire.serialize_field("expected_min_work", &self.expected_min_work)?;
        wire.serialize_field("completed_work", &self.completed_work)?;
        wire.serialize_field("data_errors", &self.data_errors)?;
        wire.serialize_field("termination_reason", &self.termination_reason)?;
        wire.serialize_field("vram_gib_s", &self.vram_gib_s)?;
        wire.serialize_field("interconnect_gb_s", &self.interconnect_gb_s)?;
        wire.serialize_field("backend", &self.backend)?;
        wire.serialize_field("measurement", &self.measurement)?;
        wire.serialize_field("passed", &self.passed())?;
        wire.end()
    }
}

impl<'de> Deserialize<'de> for StressStatus {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        #[serde(deny_unknown_fields)]
        struct WireStatus {
            run_id: u64,
            binding: GpuBinding,
            simulated: bool,
            workload: StressWorkload,
            expected_min_work: u64,
            completed_work: u64,
            data_errors: u64,
            termination_reason: Option<TerminationReason>,
            vram_gib_s: Option<f64>,
            interconnect_gb_s: Option<f64>,
            backend: Option<ComputeBackend>,
            measurement: Option<BandwidthSample>,
            passed: bool,
        }

        let wire = WireStatus::deserialize(deserializer)?;
        let status = Self {
            run_id: wire.run_id,
            binding: wire.binding,
            simulated: wire.simulated,
            workload: wire.workload,
            expected_min_work: wire.expected_min_work,
            completed_work: wire.completed_work,
            data_errors: wire.data_errors,
            termination_reason: wire.termination_reason,
            vram_gib_s: wire.vram_gib_s,
            interconnect_gb_s: wire.interconnect_gb_s,
            backend: wire.backend,
            measurement: wire.measurement,
        };
        status.validate().map_err(serde::de::Error::custom)?;
        if wire.passed != status.passed() {
            return Err(serde::de::Error::custom(
                "stress passed disagrees with verified outcome",
            ));
        }
        Ok(status)
    }
}
