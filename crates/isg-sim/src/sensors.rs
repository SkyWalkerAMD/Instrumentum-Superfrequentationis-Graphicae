use crate::device::Gpu;
use isg_protocol::*;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

pub const TTL: u64 = 200_000_000;
pub const PSU_ID: &str = "SIM-PSU-A";

#[derive(Clone, PartialEq, Serialize, Deserialize)]
pub struct Source {
    pub channel: String,
    pub metric: String,
    pub unit: String,
    pub symbol: String,
    pub raw: Option<f64>,
    #[serde(default)]
    pub scripted: bool,
    pub seq: Option<u64>,
    pub at: Option<u64>,
    pub status: SampleStatus,
    pub value: Option<f64>,
}
impl Source {
    fn new(channel: &str, metric: &str, unit: &str, symbol: &str, value: Option<f64>) -> Self {
        Self {
            channel: channel.into(),
            metric: metric.into(),
            unit: unit.into(),
            symbol: symbol.into(),
            raw: value,
            scripted: false,
            seq: None,
            at: None,
            status: SampleStatus::Pending,
            value: None,
        }
    }
    pub fn capture(&mut self, value: Option<f64>, at: u64) {
        self.raw = value;
        if value.is_none() {
            self.status = SampleStatus::Unavailable;
            return;
        }
        if self.at.is_some_and(|old| old > at) {
            return;
        }
        self.seq = Some(self.seq.unwrap_or(0).saturating_add(1));
        self.at = Some(at);
        self.value = value;
        self.status = SampleStatus::Ok;
    }
    fn first_read(&mut self, now: u64) {
        if !self.scripted && self.status == SampleStatus::Pending && self.raw.is_some() {
            self.capture(self.raw, now)
        }
    }
    fn reading(
        &self,
        provider: &str,
        device: &str,
        epoch: u64,
        bus_epoch: u64,
        supported: bool,
    ) -> Reading {
        Reading {
            key: StreamKey {
                provider: provider.into(),
                device_id: device.into(),
                channel_id: self.channel.clone(),
                metric: self.metric.clone(),
                unit: self.unit.clone(),
            },
            bus_epoch,
            provider_epoch: format!("{device}/{epoch}"),
            sample_seq: if supported { self.seq } else { None },
            value: if supported { self.value } else { None },
            collected_at_mono_ns: if supported { self.at } else { None },
            time_basis: TimeBasis::SourceSample,
            status: if supported {
                self.status
            } else {
                SampleStatus::Unsupported
            },
            ttl_ns: TTL,
        }
    }
    fn reset(&mut self) {
        self.seq = None;
        self.at = None;
        self.value = None;
        self.status = SampleStatus::Pending;
    }
    pub fn matches(&self, key: &str) -> bool {
        self.metric == key || format!("{}.{}", self.channel, self.metric) == key
    }
    pub fn stale(&self, now: u64) -> bool {
        self.status != SampleStatus::Ok
            || self
                .at
                .is_none_or(|at| at > now || now.saturating_sub(at) >= TTL)
    }
}

pub fn gpu_sources(d: &Gpu) -> Vec<Source> {
    let b = d.b();
    let mut v = vec![];
    let mut push =
        |c: &str, m: &str, u: &str, s: &str, x: f64| v.push(Source::new(c, m, u, s, Some(x)));
    push(
        "gpu",
        "gpu_temperature",
        "C",
        "nvmlDeviceGetTemperature",
        if b { 48.0 } else { 45.0 },
    );
    push("gpu", "voltage", "mV", "", 750.0);
    if !b {
        push(
            "memory",
            "memory_temperature",
            "C",
            "nvmlDeviceGetFieldValues",
            54.0,
        )
    }
    push(
        "gpu",
        "slowdown_temperature",
        "C",
        "nvmlDeviceGetTemperatureThreshold",
        95.0,
    );
    push(
        "gpu",
        "shutdown_temperature",
        "C",
        "nvmlDeviceGetTemperatureThreshold",
        105.0,
    );
    push(
        "gpu",
        "thermal_limit_active",
        "bool",
        "nvmlDeviceGetFieldValues",
        0.0,
    );
    push(
        "gpu",
        "power_limit",
        "mW",
        "nvmlDeviceGetPowerManagementLimit",
        f64::from(d.power_mw()),
    );
    push(
        "gpu",
        "enforced_power_limit",
        "mW",
        "nvmlDeviceGetEnforcedPowerLimit",
        f64::from(d.power_mw()),
    );
    push(
        "gpu",
        "power_usage",
        "mW",
        "nvmlDeviceGetPowerUsage",
        if b { 150000.0 } else { 120000.0 },
    );
    push(
        "graphics",
        "clock",
        "MHz",
        "nvmlDeviceGetClockInfo",
        if b { 1950.0 } else { 1800.0 },
    );
    push(
        "memory",
        "clock",
        "MHz",
        "nvmlDeviceGetClockInfo",
        if b { 9000.0 } else { 8000.0 },
    );
    push(
        "gpu",
        "pstate",
        "index",
        "nvmlDeviceGetPerformanceState",
        0.0,
    );
    push(
        "memory",
        "total",
        "bytes",
        "nvmlDeviceGetMemoryInfo",
        if b { 24.0 } else { 12.0 } * 1073741824.0,
    );
    push(
        "memory",
        "used",
        "bytes",
        "nvmlDeviceGetMemoryInfo",
        if b { 4.0 } else { 3.0 } * 1073741824.0,
    );
    push(
        "gpu",
        "utilization",
        "%",
        "nvmlDeviceGetUtilizationRates",
        if b { 30.0 } else { 20.0 },
    );
    push(
        "memory",
        "utilization",
        "%",
        "nvmlDeviceGetUtilizationRates",
        if b { 12.0 } else { 10.0 },
    );
    for i in 0..if b { 1 } else { 2 } {
        let c = format!("fan{i}");
        let pct = f64::from(d.fan_target(i).unwrap());
        push(&c, "target", "%", "nvmlDeviceGetTargetFanSpeed", pct);
        push(
            &c,
            "manual",
            "bool",
            "nvmlDeviceGetFanControlPolicy_v2",
            0.0,
        );
        push(
            &c,
            "expected_rpm",
            "RPM",
            "nvmlDeviceGetFanSpeedRPM",
            pct * 40.0,
        );
    }
    if b {
        let mut s = Source::new(
            "memory",
            "memory_temperature",
            "C",
            "nvmlDeviceGetFieldValues",
            None,
        );
        s.status = SampleStatus::Unsupported;
        v.push(s)
    }
    v
}
pub fn gpu_readings(
    sources: &mut [Source],
    d: &Gpu,
    names: &BTreeSet<String>,
    bus: u64,
    now: u64,
    include_pcie: bool,
) -> Vec<Reading> {
    sources
        .iter_mut()
        .filter(|s| include_pcie || s.channel != "pcie")
        .map(|s| {
            let supported = (s.symbol.is_empty() || names.contains(&s.symbol))
                && (s.metric != "expected_rpm" || d.expected_rpm);
            if supported {
                s.first_read(now)
            }
            let provider = if s.channel == "pcie" {
                "sim.pcie"
            } else if s.metric == "voltage" {
                "sim.scanner"
            } else if s.metric == "mechanical_rpm" {
                "sim.tachometer"
            } else {
                "sim.nvml"
            };
            s.reading(
                provider,
                &d.identity.uuid,
                d.identity.generation,
                bus,
                supported,
            )
        })
        .collect()
}

pub fn ensure_pcie_sources(sources: &mut Vec<Source>) {
    for metric in ["transmit", "receive"] {
        if !sources
            .iter()
            .any(|s| s.channel == "pcie" && s.metric == metric)
        {
            sources.push(Source::new("pcie", metric, "B/s", "", None));
        }
    }
}

fn voltage_input(sources: &mut Vec<Source>, initial_mv: u32) -> &mut Source {
    let index = sources
        .iter()
        .position(|s| s.metric == "voltage")
        .unwrap_or_else(|| {
            // Snapshots written before the simulated V/F model had no voltage sensor.
            sources.push(Source::new(
                "gpu",
                "voltage",
                "mV",
                "",
                Some(f64::from(initial_mv)),
            ));
            sources.len() - 1
        });
    &mut sources[index]
}

pub(crate) fn select_voltage(sources: &mut Vec<Source>, mv: u32, now: u64) {
    let source = voltage_input(sources, mv);
    if !source.scripted
        && matches!(source.status, SampleStatus::Pending | SampleStatus::Ok)
        && (source.raw != Some(f64::from(mv)) || source.at.is_none())
    {
        source.capture(Some(f64::from(mv)), now);
    }
}

pub(crate) fn scan_inputs(
    sources: &mut Vec<Source>,
    symbols: &BTreeSet<String>,
    now: u64,
    mv: u32,
) -> IsgResult<isg_scanner_engine::ScanObservation> {
    voltage_input(sources, mv);
    let mut measure = |key: &str, scale: f64| -> IsgResult<u32> {
        let source = sources
            .iter_mut()
            .find(|s| s.metric == key)
            .ok_or_else(|| IsgError::unsupported("scan sensor missing"))?;
        if !source.symbol.is_empty() && !symbols.contains(&source.symbol) {
            return Err(IsgError::unsupported(format!(
                "scan sensor {key} unavailable"
            )));
        }
        if !source.scripted
            && matches!(source.status, SampleStatus::Pending | SampleStatus::Ok)
            && source.at != Some(now)
        {
            // A direct acquisition of the virtual register. Scripted acquisitions retain
            // their supplied source timestamp, including timeouts and missing samples.
            source.capture(source.raw, now);
        }
        if source.stale(now) {
            return Err(IsgError::new(
                ErrorKind::Stale,
                format!("stale scan sensor {key}"),
            ));
        }
        let value = source
            .value
            .ok_or_else(|| IsgError::new(ErrorKind::Unavailable, "scan sensor missing value"))?
            * scale;
        if !value.is_finite() || !(0.0..=f64::from(u32::MAX)).contains(&value) {
            return Err(IsgError::new(
                ErrorKind::Readback,
                "invalid scan sensor value",
            ));
        }
        Ok(value.round() as u32)
    };
    Ok(isg_scanner_engine::ScanObservation {
        temp_mc: measure("gpu_temperature", 1000.0)?,
        power_mw: measure("power_usage", 1.0)?,
        voltage_mv: measure("voltage", 1.0)?,
    })
}

pub(crate) fn update_scan_inputs(
    sources: &mut Vec<Source>,
    now: u64,
    observed: isg_scanner_engine::ScanObservation,
    actual_mhz: i32,
    thermal: bool,
) {
    voltage_input(sources, observed.voltage_mv);
    for (key, value) in [
        ("gpu_temperature", f64::from(observed.temp_mc) / 1000.0),
        ("power_usage", f64::from(observed.power_mw)),
        ("voltage", f64::from(observed.voltage_mv)),
        ("graphics.clock", f64::from(actual_mhz)),
        ("thermal_limit_active", f64::from(u8::from(thermal))),
    ] {
        let Some(source) = sources.iter_mut().find(|s| s.matches(key)) else {
            continue;
        };
        if !source.scripted && matches!(source.status, SampleStatus::Pending | SampleStatus::Ok) {
            source.capture(Some(value), now);
        }
    }
}
pub fn capture_gpu(sources: &mut Vec<Source>, key: &str, value: f64, now: u64) -> IsgResult<()> {
    if !value.is_finite() {
        return Err(IsgError::invalid("nonfinite sample"));
    }
    if matches!(key, "pcie.transmit" | "pcie.receive") {
        ensure_pcie_sources(sources);
    }
    if let Some(s) = sources.iter_mut().find(|s| s.matches(key)) {
        if s.channel == "pcie" && value < 0.0 {
            return Err(IsgError::invalid("PCIe byte rate cannot be negative"));
        }
        s.scripted = true;
        s.capture(Some(value), now);
        return Ok(());
    }
    let (c, m, u) = if key == "xid" {
        ("gpu", "xid", "code")
    } else if let Some(c) = key.strip_suffix(".mechanical_rpm") {
        if !sources
            .iter()
            .any(|s| s.channel == c && s.metric == "target")
            || value < 0.0
        {
            return Err(IsgError::invalid("invalid tachometer channel or RPM"));
        }
        (c, "mechanical_rpm", "RPM")
    } else {
        return Err(IsgError::invalid(format!("unknown GPU stream {key}")));
    };
    let mut s = Source::new(c, m, u, "", None);
    s.scripted = true;
    s.capture(Some(value), now);
    sources.push(s);
    Ok(())
}
pub fn reset_gpu(sources: &mut Vec<Source>) {
    sources.retain(|s| s.metric != "xid");
    for s in sources {
        if s.status != SampleStatus::Unsupported {
            s.reset()
        }
    }
}
pub fn refresh_settings(
    sources: &mut Vec<Source>,
    d: &Gpu,
    field: &Field,
    now: u64,
) -> IsgResult<()> {
    match *field {
        Field::PowerLimit => {
            let limit = d.power_mw();
            capture_gpu(sources, "power_limit", f64::from(limit), now)?;
            capture_gpu(
                sources,
                "enforced_power_limit",
                f64::from(limit.min(d.external_limit_mw.unwrap_or(u32::MAX))),
                now,
            )?;
        }
        Field::Fan { index } => {
            let target = d
                .fan_target(index)
                .ok_or_else(|| IsgError::invalid("unknown fan index"))?;
            capture_gpu(
                sources,
                &format!("fan{index}.target"),
                f64::from(target),
                now,
            )?;
            let manual = matches!(
                d.stored(field)?,
                Setting::Fan {
                    percent: Some(_),
                    ..
                }
            );
            capture_gpu(
                sources,
                &format!("fan{index}.manual"),
                if manual { 1.0 } else { 0.0 },
                now,
            )?;
        }
        _ => {}
    }
    Ok(())
}
#[derive(Clone, PartialEq, Serialize, Deserialize)]
pub struct Connector {
    pub binding: Option<(PciBdf, String)>,
    #[serde(default)]
    pub scripted: bool,
    #[serde(default)]
    pub report_sequences: [u64; 2],
    #[serde(default)]
    pub last_passive_input: [Option<isg_plugin_sdk::HidRecord>; 2],
    pub streams: Vec<Source>,
}
#[derive(Clone, PartialEq, Serialize, Deserialize)]
pub struct Psu {
    pub serial: String,
    pub epoch: u64,
    pub online: bool,
    #[serde(default)]
    pub passive_at: Option<u64>,
    #[serde(default)]
    pub passive_disconnected: bool,
    pub connectors: BTreeMap<String, Connector>,
}
impl Psu {
    pub fn new(a: &Gpu) -> Self {
        let mut connectors = BTreeMap::new();
        for c in ["c0", "c1"] {
            let mut streams = Vec::new();
            for i in 0..6 {
                let ma = if c == "c1" {
                    4000
                } else if i % 2 == 0 {
                    6000
                } else {
                    6250
                };
                streams.push(Source::new(
                    &format!("{c}.pin{}", i + 1),
                    "current",
                    "A",
                    "",
                    Some(f64::from(ma) / 1000.0),
                ));
            }
            streams.push(Source::new(c, "firmware_alarm", "bool", "", Some(0.0)));
            connectors.insert(
                c.into(),
                Connector {
                    binding: (c == "c0").then(|| (a.identity.bdf.clone(), a.identity.uuid.clone())),
                    scripted: false,
                    report_sequences: [0; 2],
                    last_passive_input: [None, None],
                    streams,
                },
            );
        }
        Self {
            serial: PSU_ID.into(),
            epoch: 1,
            online: true,
            passive_at: None,
            passive_disconnected: false,
            connectors,
        }
    }
    pub fn report(&mut self, packet: &HidPacket, now: u64) -> IsgResult<()> {
        let at = packet
            .collected_at_ms
            .checked_mul(1_000_000)
            .ok_or_else(|| IsgError::invalid("HID time overflow"))?;
        self.report_at(packet, at, now)
    }
    pub(crate) fn report_at(&mut self, packet: &HidPacket, at: u64, now: u64) -> IsgResult<()> {
        let seq = packet.seq;
        let report = &packet.report;
        let serial = packet.serial.as_str();
        if packet.provider_epoch != self.epoch {
            return Err(IsgError::new(ErrorKind::Stale, "late HID provider epoch"));
        }
        let c = self
            .connectors
            .get_mut(&packet.connector)
            .ok_or_else(|| IsgError::invalid("unknown connector"))?;
        let (slot, range) = match report {
            HidReport::Currents { .. } => (0, 0..6),
            HidReport::FirmwareAlarm { .. } => (1, 6..7),
        };
        c.scripted = true;
        let streams = &mut c.streams[range];
        let failure = if !self.online || serial != self.serial || serial != PSU_ID {
            Some((
                SampleStatus::Unavailable,
                ErrorKind::Unavailable,
                "HID identity unavailable",
            ))
        } else if at > now {
            Some((
                SampleStatus::UnknownTime,
                ErrorKind::Invalid,
                "future HID report time",
            ))
        } else if matches!(report,HidReport::Currents{pins_ma} if pins_ma.len()!=6 || pins_ma.iter().flatten().any(|v|*v>30_000))
        {
            Some((
                SampleStatus::Unavailable,
                ErrorKind::Invalid,
                "incomplete or invalid six-pin HID report",
            ))
        } else {
            None
        };
        if let Some((status, kind, message)) = failure {
            for s in streams {
                s.status = status
            }
            return Err(IsgError::new(kind, message));
        }
        if seq == 0
            || seq < c.report_sequences[slot]
            || streams.iter().any(|s| s.at.is_some_and(|t| at < t))
        {
            return Err(IsgError::new(ErrorKind::Stale, "out-of-order HID report"));
        }
        if seq == c.report_sequences[slot] {
            return Ok(());
        }
        c.report_sequences[slot] = seq;
        match report {
            HidReport::Currents { pins_ma } => {
                for (s, v) in streams.iter_mut().zip(pins_ma) {
                    s.capture(v.map(|ma| f64::from(ma) / 1000.0), at)
                }
            }
            HidReport::FirmwareAlarm { active } => {
                streams[0].capture(Some(if *active { 1.0 } else { 0.0 }), at)
            }
        };
        Ok(())
    }
    pub fn reads(&mut self, d: &Gpu, bus: u64, now: u64) -> Vec<Reading> {
        let mut result = Vec::new();
        for c in self.connectors.values_mut().filter(|c| c.bound(d)) {
            for s in &mut c.streams {
                if !self.online || self.serial != PSU_ID {
                    s.status = SampleStatus::Unavailable
                } else if !c.scripted {
                    s.first_read(now)
                }
                result.push(s.reading("sim.hid-psu", PSU_ID, self.epoch, bus, true));
            }
        }
        result
    }
    pub fn frame(&mut self, d: &Gpu, connector: Option<&str>, now: u64) -> Option<PsuFrame> {
        let (key, c) = self
            .connectors
            .iter_mut()
            .find(|(k, c)| c.bound(d) && connector.is_none_or(|name| name == *k))?;
        for s in &mut c.streams {
            if !self.online || self.serial != PSU_ID {
                s.status = SampleStatus::Unavailable
            } else if !c.scripted {
                s.first_read(now)
            }
        }
        let t = c.streams[0].at;
        Some(PsuFrame {
            connector: key.clone(),
            pins_ma: std::array::from_fn(|i| {
                c.streams[i].value.map(|a| (a * 1000.0).round() as u32)
            }),
            currents_at_ns: t,
            currents_stale: c.streams[..6].iter().any(|s| s.stale(now) || s.at != t),
            firmware_alarm: c.streams[6].value.map(|v| v != 0.0),
            alarm_at_ns: c.streams[6].at,
            alarm_stale: c.streams[6].stale(now),
        })
    }
    pub fn inject(&mut self, f: &PsuFrame, now: u64) -> IsgResult<()> {
        let c = self
            .connectors
            .get_mut(&f.connector)
            .ok_or_else(|| IsgError::invalid("unknown connector"))?;
        if f.pins_ma.iter().flatten().any(|pin| *pin > 30_000)
            || [f.currents_at_ns, f.alarm_at_ns]
                .iter()
                .flatten()
                .any(|at| *at > now)
        {
            return Err(IsgError::invalid(
                "invalid HID current or future source time",
            ));
        }
        if !self.online || self.serial != PSU_ID {
            return Err(IsgError::new(ErrorKind::Unavailable, "HID disconnected"));
        }
        c.scripted = true;
        for (s, ma) in c.streams[..6].iter_mut().zip(f.pins_ma) {
            update(
                s,
                ma.map(|v| f64::from(v) / 1000.0),
                f.currents_at_ns,
                f.currents_stale,
            );
        }
        update(
            &mut c.streams[6],
            f.firmware_alarm.map(|v| if v { 1.0 } else { 0.0 }),
            f.alarm_at_ns,
            f.alarm_stale,
        );
        Ok(())
    }
    pub fn reset(&mut self) {
        self.epoch += 1;
        self.passive_at = None;
        self.passive_disconnected = false;
        for c in self.connectors.values_mut() {
            c.report_sequences = [0; 2];
            c.last_passive_input = [None, None];
            for s in &mut c.streams {
                s.reset()
            }
        }
    }
}
#[derive(Clone, Serialize, Deserialize)]
#[serde(tag = "stream", rename_all = "snake_case", deny_unknown_fields)]
pub enum HidReport {
    Currents { pins_ma: Vec<Option<u32>> },
    FirmwareAlarm { active: bool },
}
#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HidPacket {
    pub serial: String,
    pub provider_epoch: u64,
    pub connector: String,
    pub seq: u64,
    pub collected_at_ms: u64,
    pub report: HidReport,
}
fn update(s: &mut Source, v: Option<f64>, at: Option<u64>, failed: bool) {
    if failed {
        s.status = SampleStatus::Timeout;
    } else if let Some(at) = at {
        if s.at != Some(at) || s.value != v {
            s.capture(v, at)
        }
        // A repeated cached report after a failure is still stale.
    } else {
        s.status = SampleStatus::Unavailable
    }
}
impl Connector {
    fn bound(&self, d: &Gpu) -> bool {
        self.binding
            .as_ref()
            .is_some_and(|(b, id)| b == &d.identity.bdf && id == &d.identity.uuid)
    }
}
