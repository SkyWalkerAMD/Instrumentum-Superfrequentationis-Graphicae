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
            ("clock_reason_software_power_cap", 0x04),
            ("clock_reason_hardware_slowdown", 0x08),
            ("clock_reason_software_thermal_slowdown", 0x20),
            ("clock_reason_hardware_thermal_slowdown", 0x40),
            ("clock_reason_hardware_power_brake", 0x80),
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
