use crate::{clamp_tuning, validate_tuning};
use isg_protocol::v04::{
    AmdFanAnchor, AmdRange, AmdTuning, AmdTuningCaps, AmdTuningRead, AmdTuningState,
    AmdTuningWrite, GpuBinding, GpuObservation, GpuVendor,
};
use isg_protocol::{
    AmdSimScenario, ErrorKind, IsgError, IsgResult, Reading, SampleStatus, StreamKey, TimeBasis,
};
use std::collections::BTreeSet;
use std::sync::atomic::{AtomicU64, Ordering};

const PROVIDER: &str = "sim-amdgpu";
const DEFAULT_UUID: &str = "SIM-AMD-7E00";
const DEFAULT_TEMPERATURE_C: f64 = 38.0;
const TTL_NS: u64 = 1_000_000_000;

/// Deterministic fault and scenario injections targeting only the in-memory AMD simulator.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SimAmdFault {
    LoseDevice,
    Reconnect,
    GenerationChange,
    ReplaceDevice {
        uuid: String,
    },
    AmdTuningFault {
        read: Option<ErrorKind>,
        write: Option<ErrorKind>,
    },
    AmdTuningCaps {
        capabilities: AmdTuningCaps,
    },
    Temperature {
        c: i32,
    },
    Stale {
        metric: String,
    },
    ClearFaults,
    Scenario(AmdSimScenario),
}

/// One in-memory device with its own synthetic capabilities, settings and idle sensors.
pub struct SimAmd {
    state: AmdTuningState,
    next_sample: AtomicU64,
    online: bool,
    read_fault: Option<ErrorKind>,
    write_fault: Option<ErrorKind>,
    temperature_c: f64,
    stale_metrics: BTreeSet<String>,
}

fn range(min: i32, max: i32, step: u32, origin: i32) -> AmdRange {
    AmdRange {
        min,
        max,
        step: Some(step),
        step_origin: Some(origin),
    }
}

fn default_capabilities() -> AmdTuningCaps {
    AmdTuningCaps {
        core_min_mhz: Some(range(300, 2500, 25, 300)),
        core_max_mhz: Some(range(500, 3000, 25, 500)),
        voltage_offset_mv: Some(range(-150, 50, 5, 0)),
        fan_temperature_c: Some(range(20, 100, 1, 20)),
        fan_duty_percent: Some(range(0, 100, 1, 0)),
    }
}

fn overdrive_clamp_capabilities() -> AmdTuningCaps {
    AmdTuningCaps {
        core_min_mhz: Some(range(300, 2000, 50, 300)),
        core_max_mhz: Some(range(500, 2200, 50, 500)),
        voltage_offset_mv: Some(range(-100, 0, 10, 0)),
        fan_temperature_c: Some(range(20, 100, 1, 20)),
        fan_duty_percent: Some(range(0, 100, 1, 0)),
    }
}

fn default_tuning() -> AmdTuning {
    AmdTuning {
        core_min_mhz: 500,
        core_max_mhz: 2400,
        voltage_offset_mv: 0,
        fan_curve: [(35, 0), (50, 25), (65, 50), (80, 75), (95, 100)].map(
            |(temperature_c, duty_percent)| AmdFanAnchor {
                temperature_c,
                duty_percent,
            },
        ),
    }
}

fn validate_tuning_fault(kind: ErrorKind) -> IsgResult<()> {
    match kind {
        ErrorKind::Unsupported
        | ErrorKind::Permission
        | ErrorKind::Unavailable
        | ErrorKind::DeviceLost
        | ErrorKind::Conflict
        | ErrorKind::Timeout
        | ErrorKind::Readback
        | ErrorKind::Io => Ok(()),
        ErrorKind::Invalid | ErrorKind::Internal | ErrorKind::Stale => Err(IsgError::invalid(
            format!("unsupported simulated AMD tuning fault kind: {kind:?}"),
        )),
    }
}

fn validate_uuid(uuid: &str) -> IsgResult<()> {
    if uuid.is_empty()
        || uuid.len() > 256
        || uuid.trim() != uuid
        || uuid.chars().any(char::is_control)
    {
        return Err(IsgError::invalid("invalid simulated AMD GPU UUID"));
    }
    Ok(())
}

fn fault_sample_status(kind: ErrorKind) -> SampleStatus {
    match kind {
        ErrorKind::Unsupported => SampleStatus::Unsupported,
        ErrorKind::Permission => SampleStatus::PermissionDenied,
        ErrorKind::Timeout => SampleStatus::Timeout,
        _ => SampleStatus::Unavailable,
    }
}

impl SimAmd {
    /// Create the fixture for the daemon's nonzero device generation.
    pub fn new(generation: u64) -> Self {
        let binding = GpuBinding {
            bdf: "0000:7e:00.0"
                .parse()
                .expect("valid simulation PCI address"),
            uuid: Some(DEFAULT_UUID.into()),
            generation,
            vendor: GpuVendor::Amd,
        };
        Self {
            state: AmdTuningState {
                binding,
                simulated: true,
                capabilities: default_capabilities(),
                tuning: default_tuning(),
            },
            next_sample: AtomicU64::new(1),
            online: true,
            read_fault: None,
            write_fault: None,
            temperature_c: DEFAULT_TEMPERATURE_C,
            stale_metrics: BTreeSet::new(),
        }
    }

    /// Scope subsequent samples and controls to the supplied daemon generation.
    pub fn rebind(&mut self, generation: u64) {
        if self.state.binding.generation != generation {
            self.state.binding.generation = generation;
            *self.next_sample.get_mut() = 1;
        }
    }

    pub fn binding(&self) -> &GpuBinding {
        &self.state.binding
    }

    pub fn is_online(&self) -> bool {
        self.online
    }

    fn bump_generation(&mut self, next_generation: u64) -> IsgResult<()> {
        if next_generation <= self.state.binding.generation {
            return Err(IsgError::invalid(
                "next simulated AMD generation must be strictly greater than current generation",
            ));
        }
        self.rebind(next_generation);
        Ok(())
    }

    fn apply_caps(&mut self, capabilities: AmdTuningCaps) {
        if let Ok(clamped) = clamp_tuning(&capabilities, &self.state.tuning)
            .or_else(|_| clamp_tuning(&capabilities, &default_tuning()))
        {
            self.state.tuning = clamped;
        }
        self.state.capabilities = capabilities;
    }

    pub fn inject(&mut self, fault: SimAmdFault, next_generation: u64) -> IsgResult<()> {
        match fault {
            SimAmdFault::LoseDevice => {
                self.online = false;
            }
            SimAmdFault::Reconnect | SimAmdFault::GenerationChange => {
                self.bump_generation(next_generation)?;
                self.online = true;
            }
            SimAmdFault::ReplaceDevice { uuid } => {
                validate_uuid(&uuid)?;
                self.bump_generation(next_generation)?;
                self.state.binding.uuid = Some(uuid);
                self.state.capabilities = default_capabilities();
                self.state.tuning = default_tuning();
                self.online = true;
                self.read_fault = None;
                self.write_fault = None;
                self.temperature_c = DEFAULT_TEMPERATURE_C;
                self.stale_metrics.clear();
            }
            SimAmdFault::AmdTuningFault { read, write } => {
                if let Some(kind) = read {
                    validate_tuning_fault(kind)?;
                }
                if let Some(kind) = write {
                    validate_tuning_fault(kind)?;
                }
                self.read_fault = read;
                self.write_fault = write;
            }
            SimAmdFault::AmdTuningCaps { capabilities } => {
                self.apply_caps(capabilities);
            }
            SimAmdFault::Temperature { c } => {
                if !(-100..=250).contains(&c) {
                    return Err(IsgError::invalid("invalid synthetic temperature"));
                }
                self.temperature_c = f64::from(c);
            }
            SimAmdFault::Stale { metric } => match metric.as_str() {
                "gpu_temperature" | "temperature" => {
                    self.stale_metrics.insert("gpu_temperature".into());
                }
                "gpu_utilization" => {
                    self.stale_metrics.insert("gpu_utilization".into());
                }
                "all" => {
                    self.stale_metrics.insert("gpu_temperature".into());
                    self.stale_metrics.insert("gpu_utilization".into());
                }
                _ => {
                    return Err(IsgError::invalid(format!(
                        "unknown simulated AMD metric: {metric}"
                    )));
                }
            },
            SimAmdFault::ClearFaults => {
                self.read_fault = None;
                self.write_fault = None;
                self.stale_metrics.clear();
                self.temperature_c = DEFAULT_TEMPERATURE_C;
                self.apply_caps(default_capabilities());
            }
            SimAmdFault::Scenario(scenario) => {
                self.apply_scenario(scenario, next_generation)?;
            }
        }
        Ok(())
    }

    pub fn apply_scenario(
        &mut self,
        scenario: AmdSimScenario,
        next_generation: u64,
    ) -> IsgResult<()> {
        match scenario {
            AmdSimScenario::OverdriveClamp => {
                self.read_fault = None;
                self.write_fault = None;
                let caps = overdrive_clamp_capabilities();
                let snapped = clamp_tuning(&caps, &self.state.tuning)
                    .or_else(|_| clamp_tuning(&caps, &default_tuning()))?;
                self.state.capabilities = caps;
                self.state.tuning = snapped;
            }
            AmdSimScenario::ReadUnsupported => {
                self.read_fault = Some(ErrorKind::Unsupported);
                self.write_fault = None;
            }
            AmdSimScenario::WriteUnsupported => {
                self.read_fault = None;
                self.write_fault = Some(ErrorKind::Unsupported);
            }
            AmdSimScenario::DeviceLoss => {
                self.online = false;
            }
            AmdSimScenario::GenerationChange => {
                self.bump_generation(next_generation)?;
                self.online = true;
            }
            AmdSimScenario::Reset => {
                if !self.online {
                    self.bump_generation(next_generation)?;
                }
                self.online = true;
                self.state.binding.uuid = Some(DEFAULT_UUID.into());
                self.state.capabilities = default_capabilities();
                self.state.tuning = default_tuning();
                self.read_fault = None;
                self.write_fault = None;
                self.temperature_c = DEFAULT_TEMPERATURE_C;
                self.stale_metrics.clear();
            }
        }
        Ok(())
    }

    pub fn observe(&self, bus_epoch: u64, now_ns: u64) -> GpuObservation {
        let sequence = self.next_sample.fetch_add(1, Ordering::Relaxed);
        let binding = self.binding();
        let provider_epoch = binding.generation.to_string();
        let mut readings = Vec::new();
        let mut add =
            |channel: &str, metric: &str, unit: &str, result: Result<f64, SampleStatus>| {
                readings.push(Reading {
                    key: StreamKey {
                        provider: PROVIDER.into(),
                        device_id: binding.bdf.to_string(),
                        channel_id: channel.into(),
                        metric: metric.into(),
                        unit: unit.into(),
                    },
                    bus_epoch,
                    provider_epoch: provider_epoch.clone(),
                    sample_seq: result.is_ok().then_some(sequence),
                    value: result.ok(),
                    collected_at_mono_ns: result.is_ok().then_some(now_ns),
                    time_basis: TimeBasis::DirectRead,
                    status: result.err().unwrap_or(SampleStatus::Ok),
                    ttl_ns: TTL_NS,
                });
            };

        let util = if self.stale_metrics.contains("gpu_utilization") {
            Err(SampleStatus::Timeout)
        } else {
            Ok(0.0)
        };
        let temp = if self.stale_metrics.contains("gpu_temperature") {
            Err(SampleStatus::Timeout)
        } else {
            Ok(self.temperature_c)
        };
        add("idle", "gpu_utilization", "%", util);
        add("edge", "gpu_temperature", "C", temp);
        add(
            "clock_sensor",
            "graphics_clock",
            "MHz",
            Err(SampleStatus::Unsupported),
        );
        add(
            "tachometer",
            "fan_speed",
            "RPM",
            Err(SampleStatus::Unsupported),
        );

        let tuning_status = self.read_fault.map(fault_sample_status);
        let tuning_val = |value: f64| match tuning_status {
            Some(status) => Err(status),
            None => Ok(value),
        };
        let tuning = &self.state.tuning;
        for (metric, unit, value) in [
            (
                "configured_core_min_clock",
                "MHz",
                f64::from(tuning.core_min_mhz),
            ),
            (
                "configured_core_max_clock",
                "MHz",
                f64::from(tuning.core_max_mhz),
            ),
            (
                "configured_voltage_offset",
                "mV",
                f64::from(tuning.voltage_offset_mv),
            ),
        ] {
            add("tuning", metric, unit, tuning_val(value));
        }
        for (index, anchor) in tuning.fan_curve.iter().enumerate() {
            let channel = format!("fan_curve/{index}");
            add(
                &channel,
                "configured_fan_temperature",
                "C",
                tuning_val(f64::from(anchor.temperature_c)),
            );
            add(
                &channel,
                "configured_fan_duty",
                "%",
                tuning_val(f64::from(anchor.duty_percent)),
            );
        }
        GpuObservation {
            binding: binding.clone(),
            provider: PROVIDER.into(),
            readings,
        }
    }

    fn check_online(&self) -> IsgResult<()> {
        if !self.online {
            return Err(IsgError::new(
                ErrorKind::DeviceLost,
                "simulated AMD GPU is offline",
            ));
        }
        Ok(())
    }

    fn check_binding(&self, requested: &GpuBinding) -> IsgResult<()> {
        if requested != self.binding() {
            return Err(IsgError::new(
                ErrorKind::Stale,
                "simulated AMD GPU binding changed",
            ));
        }
        Ok(())
    }

    fn readback(&self) -> IsgResult<AmdTuningState> {
        validate_tuning(&self.state.capabilities, &self.state.tuning)?;
        Ok(self.state.clone())
    }

    pub fn read(&self, req: &AmdTuningRead) -> IsgResult<AmdTuningState> {
        req.validate()?;
        self.check_online()?;
        self.check_binding(&req.binding)?;
        if let Some(kind) = self.read_fault {
            return Err(IsgError::new(
                kind,
                "injected simulated AMD tuning read fault",
            ));
        }
        self.readback()
    }

    pub fn write(&mut self, req: &AmdTuningWrite) -> IsgResult<AmdTuningState> {
        req.validate()?;
        self.check_online()?;
        self.check_binding(&req.binding)?;
        if let Some(kind) = self.write_fault {
            return Err(IsgError::new(
                kind,
                "injected simulated AMD tuning write fault",
            ));
        }
        let candidate = if req.clamp {
            clamp_tuning(&self.state.capabilities, &req.tuning)?
        } else {
            validate_tuning(&self.state.capabilities, &req.tuning)?;
            req.tuning.clone()
        };
        self.state.tuning = candidate;
        self.readback()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn request(device: &SimAmd) -> AmdTuningRead {
        AmdTuningRead {
            binding: device.binding().clone(),
            require_sim: true,
        }
    }

    fn sample<'a>(obs: &'a GpuObservation, channel: &str, metric: &str) -> &'a Reading {
        obs.readings
            .iter()
            .find(|r| r.key.channel_id == channel && r.key.metric == metric)
            .unwrap()
    }

    #[test]
    fn checked_write_is_atomic_and_readback_preserves_all_anchors() {
        let mut device = SimAmd::new(9);
        let read = request(&device);
        let initial = device.read(&read).unwrap();
        let mut write = AmdTuningWrite {
            binding: read.binding.clone(),
            require_sim: false,
            clamp: false,
            tuning: initial.tuning.clone(),
        };
        write.tuning.core_min_mhz = 800;
        write.tuning.core_max_mhz = 2600;
        write.tuning.voltage_offset_mv = -35;
        write.tuning.fan_curve[4].temperature_c = 101;
        assert_eq!(device.write(&write).unwrap_err().kind, ErrorKind::Invalid);
        assert_eq!(device.read(&read).unwrap(), initial);

        write.tuning.fan_curve[4] = AmdFanAnchor {
            temperature_c: 90,
            duty_percent: 91,
        };
        let applied = device.write(&write).unwrap();
        assert!(applied.simulated);
        assert_eq!(applied.tuning, write.tuning);
        assert_eq!(applied, device.read(&read).unwrap());
        let obs = device.observe(3, 17);
        obs.validate().unwrap();
        for (metric, value) in [
            ("configured_core_min_clock", 800.0),
            ("configured_core_max_clock", 2600.0),
            ("configured_voltage_offset", -35.0),
        ] {
            assert_eq!(sample(&obs, "tuning", metric).value, Some(value));
        }
        for (index, anchor) in write.tuning.fan_curve.iter().enumerate() {
            let channel = format!("fan_curve/{index}");
            assert_eq!(
                sample(&obs, &channel, "configured_fan_temperature").value,
                Some(f64::from(anchor.temperature_c))
            );
            assert_eq!(
                sample(&obs, &channel, "configured_fan_duty").value,
                Some(f64::from(anchor.duty_percent))
            );
        }
    }

    #[test]
    fn idle_zero_and_unsupported_sensors_have_distinct_provenance() {
        let device = SimAmd::new(4);
        let first = device.observe(7, 11);
        first.validate().unwrap();
        assert_eq!(first.binding.bdf.as_str(), "0000:7e:00.0");
        assert_eq!(first.provider, "sim-amdgpu");
        let idle = sample(&first, "idle", "gpu_utilization");
        assert_eq!(
            (idle.status, idle.value, idle.collected_at_mono_ns),
            (SampleStatus::Ok, Some(0.0), Some(11))
        );
        let clock = sample(&first, "clock_sensor", "graphics_clock");
        assert_eq!(
            (
                clock.status,
                clock.value,
                clock.collected_at_mono_ns,
                clock.sample_seq
            ),
            (SampleStatus::Unsupported, None, None, None)
        );
        assert!(first.readings.iter().all(|r| r.bus_epoch == 7
            && r.provider_epoch == "4"
            && r.key.provider == first.provider));
        let second = device.observe(7, 11);
        assert!(sample(&second, "idle", "gpu_utilization").sample_seq > idle.sample_seq);
    }

    #[test]
    fn exact_binding_and_rebind_preserve_tuning_and_reject_stale_controls() {
        let mut device = SimAmd::new(21);
        let old = request(&device);
        let mut write = AmdTuningWrite {
            binding: old.binding.clone(),
            require_sim: true,
            clamp: false,
            tuning: device.read(&old).unwrap().tuning,
        };
        write.tuning.voltage_offset_mv = -40;
        let applied = device.write(&write).unwrap();
        for altered in [
            GpuBinding {
                uuid: None,
                ..old.binding.clone()
            },
            GpuBinding {
                bdf: "0000:7d:00.0".parse().unwrap(),
                ..old.binding.clone()
            },
        ] {
            assert_eq!(
                device
                    .read(&AmdTuningRead {
                        binding: altered.clone(),
                        require_sim: true
                    })
                    .unwrap_err()
                    .kind,
                ErrorKind::Stale
            );
            assert_eq!(
                device
                    .write(&AmdTuningWrite {
                        binding: altered,
                        ..write.clone()
                    })
                    .unwrap_err()
                    .kind,
                ErrorKind::Stale
            );
        }
        device.rebind(22);
        assert_eq!(device.read(&old).unwrap_err().kind, ErrorKind::Stale);
        assert_eq!(device.write(&write).unwrap_err().kind, ErrorKind::Stale);
        let current = device.read(&request(&device)).unwrap();
        assert_eq!(current.binding.generation, 22);
        assert_eq!(current.tuning, applied.tuning);
        assert_eq!(current.capabilities, applied.capabilities);
        let obs = device.observe(2, 10);
        assert_eq!(obs.binding, current.binding);
        assert!(obs.readings.iter().all(|r| r.provider_epoch == "22"));
    }
}
