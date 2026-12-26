use super::{boottime_ns, fan_mode, fan_target};
use crate::abi::{bad, Api, Device};
use isg_protocol::*;
use std::collections::BTreeMap;
use std::time::{SystemTime, UNIX_EPOCH};

const SAMPLE_TTL_NS: u64 = 200_000_000;
#[derive(Default)]
pub(super) struct SampleClock {
    streams: BTreeMap<StreamKey, Stamp>,
    errors: BTreeMap<StreamKey, (u64, String)>,
}
struct Stamp {
    generation: u64,
    epoch: u64,
    seq: u64,
    source_us: Option<i64>,
    collected: u64,
    value: f64,
}

#[derive(Clone, Copy)]
struct FieldTime {
    sample_us: i64,
    wall_us: Option<u64>,
    boot_ns: Option<u64>,
}
impl FieldTime {
    fn collected(self) -> Option<u64> {
        let age_us = self
            .wall_us?
            .checked_sub(u64::try_from(self.sample_us).ok()?)?;
        self.boot_ns?.checked_sub(age_us.checked_mul(1000)?)
    }
}

struct Batch<'a> {
    clocks: &'a mut SampleClock,
    id: &'a DeviceIdentity,
    epoch: u64,
    samples: Vec<Reading>,
    lost: Option<IsgError>,
}
fn clock_error(e: &IsgError) -> SampleStatus {
    match e.kind {
        ErrorKind::Timeout => SampleStatus::Timeout,
        ErrorKind::Permission => SampleStatus::PermissionDenied,
        ErrorKind::Unsupported => SampleStatus::Unsupported,
        _ => SampleStatus::Unavailable,
    }
}
impl Batch<'_> {
    fn emit(
        &mut self,
        channel: &str,
        metric: &str,
        unit: &str,
        result: IsgResult<f64>,
        source: Option<FieldTime>,
    ) {
        let key = StreamKey {
            provider: "nvml".into(),
            device_id: self.id.uuid.clone(),
            channel_id: channel.into(),
            metric: metric.into(),
            unit: unit.into(),
        };
        let mut r = Reading {
            key: key.clone(),
            bus_epoch: self.epoch,
            provider_epoch: self.id.generation.to_string(),
            sample_seq: None,
            value: None,
            collected_at_mono_ns: None,
            time_basis: if source.is_some() {
                TimeBasis::SourceSample
            } else {
                TimeBasis::DirectRead
            },
            status: SampleStatus::Ok,
            ttl_ns: SAMPLE_TTL_NS,
        };
        match result {
            Err(e) => {
                if e.kind == ErrorKind::DeviceLost && self.lost.is_none() {
                    self.lost = Some(e.clone());
                }
                r.status = clock_error(&e);
                self.clocks
                    .errors
                    .insert(key, (self.id.generation, e.to_string()));
            }
            Ok(v) => {
                self.clocks.errors.remove(&key);
                let stream = self.clocks.streams.entry(key).or_insert(Stamp {
                    generation: self.id.generation,
                    epoch: self.epoch,
                    seq: 0,
                    source_us: None,
                    collected: 0,
                    value: 0.0,
                });
                if stream.generation != self.id.generation || stream.epoch != self.epoch {
                    *stream = Stamp {
                        generation: self.id.generation,
                        epoch: self.epoch,
                        seq: 0,
                        source_us: None,
                        collected: 0,
                        value: 0.0,
                    };
                }
                let collected = match source {
                    Some(t)
                        if t.sample_us <= 0
                            || stream.source_us.is_some_and(|old| t.sample_us < old) =>
                    {
                        None
                    }
                    Some(t) if stream.source_us == Some(t.sample_us) => Some(stream.collected),
                    Some(t) => t.collected(),
                    None => boottime_ns().ok(),
                };
                if let Some(at) = collected {
                    let source_us = source.map(|t| t.sample_us);
                    if stream.seq == 0 || source_us.is_none() || stream.source_us != source_us {
                        stream.seq = stream.seq.saturating_add(1);
                        stream.collected = at;
                        stream.source_us = source_us;
                        stream.value = v;
                    }
                    r.sample_seq = Some(stream.seq);
                    r.value = Some(stream.value);
                    r.collected_at_mono_ns = Some(stream.collected);
                } else {
                    r.time_basis = TimeBasis::Unknown;
                    r.status = SampleStatus::UnknownTime;
                }
            }
        }
        self.samples.push(r);
    }
    fn direct(&mut self, channel: &str, metric: &str, unit: &str, result: IsgResult<f64>) {
        self.emit(channel, metric, unit, result, None);
    }
    fn clock_reasons(&mut self, api: &Api, d: Device, reasons: IsgResult<u64>) {
        let supported_reason = if api.has("nvmlDeviceGetSupportedClocksEventReasons") {
            "nvmlDeviceGetSupportedClocksEventReasons"
        } else {
            "nvmlDeviceGetSupportedClocksThrottleReasons"
        };
        let supported = api.wide(d, supported_reason);
        for (metric, mask) in [
            ("clock_reason_gpu_idle", 0x01),
            ("clock_reason_applications_clocks_setting", 0x02),
            ("clock_reason_software_power_cap", 0x04),
            ("clock_reason_hardware_slowdown", 0x08),
            ("clock_reason_sync_boost", 0x10),
            ("clock_reason_software_thermal_slowdown", 0x20),
            ("clock_reason_hardware_thermal_slowdown", 0x40),
            ("clock_reason_hardware_power_brake", 0x80),
            ("clock_reason_display_clock_setting", 0x100),
        ] {
            self.direct(
                "gpu",
                metric,
                "bool",
                supported.clone().and_then(|mask_available| {
                    if mask_available & mask == 0 {
                        return Err(IsgError::unsupported("clock event reason unavailable"));
                    }
                    reasons.clone().map(|flags| f64::from(flags & mask != 0))
                }),
            );
        }
    }

    fn ecc(&mut self, api: &Api, d: Device) {
        let mode = api.pair(d, "nvmlDeviceGetEccMode");
        for (metric, current) in [("enabled_current", true), ("enabled_pending", false)] {
            self.direct(
                "ecc",
                metric,
                "bool",
                mode.clone()
                    .and_then(|(a, next)| match if current { a } else { next } {
                        0 => Ok(0.0),
                        1 => Ok(1.0),
                        _ => Err(bad("unknown ECC enable state")),
                    }),
            );
        }
        for (metric, kind, lifetime) in [
            ("corrected_volatile", 0, 0),
            ("uncorrected_volatile", 1, 0),
            ("corrected_aggregate", 0, 1),
            ("uncorrected_aggregate", 1, 1),
        ] {
            self.direct(
                "ecc",
                metric,
                "count",
                api.total_ecc_errors(d, kind, lifetime),
            );
        }
    }

    fn extended_thresholds(&mut self, api: &Api, d: Device) {
        for (metric, threshold) in [
            ("memory_max_temperature_threshold", 2),
            ("gpu_max_temperature_threshold", 3),
            ("acoustic_min_temperature_threshold", 4),
            ("acoustic_current_temperature_threshold", 5),
            ("acoustic_max_temperature_threshold", 6),
        ] {
            self.direct(
                "gpu",
                metric,
                "C",
                api.indexed(d, "nvmlDeviceGetTemperatureThreshold", threshold)
                    .map(f64::from),
            );
        }
    }

    fn extended_power(&mut self, api: &Api, d: Device) {
        let bounds = api
            .pair(d, "nvmlDeviceGetPowerManagementLimitConstraints")
            .and_then(|(min, max)| {
                if min <= max {
                    Ok((min, max))
                } else {
                    Err(bad("invalid NVML power limit constraints"))
                }
            });
        self.direct(
            "gpu",
            "power_limit_min",
            "mW",
            bounds.clone().map(|(min, _)| f64::from(min)),
        );
        self.direct(
            "gpu",
            "power_limit_max",
            "mW",
            bounds.map(|(_, max)| f64::from(max)),
        );
        self.direct(
            "gpu",
            "power_limit_default",
            "mW",
            api.scalar(d, "nvmlDeviceGetPowerManagementDefaultLimit")
                .map(f64::from),
        );
        self.direct(
            "gpu",
            "total_energy_consumption",
            "mJ",
            api.total_energy_mj(d),
        );
    }

    fn extended_clocks(&mut self, api: &Api, d: Device) {
        for (channel, domain) in [("sm", 1), ("video", 3)] {
            self.direct(
                channel,
                "clock",
                "MHz",
                api.indexed(d, "nvmlDeviceGetClockInfo", domain)
                    .map(f64::from),
            );
        }
        for (channel, domain) in [("graphics", 0), ("sm", 1), ("memory", 2)] {
            self.direct(
                channel,
                "max_clock",
                "MHz",
                api.indexed(d, "nvmlDeviceGetMaxClockInfo", domain)
                    .map(f64::from),
            );
        }
    }

    fn bar1_memory(&mut self, api: &Api, d: Device) {
        let bar1 = api.bar1_memory(d);
        self.direct(
            "memory",
            "bar1_total",
            "bytes",
            bar1.clone().map(|v| v.total as f64),
        );
        self.direct(
            "memory",
            "bar1_used",
            "bytes",
            bar1.clone().map(|v| v.used as f64),
        );
        self.direct("memory", "bar1_free", "bytes", bar1.map(|v| v.free as f64));
    }

    fn pcie_link(&mut self, api: &Api, d: Device) {
        for (metric, unit, symbol) in [
            (
                "current_link_generation",
                "gen",
                "nvmlDeviceGetCurrPcieLinkGeneration",
            ),
            (
                "max_link_generation",
                "gen",
                "nvmlDeviceGetMaxPcieLinkGeneration",
            ),
            (
                "current_link_width",
                "lanes",
                "nvmlDeviceGetCurrPcieLinkWidth",
            ),
            ("max_link_width", "lanes", "nvmlDeviceGetMaxPcieLinkWidth"),
            ("replay_counter", "count", "nvmlDeviceGetPcieReplayCounter"),
        ] {
            self.direct("pcie", metric, unit, api.scalar(d, symbol).map(f64::from));
        }
    }
}
fn percentage(v: u32) -> IsgResult<f64> {
    if v <= 100 {
        Ok(f64::from(v))
    } else {
        Err(bad("invalid utilization percentage"))
    }
}
impl SampleClock {
    pub(super) fn diagnostics(&self, caps: &mut DeviceCaps) {
        for (key, (epoch, message)) in &self.errors {
            if *epoch == caps.identity.generation && key.device_id == caps.identity.uuid {
                caps.capabilities.insert(
                    format!("reading.{}.{}", key.channel_id, key.metric),
                    message.clone(),
                );
            }
        }
    }
    pub(super) fn collect(
        &mut self,
        api: &Api,
        d: Device,
        caps: &DeviceCaps,
        epoch: u64,
        xid: Option<IsgResult<u32>>,
        extended: bool,
    ) -> (Vec<Reading>, Option<IsgError>) {
        let mut b = Batch {
            clocks: self,
            id: &caps.identity,
            epoch,
            samples: vec![],
            lost: None,
        };
        if let Some(event) = xid {
            // The NVML event ABI has no acquisition timestamp. This is the dequeue time.
            b.direct("gpu", "xid", "code", event.map(f64::from));
        }
        b.direct(
            "gpu",
            "gpu_temperature",
            "C",
            api.temperature(d).map(f64::from),
        );
        // Preserve the published stream name. A second numeric sensor index
        // alone does not establish its physical location or temperature meaning.
        b.direct(
            "gpu",
            "gpu_max_temperature",
            "C",
            Err(IsgError::new(
                ErrorKind::Unavailable,
                "no verified maximum-die temperature source",
            )),
        );
        for (metric, threshold) in [("shutdown_temperature", 0), ("slowdown_temperature", 1)] {
            b.direct(
                "gpu",
                metric,
                "C",
                api.indexed(d, "nvmlDeviceGetTemperatureThreshold", threshold)
                    .map(f64::from),
            );
        }
        if extended {
            b.extended_thresholds(api, d);
        }
        let reason = if api.has("nvmlDeviceGetCurrentClocksEventReasons") {
            "nvmlDeviceGetCurrentClocksEventReasons"
        } else {
            "nvmlDeviceGetCurrentClocksThrottleReasons"
        };
        let reasons = api.wide(d, reason);
        b.direct(
            "gpu",
            "thermal_limit_active",
            "bool",
            reasons.clone().map(|flags| f64::from(flags & 0x60 != 0)),
        );
        if extended {
            b.clock_reasons(api, d, reasons);
            b.ecc(api, d);
        }
        for (metric, name) in [
            ("power_limit", "nvmlDeviceGetPowerManagementLimit"),
            ("enforced_power_limit", "nvmlDeviceGetEnforcedPowerLimit"),
            ("power_usage", "nvmlDeviceGetPowerUsage"),
        ] {
            b.direct("gpu", metric, "mW", api.scalar(d, name).map(f64::from));
        }
        if extended {
            b.extended_power(api, d);
        }
        b.direct(
            "gpu",
            "pstate",
            "index",
            api.scalar(d, "nvmlDeviceGetPerformanceState")
                .and_then(|v| {
                    if v < 16 {
                        Ok(f64::from(v))
                    } else {
                        Err(bad("P-state unknown"))
                    }
                }),
        );
        for (channel, domain) in [("graphics", 0), ("memory", 2)] {
            b.direct(
                channel,
                "clock",
                "MHz",
                api.indexed(d, "nvmlDeviceGetClockInfo", domain)
                    .map(f64::from),
            );
        }
        if extended {
            b.extended_clocks(api, d);
        }
        let mem = api.memory(d);
        b.direct("memory", "total", "bytes", mem.clone().map(|v| v.0 as f64));
        b.direct("memory", "used", "bytes", mem.clone().map(|v| v.1 as f64));
        b.direct(
            "memory",
            "reserved",
            "bytes",
            mem.and_then(|v| {
                v.2.map(|v| v as f64)
                    .ok_or_else(|| IsgError::unsupported("reserved memory requires NVML memory v2"))
            }),
        );
        if extended {
            b.bar1_memory(api, d);
        }
        let util = api.utilization(d);
        b.direct(
            "gpu",
            "utilization",
            "%",
            util.clone().and_then(|v| percentage(v.0)),
        );
        b.direct(
            "memory",
            "utilization",
            "%",
            util.and_then(|v| percentage(v.1)),
        );
        for (channel, symbol) in [
            ("encoder", "nvmlDeviceGetEncoderUtilization"),
            ("decoder", "nvmlDeviceGetDecoderUtilization"),
        ] {
            let reading = api.pair(d, symbol);
            b.direct(
                channel,
                "utilization",
                "%",
                reading.clone().and_then(|p| percentage(p.0)),
            );
            b.direct(
                channel,
                "sampling_period",
                "us",
                reading.map(|p| f64::from(p.1)),
            );
        }
        for (metric, counter) in [("transmit", 0), ("receive", 1)] {
            b.direct(
                "pcie",
                metric,
                "KB/s",
                api.indexed(d, "nvmlDeviceGetPcieThroughput", counter)
                    .map(f64::from),
            );
        }
        if extended {
            b.pcie_link(api, d);
        }
        for f in &caps.fans {
            let c = format!("fan{}", f.index);
            b.direct(
                &c,
                "manual",
                "bool",
                fan_mode(api, d, f.index).map(f64::from),
            );
            b.direct(
                &c,
                "target",
                "%",
                fan_target(api, d, f.index).map(f64::from),
            );
            b.direct(
                &c,
                "driver_speed",
                "%",
                api.indexed(d, "nvmlDeviceGetFanSpeed_v2", f.index)
                    .map(f64::from),
            );
            b.direct(
                &c,
                "expected_rpm",
                "RPM",
                api.fan_rpm(d, f.index).map(f64::from),
            );
        }
        let fields = [
            (82, "memory", "memory_temperature", "C"),
            (185, "gpu", "power_average_1s", "mW"),
            (186, "gpu", "power_instant", "mW"),
        ];
        let values = api.fields(d, &fields.map(|s| s.0));
        // A scheduling delay between these clock reads conservatively increases sample age.
        // Correlating here also avoids charging an earlier, slow query to these fields.
        let boot_ns = boottime_ns().ok();
        let wall_us = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .ok()
            .and_then(|t| u64::try_from(t.as_micros()).ok());
        for (i, (id, channel, metric, unit)) in fields.iter().enumerate() {
            let field = values.as_ref().map_err(Clone::clone).map(|v| &v[i]);
            let ts = field.as_ref().map_or(0, |v| v.timestamp_us);
            b.emit(
                channel,
                metric,
                unit,
                field.and_then(|f| f.value(*id)),
                Some(FieldTime {
                    sample_us: ts,
                    wall_us,
                    boot_ns,
                }),
            );
        }
        (b.samples, b.lost)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn field_time_rejects_nonpositive_future_and_preboot_timestamps() {
        let valid = FieldTime {
            sample_us: 1_000_000,
            wall_us: Some(1_020_000),
            boot_ns: Some(50_000_000),
        };
        assert_eq!(valid.collected(), Some(30_000_000));

        let future = FieldTime {
            sample_us: 1_020_001,
            wall_us: Some(1_020_000),
            boot_ns: Some(50_000_000),
        };
        assert_eq!(future.collected(), None);

        let negative = FieldTime {
            sample_us: -1,
            wall_us: Some(1_020_000),
            boot_ns: Some(50_000_000),
        };
        assert_eq!(negative.collected(), None);

        let before_boot = FieldTime {
            sample_us: 1_000,
            wall_us: Some(1_020_000),
            boot_ns: Some(50_000_000),
        };
        assert_eq!(before_boot.collected(), None);

        let missing_clocks = FieldTime {
            sample_us: 1_000_000,
            wall_us: None,
            boot_ns: Some(50_000_000),
        };
        assert_eq!(missing_clocks.collected(), None);
    }

    #[test]
    fn batch_emit_handles_field_time_regressions_and_dedup() {
        let mut clock = SampleClock::default();
        let id = DeviceIdentity {
            bdf: "0000:21:00.0".parse().unwrap(),
            uuid: "GPU-sensor-time-test".into(),
            name: "Synthetic GPU".into(),
            generation: 1,
        };
        let mut batch = Batch {
            clocks: &mut clock,
            id: &id,
            epoch: 3,
            samples: Vec::new(),
            lost: None,
        };
        let base = FieldTime {
            sample_us: 1_000_000,
            wall_us: Some(1_020_000),
            boot_ns: Some(50_000_000),
        };
        batch.emit("gpu", "power_instant", "mW", Ok(120_000.0), Some(base));
        // Equal timestamp reuses the previous reading and sequence.
        batch.emit("gpu", "power_instant", "mW", Ok(999_000.0), Some(base));
        // Zero, negative, backwards, and future timestamps report UnknownTime.
        for bad_us in [0, -50, 999_999, 1_050_000] {
            batch.emit(
                "gpu",
                "power_instant",
                "mW",
                Ok(130_000.0),
                Some(FieldTime {
                    sample_us: bad_us,
                    ..base
                }),
            );
        }
        // Strictly advancing timestamp bumps sequence and updates value.
        batch.emit(
            "gpu",
            "power_instant",
            "mW",
            Ok(140_000.0),
            Some(FieldTime {
                sample_us: 1_010_000,
                ..base
            }),
        );

        assert_eq!(batch.samples[0].status, SampleStatus::Ok);
        assert_eq!(batch.samples[0].sample_seq, Some(1));
        assert_eq!(batch.samples[0].value, Some(120_000.0));
        assert_eq!(batch.samples[1].sample_seq, Some(1));
        assert_eq!(batch.samples[1].value, Some(120_000.0));
        for row in &batch.samples[2..6] {
            assert_eq!(row.status, SampleStatus::UnknownTime);
            assert_eq!(row.time_basis, TimeBasis::Unknown);
            assert_eq!(row.value, None);
            assert_eq!(row.collected_at_mono_ns, None);
        }
        assert_eq!(batch.samples[6].status, SampleStatus::Ok);
        assert_eq!(batch.samples[6].sample_seq, Some(2));
        assert_eq!(batch.samples[6].value, Some(140_000.0));
        assert_eq!(batch.samples[6].collected_at_mono_ns, Some(40_000_000));
    }
}
