use crate::sysfs::Dir;
use isg_protocol::{GpuBinding, Reading, SampleStatus, StreamKey, TimeBasis};
use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsStr;
use std::io;
use std::path::Path;

pub(super) const PROVIDER: &str = "amdgpu-sysfs";
const TTL_NS: u64 = 1_000_000_000;
type SampleResult<T> = Result<T, SampleStatus>;

pub(super) fn status(error: io::Error) -> SampleStatus {
    match error.kind() {
        io::ErrorKind::NotFound | io::ErrorKind::Unsupported => SampleStatus::Unsupported,
        io::ErrorKind::PermissionDenied => SampleStatus::PermissionDenied,
        io::ErrorKind::TimedOut => SampleStatus::Timeout,
        _ => SampleStatus::Unavailable,
    }
}

struct Hwmon {
    dir: Dir,
    prefix: String,
}

fn hwmon(device: &Dir, device_path: &Path) -> SampleResult<Hwmon> {
    let parent = device.child(OsStr::new("hwmon")).map_err(status)?;
    let mut result = None;
    let mut missing = SampleStatus::Unsupported;
    for entry in parent.entries().map_err(status)? {
        let name = entry.map_err(status)?.file_name();
        let Some(name) = name.to_str() else { continue };
        let Some(index) = name
            .strip_prefix("hwmon")
            .and_then(|n| n.parse::<u32>().ok())
        else {
            continue;
        };
        if name != format!("hwmon{index}") {
            continue;
        }
        let candidate = parent.child(OsStr::new(name)).and_then(|dir| {
            dir.check_hwmon_owner(device_path)?;
            Ok((dir.text("name")?, dir))
        });
        match candidate {
            Ok((driver, dir)) if driver == "amdgpu" => {
                if result.is_some() {
                    return Err(SampleStatus::Unavailable);
                }
                result = Some(Hwmon {
                    dir,
                    prefix: format!("hwmon/{name}"),
                });
            }
            Err(e) => missing = status(e),
            _ => {}
        }
    }
    result.ok_or(missing)
}

#[derive(Clone, Copy)]
enum Scale {
    MilliDegrees,
    Hertz,
    Microwatts,
    Percent,
    Pwm,
    Unsigned,
}

fn value(dir: &Dir, attr: &str, scale: Scale) -> SampleResult<f64> {
    let n = dir
        .text(attr)
        .map_err(status)?
        .parse::<i64>()
        .map_err(|_| SampleStatus::Unavailable)?;
    // Reading carries JSON numbers through f64. Refuse precision loss for byte counters.
    if n.unsigned_abs() > 1 << 53 {
        return Err(SampleStatus::Unavailable);
    }
    let divisor = match scale {
        Scale::MilliDegrees if n >= -273_150 => 1_000.0,
        Scale::Hertz | Scale::Microwatts if n >= 0 => 1_000_000.0,
        Scale::Percent if (0..=100).contains(&n) => 1.0,
        Scale::Pwm if (0..=255).contains(&n) => 1.0,
        Scale::Unsigned if n >= 0 => 1.0,
        _ => return Err(SampleStatus::Unavailable),
    };
    Ok(n as f64 / divisor)
}

fn link_speed(dir: &Dir, attr: &str) -> SampleResult<f64> {
    let text = dir.text(attr).map_err(status)?;
    let mut parts = text.split_ascii_whitespace();
    let number = parts.next().ok_or(SampleStatus::Unavailable)?;
    if parts.next() != Some("GT/s")
        || !matches!(parts.next(), None | Some("PCIe"))
        || parts.next().is_some()
    {
        return Err(SampleStatus::Unavailable);
    }
    let digits = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
    let decimal = match number.split_once('.') {
        Some((whole, fraction)) => digits(whole) && digits(fraction),
        None => digits(number),
    };
    if !decimal {
        return Err(SampleStatus::Unavailable);
    }
    number
        .parse::<f64>()
        .ok()
        .filter(|speed| speed.is_finite() && *speed > 0.0)
        .ok_or(SampleStatus::Unavailable)
}

fn link_width(dir: &Dir, attr: &str) -> SampleResult<f64> {
    let width = dir.text(attr).map_err(status)?.parse::<u8>().ok();
    match width {
        Some(lanes @ (1 | 2 | 4 | 8 | 12 | 16 | 32)) => Ok(f64::from(lanes)),
        _ => Err(SampleStatus::Unavailable),
    }
}

struct Batch<'a> {
    binding: &'a GpuBinding,
    bus_epoch: u64,
    now_ns: u64,
    sequence: u64,
    readings: Vec<Reading>,
}

impl Batch<'_> {
    fn add(&mut self, source: &str, metric: &str, unit: &str, result: SampleResult<f64>) {
        self.readings.push(Reading {
            key: StreamKey {
                provider: PROVIDER.into(),
                device_id: self.binding.bdf.to_string(),
                channel_id: source.into(),
                metric: metric.into(),
                unit: unit.into(),
            },
            bus_epoch: self.bus_epoch,
            provider_epoch: self.binding.generation.to_string(),
            sample_seq: result.is_ok().then_some(self.sequence),
            value: result.ok(),
            collected_at_mono_ns: result.is_ok().then_some(self.now_ns),
            time_basis: TimeBasis::DirectRead,
            status: result.err().unwrap_or(SampleStatus::Ok),
            ttl_ns: TTL_NS,
        });
    }

    fn temperatures(&mut self, monitor: &SampleResult<Hwmon>) {
        let labels = monitor
            .as_ref()
            .map_err(|e| *e)
            .and_then(TemperatureLabels::read);
        for (label, metric) in [
            ("edge", "gpu_temperature"),
            ("junction", "hotspot_temperature"),
            ("mem", "memory_temperature"),
        ] {
            let found = labels
                .as_ref()
                .map_err(|e| *e)
                .and_then(|table| table.source(label));
            match (monitor, found) {
                (Ok(hw), Ok(attr)) => self.add(
                    &format!("{}/{}", hw.prefix, attr),
                    metric,
                    "C",
                    value(&hw.dir, attr, Scale::MilliDegrees),
                ),
                (_, Err(e)) => self.add(&format!("hwmon/temp[label={label}]"), metric, "C", Err(e)),
                _ => unreachable!("a temperature label requires a bound hwmon"),
            }
        }
        if let (Ok(hw), Ok(table)) = (monitor, labels) {
            for (label, channels) in table.by_label {
                if channels.len() == 1 && matches!(label.as_str(), "edge" | "junction" | "mem") {
                    continue;
                }
                // The driver exported a temperature at this index, even though a
                // unique physical location cannot be established from its label.
                for attr in channels {
                    self.add(
                        &format!("{}/{}", hw.prefix, attr),
                        "temperature",
                        "C",
                        value(&hw.dir, &attr, Scale::MilliDegrees),
                    );
                }
            }
        }
    }

    fn revisions(&mut self, device: &Dir) {
        // Only the common little-endian driver header is decoded. Versioned
        // payload fields need an independently supported layout for that ASIC.
        let header = device
            .bytes("gpu_metrics")
            .map_err(status)
            .and_then(|data| {
                if data.len() < 4
                    || usize::from(u16::from_le_bytes([data[0], data[1]])) != data.len()
                {
                    return Err(SampleStatus::Unavailable);
                }
                Ok((f64::from(data[2]), f64::from(data[3])))
            });
        self.add(
            "gpu_metrics",
            "gpu_metrics_format_revision",
            "revision",
            header.map(|h| h.0),
        );
        self.add(
            "gpu_metrics",
            "gpu_metrics_content_revision",
            "revision",
            header.map(|h| h.1),
        );
        self.add(
            "gpu_metrics",
            "gpu_metrics_payload",
            "capability",
            Err(header.err().unwrap_or(SampleStatus::Unsupported)),
        );
    }
}

struct TemperatureLabels {
    by_label: BTreeMap<String, Vec<String>>,
    missing: SampleStatus,
}

impl TemperatureLabels {
    fn read(hw: &Hwmon) -> SampleResult<Self> {
        let mut indices = BTreeSet::new();
        for entry in hw.dir.entries().map_err(status)? {
            let name = entry.map_err(status)?.file_name();
            let Some(name) = name.to_str().and_then(|s| s.strip_prefix("temp")) else {
                continue;
            };
            let Some(digits) = name
                .strip_suffix("_input")
                .or_else(|| name.strip_suffix("_label"))
            else {
                continue;
            };
            if let Ok(index) = digits.parse::<u16>() {
                if index > 0 && digits == index.to_string() {
                    indices.insert(index);
                }
            }
        }
        let mut by_label = BTreeMap::<String, Vec<String>>::new();
        let mut missing = SampleStatus::Unsupported;
        for index in indices {
            let label = match hw.dir.text(&format!("temp{index}_label")) {
                Ok(label) => label.to_ascii_lowercase(),
                Err(e) => {
                    let reason = status(e);
                    if reason != SampleStatus::Unsupported {
                        missing = reason;
                    }
                    String::new()
                }
            };
            by_label
                .entry(label)
                .or_default()
                .push(format!("temp{index}_input"));
        }
        Ok(Self { by_label, missing })
    }

    fn source(&self, label: &str) -> SampleResult<&str> {
        match self.by_label.get(label).map(Vec::as_slice) {
            Some([only]) => Ok(only),
            Some(_) => Err(SampleStatus::Unavailable),
            None => Err(self.missing),
        }
    }
}

pub(super) fn collect(
    device: &Dir,
    device_path: &Path,
    binding: &GpuBinding,
    bus_epoch: u64,
    now_ns: u64,
    sequence: u64,
) -> Vec<Reading> {
    let mut batch = Batch {
        binding,
        bus_epoch,
        now_ns,
        sequence,
        readings: Vec::new(),
    };
    for (attr, metric, unit, scale) in [
        ("gpu_busy_percent", "gpu_utilization", "%", Scale::Percent),
        (
            "mem_busy_percent",
            "memory_utilization",
            "%",
            Scale::Percent,
        ),
        ("mem_info_vram_used", "vram_used", "bytes", Scale::Unsigned),
        (
            "mem_info_vram_total",
            "vram_total",
            "bytes",
            Scale::Unsigned,
        ),
    ] {
        batch.add(attr, metric, unit, value(device, attr, scale));
    }
    for (attr, metric) in [
        ("current_link_speed", "pcie_current_link_speed"),
        ("max_link_speed", "pcie_max_link_speed"),
    ] {
        batch.add(attr, metric, "GT/s", link_speed(device, attr));
    }
    for (attr, metric) in [
        ("current_link_width", "pcie_current_link_width"),
        ("max_link_width", "pcie_max_link_width"),
    ] {
        batch.add(attr, metric, "lanes", link_width(device, attr));
    }
    let monitor = hwmon(device, device_path);
    for (attr, metric, unit, scale) in [
        ("freq1_input", "graphics_clock", "MHz", Scale::Hertz),
        ("freq2_input", "memory_clock", "MHz", Scale::Hertz),
        ("power1_input", "power_instant", "W", Scale::Microwatts),
        ("power1_average", "power_average", "W", Scale::Microwatts),
        ("power1_cap", "power_limit", "W", Scale::Microwatts),
        ("power1_cap_min", "power_limit_min", "W", Scale::Microwatts),
        ("power1_cap_max", "power_limit_max", "W", Scale::Microwatts),
        (
            "power1_cap_default",
            "power_limit_default",
            "W",
            Scale::Microwatts,
        ),
        ("fan1_input", "fan_speed", "RPM", Scale::Unsigned),
        ("fan1_target", "fan_target", "RPM", Scale::Unsigned),
        ("pwm1", "fan_pwm_setting", "PWM", Scale::Pwm),
        ("pwm1_enable", "fan_pwm_mode", "code", Scale::Unsigned),
        ("in0_input", "voltage_input", "mV", Scale::Unsigned),
    ] {
        let (source, reading) = match &monitor {
            Ok(hw) => (
                format!("{}/{}", hw.prefix, attr),
                value(&hw.dir, attr, scale),
            ),
            Err(e) => (format!("hwmon/{attr}"), Err(*e)),
        };
        batch.add(&source, metric, unit, reading);
    }
    batch.temperatures(&monitor);
    batch.revisions(device);
    crate::overdrive::PhysicalTuning::read(device)
        .readings(|source, metric, unit, result| batch.add(source, metric, unit, result));
    batch.readings
}
