#[cfg(target_os = "linux")]
use crate::sysfs::Dir;
use isg_protocol::SampleStatus;
#[cfg(target_os = "linux")]
use isg_protocol::{GpuBinding, Reading, StreamKey, TimeBasis};
#[cfg(target_os = "linux")]
use std::collections::{BTreeMap, BTreeSet};
#[cfg(target_os = "linux")]
use std::ffi::OsStr;
#[cfg(target_os = "linux")]
use std::io;
#[cfg(target_os = "linux")]
use std::path::Path;

#[cfg(target_os = "linux")]
pub(super) const PROVIDER: &str = "amdgpu-sysfs";
#[cfg(target_os = "linux")]
const TTL_NS: u64 = 1_000_000_000;
type SampleResult<T> = Result<T, SampleStatus>;

#[cfg(target_os = "linux")]
pub(super) fn status(error: io::Error) -> SampleStatus {
    match error.kind() {
        io::ErrorKind::NotFound | io::ErrorKind::Unsupported => SampleStatus::Unsupported,
        io::ErrorKind::PermissionDenied => SampleStatus::PermissionDenied,
        io::ErrorKind::TimedOut => SampleStatus::Timeout,
        _ => SampleStatus::Unavailable,
    }
}

#[cfg(target_os = "linux")]
struct Hwmon {
    dir: Dir,
    prefix: String,
}

#[cfg(target_os = "linux")]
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
    Bool01,
    Unsigned,
}

fn parse_scaled(text: &str, scale: Scale) -> SampleResult<f64> {
    let n = text
        .trim()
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
        Scale::Bool01 if matches!(n, 0 | 1) => 1.0,
        Scale::Unsigned if n >= 0 => 1.0,
        _ => return Err(SampleStatus::Unavailable),
    };
    Ok(n as f64 / divisor)
}

#[cfg(target_os = "linux")]
fn value(dir: &Dir, attr: &str, scale: Scale) -> SampleResult<f64> {
    parse_scaled(&dir.text(attr).map_err(status)?, scale)
}

fn parse_link_speed(text: &str) -> SampleResult<f64> {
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

#[cfg(target_os = "linux")]
fn link_speed(dir: &Dir, attr: &str) -> SampleResult<f64> {
    parse_link_speed(&dir.text(attr).map_err(status)?)
}

fn parse_link_width(text: &str) -> SampleResult<f64> {
    let width = text.trim().parse::<u8>().ok();
    match width {
        Some(lanes @ (1 | 2 | 4 | 8 | 12 | 16 | 32)) => Ok(f64::from(lanes)),
        _ => Err(SampleStatus::Unavailable),
    }
}

#[cfg(target_os = "linux")]
fn link_width(dir: &Dir, attr: &str) -> SampleResult<f64> {
    parse_link_width(&dir.text(attr).map_err(status)?)
}

/// Parse the active `*`-marked DPM clock level from `pp_dpm_{sclk,mclk,socclk,fclk}`.
fn parse_dpm_active(text: &str) -> SampleResult<(u32, u32)> {
    let mut active = None;
    for line in text.lines().map(str::trim).filter(|s| !s.is_empty()) {
        let Some(body) = line.strip_suffix('*') else {
            continue;
        };
        if active.is_some() {
            return Err(SampleStatus::Unavailable);
        }
        let (index_part, freq_part) = body
            .trim()
            .split_once(':')
            .ok_or(SampleStatus::Unavailable)?;
        let level = index_part
            .trim()
            .parse::<u32>()
            .map_err(|_| SampleStatus::Unavailable)?;
        let freq_text = freq_part.trim();
        let digits_len = freq_text.bytes().take_while(u8::is_ascii_digit).count();
        if digits_len == 0 {
            return Err(SampleStatus::Unavailable);
        }
        let mhz = freq_text[..digits_len]
            .parse::<u32>()
            .map_err(|_| SampleStatus::Unavailable)?;
        let unit = freq_text[digits_len..].trim();
        if !matches!(unit, "Mhz" | "MHz") {
            return Err(SampleStatus::Unavailable);
        }
        active = Some((level, mhz));
    }
    active.ok_or(SampleStatus::Unavailable)
}

/// Map `power_dpm_force_performance_level` strings to deterministic kernel enum codes.
fn parse_performance_level(text: &str) -> SampleResult<f64> {
    let code = match text.trim() {
        "auto" => 0,
        "low" => 1,
        "high" => 2,
        "manual" => 3,
        "profile_standard" => 4,
        "profile_min_sclk" => 5,
        "profile_min_mclk" => 6,
        "profile_peak" => 7,
        "profile_exit" => 8,
        "perf_determinism" => 9,
        _ => return Err(SampleStatus::Unavailable),
    };
    Ok(f64::from(code))
}

/// Parse `ras/{umc,gfx,sdma}_err_count` (`ue: <N>`, `ce: <N>`, optional `de: <N>`).
fn parse_ras_err_count(text: &str) -> SampleResult<(f64, f64)> {
    let mut ce: Option<u64> = None;
    let mut ue: Option<u64> = None;
    let mut de: Option<u64> = None;
    for line in text.lines().map(str::trim).filter(|s| !s.is_empty()) {
        let (key, raw_val) = line.split_once(':').ok_or(SampleStatus::Unavailable)?;
        let count = raw_val
            .trim()
            .parse::<u64>()
            .map_err(|_| SampleStatus::Unavailable)?;
        if count > 1 << 53 {
            return Err(SampleStatus::Unavailable);
        }
        let slot = match key.trim() {
            "ce" => &mut ce,
            "ue" => &mut ue,
            "de" => &mut de,
            _ => return Err(SampleStatus::Unavailable),
        };
        if slot.replace(count).is_some() {
            return Err(SampleStatus::Unavailable);
        }
    }
    match (ce, ue) {
        (Some(ce), Some(ue)) => Ok((ce as f64, ue as f64)),
        _ => Err(SampleStatus::Unavailable),
    }
}

/// Parse `ras/gpu_vram_bad_pages` (`<hex_pfn> : <hex_page_size> : <R|P|F>` per line).
fn parse_bad_pages(text: &str) -> SampleResult<f64> {
    let mut count = 0_u64;
    for line in text.lines().map(str::trim).filter(|s| !s.is_empty()) {
        let mut parts = line.split(':');
        let Some(pfn) = parts.next().map(str::trim) else {
            return Err(SampleStatus::Unavailable);
        };
        let Some(size) = parts.next().map(str::trim) else {
            return Err(SampleStatus::Unavailable);
        };
        let Some(flag) = parts.next().map(str::trim) else {
            return Err(SampleStatus::Unavailable);
        };
        if parts.next().is_some() {
            return Err(SampleStatus::Unavailable);
        }
        let parse_hex = |s: &str| {
            let hex = s
                .strip_prefix("0x")
                .or_else(|| s.strip_prefix("0X"))
                .unwrap_or(s);
            if hex.is_empty() {
                return Err(SampleStatus::Unavailable);
            }
            u64::from_str_radix(hex, 16).map_err(|_| SampleStatus::Unavailable)
        };
        let _pfn = parse_hex(pfn)?;
        let page_size = parse_hex(size)?;
        if page_size == 0 || !matches!(flag, "R" | "P" | "F") {
            return Err(SampleStatus::Unavailable);
        }
        count = count
            .checked_add(1)
            .filter(|&n| n <= 1 << 53)
            .ok_or(SampleStatus::Unavailable)?;
    }
    Ok(count as f64)
}

// Upstream Linux kernel `drivers/gpu/drm/amd/include/kgd_pp_interface.h` exact
// natural-alignment (`#[repr(C)]`) sizes for supported `gpu_metrics` revisions.
const GPU_METRICS_V1_3_SIZE: usize = 120;
const GPU_METRICS_V1_4_SIZE: usize = 288;
const GPU_METRICS_V1_5_SIZE: usize = 352;
const GPU_METRICS_V2_1_SIZE: usize = 120;
const GPU_METRICS_V2_2_SIZE: usize = 128;
const GPU_METRICS_V2_3_SIZE: usize = 152;
const GPU_METRICS_V2_4_SIZE: usize = 168;
const GPU_METRICS_V3_0_SIZE: usize = 264;

struct DecodedGpuMetrics {
    format_revision: u8,
    content_revision: u8,
    payload_status: SampleResult<f64>,
    fields: Vec<(&'static str, &'static str, SampleResult<f64>)>,
}

fn le_u16(data: &[u8], offset: usize) -> u16 {
    u16::from_le_bytes([data[offset], data[offset + 1]])
}

fn le_u32(data: &[u8], offset: usize) -> u32 {
    u32::from_le_bytes([
        data[offset],
        data[offset + 1],
        data[offset + 2],
        data[offset + 3],
    ])
}

fn le_u64(data: &[u8], offset: usize) -> u64 {
    u64::from_le_bytes([
        data[offset],
        data[offset + 1],
        data[offset + 2],
        data[offset + 3],
        data[offset + 4],
        data[offset + 5],
        data[offset + 6],
        data[offset + 7],
    ])
}

fn opt_u16(raw: u16) -> SampleResult<f64> {
    if raw == u16::MAX {
        Err(SampleStatus::Unavailable)
    } else {
        Ok(f64::from(raw))
    }
}

fn opt_u16_div(raw: u16, divisor: f64) -> SampleResult<f64> {
    if raw == u16::MAX {
        Err(SampleStatus::Unavailable)
    } else {
        Ok(f64::from(raw) / divisor)
    }
}

fn opt_u16_percent(raw: u16, max_raw: u16, divisor: f64) -> SampleResult<f64> {
    if raw == u16::MAX || raw > max_raw {
        Err(SampleStatus::Unavailable)
    } else {
        Ok(f64::from(raw) / divisor)
    }
}

fn opt_u32(raw: u32) -> SampleResult<f64> {
    if raw == u32::MAX {
        Err(SampleStatus::Unavailable)
    } else {
        Ok(f64::from(raw))
    }
}

fn opt_u32_div(raw: u32, divisor: f64) -> SampleResult<f64> {
    if raw == u32::MAX {
        Err(SampleStatus::Unavailable)
    } else {
        Ok(f64::from(raw) / divisor)
    }
}

fn opt_u64_exact(raw: u64) -> SampleResult<f64> {
    if raw == u64::MAX || raw > 1 << 53 {
        Err(SampleStatus::Unavailable)
    } else {
        Ok(raw as f64)
    }
}

fn decode_gpu_metrics(data: &[u8]) -> SampleResult<DecodedGpuMetrics> {
    if data.len() < 4 || usize::from(le_u16(data, 0)) != data.len() {
        return Err(SampleStatus::Unavailable);
    }
    let format_revision = data[2];
    let content_revision = data[3];
    let mut fields = Vec::new();
    let supported = match (format_revision, content_revision, data.len()) {
        (1, 3, GPU_METRICS_V1_3_SIZE) => {
            fields.extend([
                (
                    "gpu_metrics_temperature_edge",
                    "C",
                    opt_u16(le_u16(data, 4)),
                ),
                (
                    "gpu_metrics_temperature_hotspot",
                    "C",
                    opt_u16(le_u16(data, 6)),
                ),
                ("gpu_metrics_temperature_mem", "C", opt_u16(le_u16(data, 8))),
                (
                    "gpu_metrics_gfx_activity",
                    "%",
                    opt_u16_percent(le_u16(data, 16), 100, 1.0),
                ),
                (
                    "gpu_metrics_umc_activity",
                    "%",
                    opt_u16_percent(le_u16(data, 18), 100, 1.0),
                ),
                (
                    "gpu_metrics_mm_activity",
                    "%",
                    opt_u16_percent(le_u16(data, 20), 100, 1.0),
                ),
                ("gpu_metrics_socket_power", "W", opt_u16(le_u16(data, 22))),
                ("gpu_metrics_gfxclk", "MHz", opt_u16(le_u16(data, 54))),
                ("gpu_metrics_socclk", "MHz", opt_u16(le_u16(data, 56))),
                ("gpu_metrics_uclk", "MHz", opt_u16(le_u16(data, 58))),
                (
                    "gpu_metrics_throttle_status",
                    "mask",
                    opt_u32(le_u32(data, 68)),
                ),
                ("gpu_metrics_fan_speed", "RPM", opt_u16(le_u16(data, 72))),
                (
                    "gpu_metrics_pcie_link_width",
                    "lanes",
                    opt_u16(le_u16(data, 74)),
                ),
                (
                    "gpu_metrics_pcie_link_speed",
                    "GT/s",
                    opt_u16_div(le_u16(data, 76), 10.0),
                ),
                ("gpu_metrics_voltage_soc", "mV", opt_u16(le_u16(data, 104))),
                ("gpu_metrics_voltage_gfx", "mV", opt_u16(le_u16(data, 106))),
                ("gpu_metrics_voltage_mem", "mV", opt_u16(le_u16(data, 108))),
                (
                    "gpu_metrics_indep_throttle_status",
                    "mask",
                    opt_u64_exact(le_u64(data, 112)),
                ),
            ]);
            true
        }
        (1, 4, GPU_METRICS_V1_4_SIZE) | (1, 5, GPU_METRICS_V1_5_SIZE) => {
            // v1.5 inserts `uint16_t jpeg_activity[32]` (64 bytes) right after `vcn_activity[4]`.
            let shift = if content_revision == 5 { 64 } else { 0 };
            fields.extend([
                (
                    "gpu_metrics_temperature_hotspot",
                    "C",
                    opt_u16(le_u16(data, 4)),
                ),
                ("gpu_metrics_temperature_mem", "C", opt_u16(le_u16(data, 6))),
                (
                    "gpu_metrics_temperature_vrsoc",
                    "C",
                    opt_u16(le_u16(data, 8)),
                ),
                ("gpu_metrics_socket_power", "W", opt_u16(le_u16(data, 10))),
                (
                    "gpu_metrics_gfx_activity",
                    "%",
                    opt_u16_percent(le_u16(data, 12), 100, 1.0),
                ),
                (
                    "gpu_metrics_umc_activity",
                    "%",
                    opt_u16_percent(le_u16(data, 14), 100, 1.0),
                ),
                (
                    "gpu_metrics_throttle_status",
                    "mask",
                    opt_u32(le_u32(data, 40 + shift)),
                ),
                (
                    "gpu_metrics_pcie_link_width",
                    "lanes",
                    opt_u16(le_u16(data, 48 + shift)),
                ),
                (
                    "gpu_metrics_pcie_link_speed",
                    "GT/s",
                    opt_u16_div(le_u16(data, 50 + shift), 10.0),
                ),
                (
                    "gpu_metrics_gfxclk",
                    "MHz",
                    opt_u16(le_u16(data, 240 + shift)),
                ),
                (
                    "gpu_metrics_socclk",
                    "MHz",
                    opt_u16(le_u16(data, 256 + shift)),
                ),
                (
                    "gpu_metrics_uclk",
                    "MHz",
                    opt_u16(le_u16(data, 280 + shift)),
                ),
            ]);
            if content_revision == 5 {
                fields.push((
                    "gpu_metrics_jpeg0_activity",
                    "%",
                    opt_u16_percent(le_u16(data, 24), 100, 1.0),
                ));
            }
            true
        }
        (2, 1, GPU_METRICS_V2_1_SIZE)
        | (2, 2, GPU_METRICS_V2_2_SIZE)
        | (2, 3, GPU_METRICS_V2_3_SIZE)
        | (2, 4, GPU_METRICS_V2_4_SIZE) => {
            fields.extend([
                (
                    "gpu_metrics_temperature_gfx",
                    "C",
                    opt_u16_div(le_u16(data, 4), 100.0),
                ),
                (
                    "gpu_metrics_temperature_soc",
                    "C",
                    opt_u16_div(le_u16(data, 6), 100.0),
                ),
                (
                    "gpu_metrics_gfx_activity",
                    "%",
                    opt_u16_percent(le_u16(data, 28), 10_000, 100.0),
                ),
                (
                    "gpu_metrics_mm_activity",
                    "%",
                    opt_u16_percent(le_u16(data, 30), 10_000, 100.0),
                ),
                (
                    "gpu_metrics_socket_power",
                    "W",
                    opt_u16_div(le_u16(data, 40), 1_000.0),
                ),
                (
                    "gpu_metrics_cpu_power",
                    "W",
                    opt_u16_div(le_u16(data, 42), 1_000.0),
                ),
                (
                    "gpu_metrics_soc_power",
                    "W",
                    opt_u16_div(le_u16(data, 44), 1_000.0),
                ),
                (
                    "gpu_metrics_gfx_power",
                    "W",
                    opt_u16_div(le_u16(data, 46), 1_000.0),
                ),
                ("gpu_metrics_gfxclk", "MHz", opt_u16(le_u16(data, 76))),
                ("gpu_metrics_socclk", "MHz", opt_u16(le_u16(data, 78))),
                ("gpu_metrics_uclk", "MHz", opt_u16(le_u16(data, 80))),
                ("gpu_metrics_fclk", "MHz", opt_u16(le_u16(data, 82))),
                (
                    "gpu_metrics_throttle_status",
                    "mask",
                    opt_u32(le_u32(data, 108)),
                ),
                ("gpu_metrics_fan_pwm", "PWM", opt_u16(le_u16(data, 112))),
            ]);
            if content_revision >= 2 {
                fields.push((
                    "gpu_metrics_indep_throttle_status",
                    "mask",
                    opt_u64_exact(le_u64(data, 120)),
                ));
            }
            if content_revision >= 3 {
                fields.extend([
                    (
                        "gpu_metrics_average_temperature_gfx",
                        "C",
                        opt_u16_div(le_u16(data, 128), 100.0),
                    ),
                    (
                        "gpu_metrics_average_temperature_soc",
                        "C",
                        opt_u16_div(le_u16(data, 130), 100.0),
                    ),
                ]);
            }
            if content_revision >= 4 {
                fields.extend([
                    ("gpu_metrics_voltage_soc", "mV", opt_u16(le_u16(data, 154))),
                    ("gpu_metrics_voltage_gfx", "mV", opt_u16(le_u16(data, 156))),
                    ("gpu_metrics_current_soc", "mA", opt_u16(le_u16(data, 160))),
                    ("gpu_metrics_current_gfx", "mA", opt_u16(le_u16(data, 162))),
                ]);
            }
            true
        }
        (3, 0, GPU_METRICS_V3_0_SIZE) => {
            fields.extend([
                (
                    "gpu_metrics_temperature_gfx",
                    "C",
                    opt_u16_div(le_u16(data, 4), 100.0),
                ),
                (
                    "gpu_metrics_temperature_soc",
                    "C",
                    opt_u16_div(le_u16(data, 6), 100.0),
                ),
                (
                    "gpu_metrics_temperature_skin",
                    "C",
                    opt_u16_div(le_u16(data, 40), 100.0),
                ),
                (
                    "gpu_metrics_gfx_activity",
                    "%",
                    opt_u16_percent(le_u16(data, 42), 100, 1.0),
                ),
                (
                    "gpu_metrics_vcn_activity",
                    "%",
                    opt_u16_percent(le_u16(data, 44), 100, 1.0),
                ),
                (
                    "gpu_metrics_socket_power",
                    "W",
                    opt_u32_div(le_u32(data, 112), 1_000.0),
                ),
                (
                    "gpu_metrics_ipu_power",
                    "W",
                    opt_u16_div(le_u16(data, 116), 1_000.0),
                ),
                (
                    "gpu_metrics_apu_power",
                    "W",
                    opt_u32_div(le_u32(data, 120), 1_000.0),
                ),
                (
                    "gpu_metrics_gfx_power",
                    "W",
                    opt_u32_div(le_u32(data, 124), 1_000.0),
                ),
                ("gpu_metrics_gfxclk", "MHz", opt_u16(le_u16(data, 174))),
                ("gpu_metrics_socclk", "MHz", opt_u16(le_u16(data, 176))),
                ("gpu_metrics_fclk", "MHz", opt_u16(le_u16(data, 182))),
                ("gpu_metrics_uclk", "MHz", opt_u16(le_u16(data, 186))),
                ("gpu_metrics_gfx_maxfreq", "MHz", opt_u16(le_u16(data, 224))),
                (
                    "gpu_metrics_throttle_residency_prochot",
                    "count",
                    opt_u32(le_u32(data, 228)),
                ),
                (
                    "gpu_metrics_throttle_residency_thm_gfx",
                    "count",
                    opt_u32(le_u32(data, 248)),
                ),
            ]);
            true
        }
        _ => false,
    };
    Ok(DecodedGpuMetrics {
        format_revision,
        content_revision,
        payload_status: if supported {
            Ok(1.0)
        } else {
            Err(SampleStatus::Unsupported)
        },
        fields,
    })
}

#[cfg(target_os = "linux")]
struct Batch<'a> {
    binding: &'a GpuBinding,
    bus_epoch: u64,
    now_ns: u64,
    sequence: u64,
    readings: Vec<Reading>,
}

#[cfg(target_os = "linux")]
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

    fn voltages(&mut self, monitor: &SampleResult<Hwmon>) {
        let hw = match monitor {
            Ok(hw) => hw,
            Err(e) => {
                self.add("hwmon/in0_input", "voltage_input", "mV", Err(*e));
                return;
            }
        };
        let label0 = hw.dir.text("in0_label");
        let label1 = hw.dir.text("in1_label");
        match label0 {
            Ok(label) if label.eq_ignore_ascii_case("vddgfx") => {
                self.add(
                    &format!("{}/in0_input", hw.prefix),
                    "voltage_input",
                    "mV",
                    value(&hw.dir, "in0_input", Scale::Unsigned),
                );
                if label1
                    .as_ref()
                    .is_ok_and(|l| l.eq_ignore_ascii_case("vddnb"))
                {
                    self.add(
                        &format!("{}/in1_input", hw.prefix),
                        "vddnb_voltage",
                        "mV",
                        value(&hw.dir, "in1_input", Scale::Unsigned),
                    );
                }
            }
            Ok(label) => {
                // Never mislabel vddnb or any other rail at in0_input as core vddgfx voltage.
                match label1 {
                    Ok(l1) if l1.eq_ignore_ascii_case("vddgfx") => self.add(
                        &format!("{}/in1_input", hw.prefix),
                        "voltage_input",
                        "mV",
                        value(&hw.dir, "in1_input", Scale::Unsigned),
                    ),
                    Err(e) if e.kind() != io::ErrorKind::NotFound => self.add(
                        &format!("{}/in1_input", hw.prefix),
                        "voltage_input",
                        "mV",
                        Err(status(e)),
                    ),
                    _ => self.add(
                        "hwmon/in[label=vddgfx]",
                        "voltage_input",
                        "mV",
                        Err(SampleStatus::Unsupported),
                    ),
                }
                if label.eq_ignore_ascii_case("vddnb") {
                    self.add(
                        &format!("{}/in0_input", hw.prefix),
                        "vddnb_voltage",
                        "mV",
                        value(&hw.dir, "in0_input", Scale::Unsigned),
                    );
                }
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                // Legacy drivers or minimal fixtures that omit in0_label keep in0_input readable.
                self.add(
                    &format!("{}/in0_input", hw.prefix),
                    "voltage_input",
                    "mV",
                    value(&hw.dir, "in0_input", Scale::Unsigned),
                );
            }
            Err(e) => {
                self.add(
                    &format!("{}/in0_input", hw.prefix),
                    "voltage_input",
                    "mV",
                    Err(status(e)),
                );
            }
        }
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
                .and_then(|table| table.index(label));
            for (suffix, metric_name) in [
                ("input", metric.to_owned()),
                ("crit", format!("{metric}_crit")),
                ("crit_hyst", format!("{metric}_crit_hyst")),
                ("emergency", format!("{metric}_emergency")),
            ] {
                match (monitor, found) {
                    (Ok(hw), Ok(index)) => {
                        let attr = format!("temp{index}_{suffix}");
                        self.add(
                            &format!("{}/{}", hw.prefix, attr),
                            &metric_name,
                            "C",
                            value(&hw.dir, &attr, Scale::MilliDegrees),
                        );
                    }
                    (_, Err(e)) => {
                        let channel = if suffix == "input" {
                            format!("hwmon/temp[label={label}]")
                        } else {
                            format!("hwmon/temp[label={label}]_{suffix}")
                        };
                        self.add(&channel, &metric_name, "C", Err(e));
                    }
                    _ => unreachable!("a temperature label requires a bound hwmon"),
                }
            }
        }
        if let (Ok(hw), Ok(table)) = (monitor, labels) {
            for (label, indices) in table.by_label {
                if indices.len() == 1 && matches!(label.as_str(), "edge" | "junction" | "mem") {
                    continue;
                }
                // The driver exported a temperature at this index, even though a
                // unique physical location cannot be established from its label.
                for index in indices {
                    let attr = format!("temp{index}_input");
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

    fn dpm(&mut self, device: &Dir) {
        for (attr, domain) in [
            ("pp_dpm_sclk", "sclk"),
            ("pp_dpm_mclk", "mclk"),
            ("pp_dpm_socclk", "socclk"),
            ("pp_dpm_fclk", "fclk"),
        ] {
            let parsed = device
                .text(attr)
                .map_err(status)
                .and_then(|text| parse_dpm_active(&text));
            self.add(
                attr,
                &format!("dpm_{domain}_clock"),
                "MHz",
                parsed.map(|(_, mhz)| f64::from(mhz)),
            );
            self.add(
                attr,
                &format!("dpm_{domain}_level"),
                "index",
                parsed.map(|(level, _)| f64::from(level)),
            );
        }
        self.add(
            "power_dpm_force_performance_level",
            "dpm_performance_level",
            "code",
            device
                .text("power_dpm_force_performance_level")
                .map_err(status)
                .and_then(|text| parse_performance_level(&text)),
        );
    }

    fn ras(&mut self, device: &Dir) {
        let ras_dir = device.child(OsStr::new("ras")).map_err(status);
        for block in ["umc", "gfx", "sdma"] {
            let attr = format!("{block}_err_count");
            let source = format!("ras/{attr}");
            let counts = match &ras_dir {
                Ok(dir) => dir
                    .text(&attr)
                    .map_err(status)
                    .and_then(|text| parse_ras_err_count(&text)),
                Err(e) => Err(*e),
            };
            self.add(
                &source,
                &format!("ras_{block}_corrected_errors"),
                "count",
                counts.map(|(ce, _)| ce),
            );
            self.add(
                &source,
                &format!("ras_{block}_uncorrected_errors"),
                "count",
                counts.map(|(_, ue)| ue),
            );
        }
        let bad_pages = match &ras_dir {
            Ok(dir) => dir
                .text("gpu_vram_bad_pages")
                .map_err(status)
                .and_then(|text| parse_bad_pages(&text)),
            Err(e) => Err(*e),
        };
        self.add(
            "ras/gpu_vram_bad_pages",
            "ras_vram_bad_pages",
            "count",
            bad_pages,
        );
    }

    fn gpu_metrics(&mut self, device: &Dir) {
        let decoded = device
            .bytes("gpu_metrics")
            .map_err(status)
            .and_then(|data| decode_gpu_metrics(&data));
        match decoded {
            Ok(metrics) => {
                self.add(
                    "gpu_metrics",
                    "gpu_metrics_format_revision",
                    "revision",
                    Ok(f64::from(metrics.format_revision)),
                );
                self.add(
                    "gpu_metrics",
                    "gpu_metrics_content_revision",
                    "revision",
                    Ok(f64::from(metrics.content_revision)),
                );
                self.add(
                    "gpu_metrics",
                    "gpu_metrics_payload",
                    "capability",
                    metrics.payload_status,
                );
                for (metric, unit, reading) in metrics.fields {
                    self.add("gpu_metrics", metric, unit, reading);
                }
            }
            Err(err) => {
                self.add(
                    "gpu_metrics",
                    "gpu_metrics_format_revision",
                    "revision",
                    Err(err),
                );
                self.add(
                    "gpu_metrics",
                    "gpu_metrics_content_revision",
                    "revision",
                    Err(err),
                );
                self.add("gpu_metrics", "gpu_metrics_payload", "capability", Err(err));
            }
        }
    }
}

#[cfg(target_os = "linux")]
struct TemperatureLabels {
    by_label: BTreeMap<String, Vec<u16>>,
    missing: SampleStatus,
}

#[cfg(target_os = "linux")]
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
                .or_else(|| name.strip_suffix("_crit"))
                .or_else(|| name.strip_suffix("_crit_hyst"))
                .or_else(|| name.strip_suffix("_emergency"))
            else {
                continue;
            };
            if let Ok(index) = digits.parse::<u16>() {
                if index > 0 && digits == index.to_string() {
                    indices.insert(index);
                }
            }
        }
        let mut by_label = BTreeMap::<String, Vec<u16>>::new();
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
            by_label.entry(label).or_default().push(index);
        }
        Ok(Self { by_label, missing })
    }

    fn index(&self, label: &str) -> SampleResult<u16> {
        match self.by_label.get(label).map(Vec::as_slice) {
            Some([only]) => Ok(*only),
            Some(_) => Err(SampleStatus::Unavailable),
            None => Err(self.missing),
        }
    }
}

#[cfg(target_os = "linux")]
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
        (
            "mem_info_vis_vram_used",
            "visible_vram_used",
            "bytes",
            Scale::Unsigned,
        ),
        (
            "mem_info_vis_vram_total",
            "visible_vram_total",
            "bytes",
            Scale::Unsigned,
        ),
        ("mem_info_gtt_used", "gtt_used", "bytes", Scale::Unsigned),
        ("mem_info_gtt_total", "gtt_total", "bytes", Scale::Unsigned),
        (
            "pcie_replay_count",
            "pcie_replay_count",
            "count",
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
    batch.dpm(device);
    batch.ras(device);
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
        ("fan1_min", "fan_min_speed", "RPM", Scale::Unsigned),
        ("fan1_max", "fan_max_speed", "RPM", Scale::Unsigned),
        ("fan1_enable", "fan_enable", "bool", Scale::Bool01),
        ("pwm1", "fan_pwm_setting", "PWM", Scale::Pwm),
        ("pwm1_min", "fan_pwm_min", "PWM", Scale::Pwm),
        ("pwm1_max", "fan_pwm_max", "PWM", Scale::Pwm),
        ("pwm1_enable", "fan_pwm_mode", "code", Scale::Unsigned),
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
    batch.voltages(&monitor);
    batch.temperatures(&monitor);
    batch.gpu_metrics(device);
    crate::overdrive::PhysicalTuning::read(device)
        .readings(|source, metric, unit, result| batch.add(source, metric, unit, result));
    batch.readings
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::mem::{offset_of, size_of};

    #[repr(C)]
    struct Header {
        structure_size: u16,
        format_revision: u8,
        content_revision: u8,
    }

    #[repr(C)]
    struct LayoutV1_3 {
        common_header: Header,
        temperature_edge: u16,
        temperature_hotspot: u16,
        temperature_mem: u16,
        temperature_vrgfx: u16,
        temperature_vrsoc: u16,
        temperature_vrmem: u16,
        average_gfx_activity: u16,
        average_umc_activity: u16,
        average_mm_activity: u16,
        average_socket_power: u16,
        energy_accumulator: u64,
        system_clock_counter: u64,
        average_clocks: [u16; 7],
        current_gfxclk: u16,
        current_socclk: u16,
        current_uclk: u16,
        current_other_clocks: [u16; 4],
        throttle_status: u32,
        current_fan_speed: u16,
        pcie_link_width: u16,
        pcie_link_speed: u16,
        padding: u16,
        gfx_activity_acc: u32,
        mem_activity_acc: u32,
        temperature_hbm: [u16; 4],
        firmware_timestamp: u64,
        voltage_soc: u16,
        voltage_gfx: u16,
        voltage_mem: u16,
        padding1: u16,
        indep_throttle_status: u64,
    }

    #[repr(C)]
    struct LayoutV1_4 {
        common_header: Header,
        temperature_hotspot: u16,
        temperature_mem: u16,
        temperature_vrsoc: u16,
        curr_socket_power: u16,
        average_gfx_activity: u16,
        average_umc_activity: u16,
        vcn_activity: [u16; 4],
        energy_accumulator: u64,
        system_clock_counter: u64,
        throttle_status: u32,
        gfxclk_lock_status: u32,
        pcie_link_width: u16,
        pcie_link_speed: u16,
        xgmi_link_width: u16,
        xgmi_link_speed: u16,
        gfx_activity_acc: u32,
        mem_activity_acc: u32,
        pcie_bandwidth_acc: u64,
        pcie_bandwidth_inst: u64,
        pcie_l0_to_recov_count_acc: u64,
        pcie_replay_count_acc: u64,
        pcie_replay_rover_count_acc: u64,
        xgmi_read_data_acc: [u64; 8],
        xgmi_write_data_acc: [u64; 8],
        firmware_timestamp: u64,
        current_gfxclk: [u16; 8],
        current_socclk: [u16; 4],
        current_vclk0: [u16; 4],
        current_dclk0: [u16; 4],
        current_uclk: u16,
        padding: u16,
    }

    #[repr(C)]
    struct LayoutV1_5 {
        common_header: Header,
        temperature_hotspot: u16,
        temperature_mem: u16,
        temperature_vrsoc: u16,
        curr_socket_power: u16,
        average_gfx_activity: u16,
        average_umc_activity: u16,
        vcn_activity: [u16; 4],
        jpeg_activity: [u16; 32],
        energy_accumulator: u64,
        system_clock_counter: u64,
        throttle_status: u32,
        gfxclk_lock_status: u32,
        pcie_link_width: u16,
        pcie_link_speed: u16,
        xgmi_link_width: u16,
        xgmi_link_speed: u16,
        gfx_activity_acc: u32,
        mem_activity_acc: u32,
        pcie_bandwidth_acc: u64,
        pcie_bandwidth_inst: u64,
        pcie_l0_to_recov_count_acc: u64,
        pcie_replay_count_acc: u64,
        pcie_replay_rover_count_acc: u64,
        xgmi_read_data_acc: [u64; 8],
        xgmi_write_data_acc: [u64; 8],
        firmware_timestamp: u64,
        current_gfxclk: [u16; 8],
        current_socclk: [u16; 4],
        current_vclk0: [u16; 4],
        current_dclk0: [u16; 4],
        current_uclk: u16,
        padding: u16,
    }

    #[repr(C)]
    struct LayoutV2_1 {
        common_header: Header,
        temperature_gfx: u16,
        temperature_soc: u16,
        temperature_core: [u16; 8],
        temperature_l3: [u16; 2],
        average_gfx_activity: u16,
        average_mm_activity: u16,
        system_clock_counter: u64,
        average_socket_power: u16,
        average_cpu_power: u16,
        average_soc_power: u16,
        average_gfx_power: u16,
        average_core_power: [u16; 8],
        average_clocks: [u16; 6],
        current_gfxclk: u16,
        current_socclk: u16,
        current_uclk: u16,
        current_fclk: u16,
        current_vclk: u16,
        current_dclk: u16,
        current_coreclk: [u16; 8],
        current_l3clk: [u16; 2],
        throttle_status: u32,
        fan_pwm: u16,
        padding: [u16; 3],
    }

    #[repr(C)]
    struct LayoutV2_2 {
        base: LayoutV2_1,
        indep_throttle_status: u64,
    }

    #[repr(C)]
    struct LayoutV2_3 {
        base: LayoutV2_2,
        average_temperature_gfx: u16,
        average_temperature_soc: u16,
        average_temperature_core: [u16; 8],
        average_temperature_l3: [u16; 2],
    }

    #[repr(C)]
    struct LayoutV2_4 {
        base: LayoutV2_3,
        average_cpu_voltage: u16,
        average_soc_voltage: u16,
        average_gfx_voltage: u16,
        average_cpu_current: u16,
        average_soc_current: u16,
        average_gfx_current: u16,
    }

    #[repr(C)]
    struct LayoutV3_0 {
        common_header: Header,
        temperature_gfx: u16,
        temperature_soc: u16,
        temperature_core: [u16; 16],
        temperature_skin: u16,
        average_gfx_activity: u16,
        average_vcn_activity: u16,
        average_ipu_activity: [u16; 8],
        average_core_c0_activity: [u16; 16],
        average_dram_reads: u16,
        average_dram_writes: u16,
        average_ipu_reads: u16,
        average_ipu_writes: u16,
        system_clock_counter: u64,
        average_socket_power: u32,
        average_ipu_power: u16,
        average_apu_power: u32,
        average_gfx_power: u32,
        average_dgpu_power: u32,
        average_all_core_power: u32,
        average_core_power: [u16; 16],
        average_sys_power: u16,
        stapm_power_limit: u16,
        current_stapm_power_limit: u16,
        average_gfxclk_frequency: u16,
        average_socclk_frequency: u16,
        average_vpeclk_frequency: u16,
        average_ipuclk_frequency: u16,
        average_fclk_frequency: u16,
        average_vclk_frequency: u16,
        average_uclk_frequency: u16,
        average_mpipu_frequency: u16,
        current_coreclk: [u16; 16],
        current_core_maxfreq: u16,
        current_gfx_maxfreq: u16,
        throttle_residency_prochot: u32,
        throttle_residency_spl: u32,
        throttle_residency_fppt: u32,
        throttle_residency_sppt: u32,
        throttle_residency_thm_core: u32,
        throttle_residency_thm_gfx: u32,
        throttle_residency_thm_soc: u32,
        time_filter_alphavalue: u32,
    }

    const _: () = {
        assert!(size_of::<LayoutV1_3>() == GPU_METRICS_V1_3_SIZE);
        assert!(offset_of!(LayoutV1_3, temperature_edge) == 4);
        assert!(offset_of!(LayoutV1_3, temperature_hotspot) == 6);
        assert!(offset_of!(LayoutV1_3, temperature_mem) == 8);
        assert!(offset_of!(LayoutV1_3, average_gfx_activity) == 16);
        assert!(offset_of!(LayoutV1_3, average_umc_activity) == 18);
        assert!(offset_of!(LayoutV1_3, average_mm_activity) == 20);
        assert!(offset_of!(LayoutV1_3, average_socket_power) == 22);
        assert!(offset_of!(LayoutV1_3, current_gfxclk) == 54);
        assert!(offset_of!(LayoutV1_3, current_socclk) == 56);
        assert!(offset_of!(LayoutV1_3, current_uclk) == 58);
        assert!(offset_of!(LayoutV1_3, throttle_status) == 68);
        assert!(offset_of!(LayoutV1_3, current_fan_speed) == 72);
        assert!(offset_of!(LayoutV1_3, pcie_link_width) == 74);
        assert!(offset_of!(LayoutV1_3, pcie_link_speed) == 76);
        assert!(offset_of!(LayoutV1_3, voltage_soc) == 104);
        assert!(offset_of!(LayoutV1_3, voltage_gfx) == 106);
        assert!(offset_of!(LayoutV1_3, voltage_mem) == 108);
        assert!(offset_of!(LayoutV1_3, indep_throttle_status) == 112);

        assert!(size_of::<LayoutV1_4>() == GPU_METRICS_V1_4_SIZE);
        assert!(offset_of!(LayoutV1_4, temperature_hotspot) == 4);
        assert!(offset_of!(LayoutV1_4, temperature_mem) == 6);
        assert!(offset_of!(LayoutV1_4, temperature_vrsoc) == 8);
        assert!(offset_of!(LayoutV1_4, curr_socket_power) == 10);
        assert!(offset_of!(LayoutV1_4, average_gfx_activity) == 12);
        assert!(offset_of!(LayoutV1_4, average_umc_activity) == 14);
        assert!(offset_of!(LayoutV1_4, throttle_status) == 40);
        assert!(offset_of!(LayoutV1_4, pcie_link_width) == 48);
        assert!(offset_of!(LayoutV1_4, pcie_link_speed) == 50);
        assert!(offset_of!(LayoutV1_4, current_gfxclk) == 240);
        assert!(offset_of!(LayoutV1_4, current_socclk) == 256);
        assert!(offset_of!(LayoutV1_4, current_uclk) == 280);

        assert!(size_of::<LayoutV1_5>() == GPU_METRICS_V1_5_SIZE);
        assert!(offset_of!(LayoutV1_5, jpeg_activity) == 24);
        assert!(offset_of!(LayoutV1_5, throttle_status) == 104);
        assert!(offset_of!(LayoutV1_5, pcie_link_width) == 112);
        assert!(offset_of!(LayoutV1_5, pcie_link_speed) == 114);
        assert!(offset_of!(LayoutV1_5, current_gfxclk) == 304);
        assert!(offset_of!(LayoutV1_5, current_socclk) == 320);
        assert!(offset_of!(LayoutV1_5, current_uclk) == 344);

        assert!(size_of::<LayoutV2_1>() == GPU_METRICS_V2_1_SIZE);
        assert!(offset_of!(LayoutV2_1, temperature_gfx) == 4);
        assert!(offset_of!(LayoutV2_1, temperature_soc) == 6);
        assert!(offset_of!(LayoutV2_1, average_gfx_activity) == 28);
        assert!(offset_of!(LayoutV2_1, average_mm_activity) == 30);
        assert!(offset_of!(LayoutV2_1, average_socket_power) == 40);
        assert!(offset_of!(LayoutV2_1, average_cpu_power) == 42);
        assert!(offset_of!(LayoutV2_1, average_soc_power) == 44);
        assert!(offset_of!(LayoutV2_1, average_gfx_power) == 46);
        assert!(offset_of!(LayoutV2_1, current_gfxclk) == 76);
        assert!(offset_of!(LayoutV2_1, current_socclk) == 78);
        assert!(offset_of!(LayoutV2_1, current_uclk) == 80);
        assert!(offset_of!(LayoutV2_1, current_fclk) == 82);
        assert!(offset_of!(LayoutV2_1, throttle_status) == 108);
        assert!(offset_of!(LayoutV2_1, fan_pwm) == 112);

        assert!(size_of::<LayoutV2_2>() == GPU_METRICS_V2_2_SIZE);
        assert!(offset_of!(LayoutV2_2, indep_throttle_status) == 120);
        assert!(size_of::<LayoutV2_3>() == GPU_METRICS_V2_3_SIZE);
        assert!(offset_of!(LayoutV2_3, average_temperature_gfx) == 128);
        assert!(offset_of!(LayoutV2_3, average_temperature_soc) == 130);
        assert!(size_of::<LayoutV2_4>() == GPU_METRICS_V2_4_SIZE);
        assert!(offset_of!(LayoutV2_4, average_soc_voltage) == 154);
        assert!(offset_of!(LayoutV2_4, average_gfx_voltage) == 156);
        assert!(offset_of!(LayoutV2_4, average_soc_current) == 160);
        assert!(offset_of!(LayoutV2_4, average_gfx_current) == 162);

        assert!(size_of::<LayoutV3_0>() == GPU_METRICS_V3_0_SIZE);
        assert!(offset_of!(LayoutV3_0, temperature_gfx) == 4);
        assert!(offset_of!(LayoutV3_0, temperature_soc) == 6);
        assert!(offset_of!(LayoutV3_0, temperature_skin) == 40);
        assert!(offset_of!(LayoutV3_0, average_gfx_activity) == 42);
        assert!(offset_of!(LayoutV3_0, average_vcn_activity) == 44);
        assert!(offset_of!(LayoutV3_0, average_socket_power) == 112);
        assert!(offset_of!(LayoutV3_0, average_ipu_power) == 116);
        assert!(offset_of!(LayoutV3_0, average_apu_power) == 120);
        assert!(offset_of!(LayoutV3_0, average_gfx_power) == 124);
        assert!(offset_of!(LayoutV3_0, average_gfxclk_frequency) == 174);
        assert!(offset_of!(LayoutV3_0, average_socclk_frequency) == 176);
        assert!(offset_of!(LayoutV3_0, average_fclk_frequency) == 182);
        assert!(offset_of!(LayoutV3_0, average_uclk_frequency) == 186);
        assert!(offset_of!(LayoutV3_0, current_gfx_maxfreq) == 224);
        assert!(offset_of!(LayoutV3_0, throttle_residency_prochot) == 228);
        assert!(offset_of!(LayoutV3_0, throttle_residency_thm_gfx) == 248);
    };

    #[test]
    fn gpu_metrics_c_abi_sizes_and_offsets_match_decoder() {
        assert_eq!(size_of::<LayoutV1_3>(), GPU_METRICS_V1_3_SIZE);
        assert_eq!(offset_of!(LayoutV1_3, temperature_edge), 4);
        assert_eq!(offset_of!(LayoutV1_3, average_socket_power), 22);
        assert_eq!(offset_of!(LayoutV1_3, current_gfxclk), 54);
        assert_eq!(offset_of!(LayoutV1_3, throttle_status), 68);
        assert_eq!(offset_of!(LayoutV1_3, current_fan_speed), 72);
        assert_eq!(offset_of!(LayoutV1_3, pcie_link_width), 74);
        assert_eq!(offset_of!(LayoutV1_3, pcie_link_speed), 76);
        assert_eq!(offset_of!(LayoutV1_3, voltage_soc), 104);
        assert_eq!(offset_of!(LayoutV1_3, voltage_gfx), 106);
        assert_eq!(offset_of!(LayoutV1_3, voltage_mem), 108);
        assert_eq!(offset_of!(LayoutV1_3, indep_throttle_status), 112);

        assert_eq!(size_of::<LayoutV1_4>(), GPU_METRICS_V1_4_SIZE);
        assert_eq!(offset_of!(LayoutV1_4, throttle_status), 40);
        assert_eq!(offset_of!(LayoutV1_4, pcie_link_width), 48);
        assert_eq!(offset_of!(LayoutV1_4, current_gfxclk), 240);
        assert_eq!(offset_of!(LayoutV1_4, current_socclk), 256);
        assert_eq!(offset_of!(LayoutV1_4, current_uclk), 280);

        assert_eq!(size_of::<LayoutV1_5>(), GPU_METRICS_V1_5_SIZE);
        assert_eq!(offset_of!(LayoutV1_5, jpeg_activity), 24);
        assert_eq!(offset_of!(LayoutV1_5, throttle_status), 104);
        assert_eq!(offset_of!(LayoutV1_5, current_gfxclk), 304);
        assert_eq!(offset_of!(LayoutV1_5, current_uclk), 344);

        assert_eq!(size_of::<LayoutV2_1>(), GPU_METRICS_V2_1_SIZE);
        assert_eq!(offset_of!(LayoutV2_1, average_gfx_activity), 28);
        assert_eq!(offset_of!(LayoutV2_1, average_socket_power), 40);
        assert_eq!(offset_of!(LayoutV2_1, current_gfxclk), 76);
        assert_eq!(offset_of!(LayoutV2_1, throttle_status), 108);
        assert_eq!(offset_of!(LayoutV2_1, fan_pwm), 112);

        assert_eq!(size_of::<LayoutV2_2>(), GPU_METRICS_V2_2_SIZE);
        assert_eq!(offset_of!(LayoutV2_2, indep_throttle_status), 120);
        assert_eq!(size_of::<LayoutV2_3>(), GPU_METRICS_V2_3_SIZE);
        assert_eq!(offset_of!(LayoutV2_3, average_temperature_gfx), 128);
        assert_eq!(size_of::<LayoutV2_4>(), GPU_METRICS_V2_4_SIZE);
        assert_eq!(offset_of!(LayoutV2_4, average_soc_voltage), 154);
        assert_eq!(offset_of!(LayoutV2_4, average_gfx_voltage), 156);
        assert_eq!(offset_of!(LayoutV2_4, average_soc_current), 160);
        assert_eq!(offset_of!(LayoutV2_4, average_gfx_current), 162);

        assert_eq!(size_of::<LayoutV3_0>(), GPU_METRICS_V3_0_SIZE);
        assert_eq!(offset_of!(LayoutV3_0, temperature_skin), 40);
        assert_eq!(offset_of!(LayoutV3_0, average_gfx_activity), 42);
        assert_eq!(offset_of!(LayoutV3_0, average_socket_power), 112);
        assert_eq!(offset_of!(LayoutV3_0, average_ipu_power), 116);
        assert_eq!(offset_of!(LayoutV3_0, average_apu_power), 120);
        assert_eq!(offset_of!(LayoutV3_0, average_gfx_power), 124);
        assert_eq!(offset_of!(LayoutV3_0, average_gfxclk_frequency), 174);
        assert_eq!(offset_of!(LayoutV3_0, average_socclk_frequency), 176);
        assert_eq!(offset_of!(LayoutV3_0, average_fclk_frequency), 182);
        assert_eq!(offset_of!(LayoutV3_0, average_uclk_frequency), 186);
        assert_eq!(offset_of!(LayoutV3_0, current_gfx_maxfreq), 224);
        assert_eq!(offset_of!(LayoutV3_0, throttle_residency_prochot), 228);
        assert_eq!(offset_of!(LayoutV3_0, throttle_residency_thm_gfx), 248);
    }

    fn put_u16(buf: &mut [u8], off: usize, v: u16) {
        buf[off..off + 2].copy_from_slice(&v.to_le_bytes());
    }
    fn put_u32(buf: &mut [u8], off: usize, v: u32) {
        buf[off..off + 4].copy_from_slice(&v.to_le_bytes());
    }
    fn put_u64(buf: &mut [u8], off: usize, v: u64) {
        buf[off..off + 8].copy_from_slice(&v.to_le_bytes());
    }

    fn header_buf(size: usize, fmt: u8, content: u8) -> Vec<u8> {
        let mut buf = vec![0xff; size];
        put_u16(&mut buf, 0, size as u16);
        buf[2] = fmt;
        buf[3] = content;
        buf
    }

    fn field(decoded: &DecodedGpuMetrics, name: &str) -> SampleResult<f64> {
        decoded
            .fields
            .iter()
            .find(|(m, _, _)| *m == name)
            .unwrap_or_else(|| panic!("missing {name}"))
            .2
    }

    #[test]
    fn gpu_metrics_decoders_handle_all_eight_revisions_sentinels_and_mismatches() {
        // v1.3 with valid values and 0xFFFF / 0xFFFFFFFF sentinels.
        let mut v13 = header_buf(GPU_METRICS_V1_3_SIZE, 1, 3);
        put_u16(&mut v13, 4, 52);
        put_u16(&mut v13, 6, 68);
        put_u16(&mut v13, 16, 0);
        put_u16(&mut v13, 22, 245);
        put_u16(&mut v13, 54, 2400);
        put_u16(&mut v13, 74, 16);
        put_u16(&mut v13, 76, 160);
        put_u64(&mut v13, 112, 0x05);
        let d13 = decode_gpu_metrics(&v13).unwrap();
        assert_eq!(d13.payload_status, Ok(1.0));
        assert_eq!(field(&d13, "gpu_metrics_temperature_edge"), Ok(52.0));
        assert_eq!(field(&d13, "gpu_metrics_temperature_hotspot"), Ok(68.0));
        assert_eq!(
            field(&d13, "gpu_metrics_temperature_mem"),
            Err(SampleStatus::Unavailable)
        );
        assert_eq!(field(&d13, "gpu_metrics_gfx_activity"), Ok(0.0));
        assert_eq!(field(&d13, "gpu_metrics_socket_power"), Ok(245.0));
        assert_eq!(field(&d13, "gpu_metrics_gfxclk"), Ok(2400.0));
        assert_eq!(field(&d13, "gpu_metrics_pcie_link_width"), Ok(16.0));
        assert_eq!(field(&d13, "gpu_metrics_pcie_link_speed"), Ok(16.0));
        assert_eq!(
            field(&d13, "gpu_metrics_throttle_status"),
            Err(SampleStatus::Unavailable)
        );
        assert_eq!(field(&d13, "gpu_metrics_indep_throttle_status"), Ok(5.0));

        // v1.4 & v1.5
        let mut v14 = header_buf(GPU_METRICS_V1_4_SIZE, 1, 4);
        put_u16(&mut v14, 4, 71);
        put_u16(&mut v14, 10, 310);
        put_u16(&mut v14, 240, 2100);
        let d14 = decode_gpu_metrics(&v14).unwrap();
        assert_eq!(d14.payload_status, Ok(1.0));
        assert_eq!(field(&d14, "gpu_metrics_temperature_hotspot"), Ok(71.0));
        assert_eq!(field(&d14, "gpu_metrics_socket_power"), Ok(310.0));
        assert_eq!(field(&d14, "gpu_metrics_gfxclk"), Ok(2100.0));

        let mut v15 = header_buf(GPU_METRICS_V1_5_SIZE, 1, 5);
        put_u16(&mut v15, 24, 37);
        put_u16(&mut v15, 344, 1300);
        let d15 = decode_gpu_metrics(&v15).unwrap();
        assert_eq!(d15.payload_status, Ok(1.0));
        assert_eq!(field(&d15, "gpu_metrics_jpeg0_activity"), Ok(37.0));
        assert_eq!(field(&d15, "gpu_metrics_uclk"), Ok(1300.0));

        // v2.1..v2.4
        for (content, size) in [
            (1, GPU_METRICS_V2_1_SIZE),
            (2, GPU_METRICS_V2_2_SIZE),
            (3, GPU_METRICS_V2_3_SIZE),
            (4, GPU_METRICS_V2_4_SIZE),
        ] {
            let mut buf = header_buf(size, 2, content);
            put_u16(&mut buf, 4, 4525);
            put_u16(&mut buf, 28, 6250);
            put_u16(&mut buf, 40, 25500);
            put_u16(&mut buf, 76, 1800);
            if content >= 2 {
                put_u64(&mut buf, 120, 0x10);
            }
            if content >= 3 {
                put_u16(&mut buf, 128, 4400);
            }
            if content >= 4 {
                put_u16(&mut buf, 156, 950);
                put_u16(&mut buf, 162, 12000);
            }
            let d = decode_gpu_metrics(&buf).unwrap();
            assert_eq!(d.payload_status, Ok(1.0));
            assert_eq!(field(&d, "gpu_metrics_temperature_gfx"), Ok(45.25));
            assert_eq!(field(&d, "gpu_metrics_gfx_activity"), Ok(62.5));
            assert_eq!(field(&d, "gpu_metrics_socket_power"), Ok(25.5));
            assert_eq!(field(&d, "gpu_metrics_gfxclk"), Ok(1800.0));
            if content >= 2 {
                assert_eq!(field(&d, "gpu_metrics_indep_throttle_status"), Ok(16.0));
            }
            if content >= 3 {
                assert_eq!(field(&d, "gpu_metrics_average_temperature_gfx"), Ok(44.0));
            }
            if content >= 4 {
                assert_eq!(field(&d, "gpu_metrics_voltage_gfx"), Ok(950.0));
                assert_eq!(field(&d, "gpu_metrics_current_gfx"), Ok(12000.0));
            }
        }

        // v3.0
        let mut v30 = header_buf(GPU_METRICS_V3_0_SIZE, 3, 0);
        put_u16(&mut v30, 4, 5150);
        put_u16(&mut v30, 40, 3925);
        put_u16(&mut v30, 42, 80);
        put_u32(&mut v30, 112, 45_000);
        put_u16(&mut v30, 174, 2200);
        put_u32(&mut v30, 228, 0);
        let d30 = decode_gpu_metrics(&v30).unwrap();
        assert_eq!(d30.payload_status, Ok(1.0));
        assert_eq!(field(&d30, "gpu_metrics_temperature_gfx"), Ok(51.5));
        assert_eq!(field(&d30, "gpu_metrics_temperature_skin"), Ok(39.25));
        assert_eq!(field(&d30, "gpu_metrics_gfx_activity"), Ok(80.0));
        assert_eq!(field(&d30, "gpu_metrics_socket_power"), Ok(45.0));
        assert_eq!(field(&d30, "gpu_metrics_gfxclk"), Ok(2200.0));
        assert_eq!(
            field(&d30, "gpu_metrics_throttle_residency_prochot"),
            Ok(0.0)
        );
        assert_eq!(
            field(&d30, "gpu_metrics_apu_power"),
            Err(SampleStatus::Unavailable)
        );

        // Known revision with mismatched structure_size stays Unsupported.
        let wrong_size = header_buf(128, 1, 3);
        let dm = decode_gpu_metrics(&wrong_size).unwrap();
        assert_eq!(dm.payload_status, Err(SampleStatus::Unsupported));
        assert!(dm.fields.is_empty());
    }

    #[test]
    fn text_parsers_validate_bounds_dpm_ras_and_links() {
        assert_eq!(
            parse_scaled("9007199254740992", Scale::Unsigned),
            Ok(9007199254740992.0)
        );
        assert_eq!(
            parse_scaled("9007199254740993", Scale::Unsigned),
            Err(SampleStatus::Unavailable)
        );
        assert_eq!(parse_scaled("-273150", Scale::MilliDegrees), Ok(-273.15));
        assert_eq!(
            parse_scaled("-273151", Scale::MilliDegrees),
            Err(SampleStatus::Unavailable)
        );
        assert_eq!(
            parse_scaled("101", Scale::Percent),
            Err(SampleStatus::Unavailable)
        );
        assert_eq!(
            parse_scaled("256", Scale::Pwm),
            Err(SampleStatus::Unavailable)
        );
        assert_eq!(
            parse_scaled("2", Scale::Bool01),
            Err(SampleStatus::Unavailable)
        );
        assert_eq!(parse_scaled("253125000", Scale::Microwatts), Ok(253.125));
        assert_eq!(
            parse_scaled("-1", Scale::Hertz),
            Err(SampleStatus::Unavailable)
        );

        assert_eq!(parse_link_speed("16.0 GT/s"), Ok(16.0));
        assert_eq!(parse_link_speed("0 GT/s"), Err(SampleStatus::Unavailable));
        assert_eq!(
            parse_link_speed("-8.0 GT/s PCIe"),
            Err(SampleStatus::Unavailable)
        );
        assert_eq!(parse_link_width("16"), Ok(16.0));
        for bad in ["0", "3", "64", "-4"] {
            assert_eq!(parse_link_width(bad), Err(SampleStatus::Unavailable));
        }

        assert_eq!(
            parse_dpm_active("0: 500Mhz \n1: 1200Mhz *\n2: 2400Mhz\n"),
            Ok((1, 1200))
        );
        assert_eq!(parse_dpm_active("0: 500MHz *\n"), Ok((0, 500)));
        assert_eq!(
            parse_dpm_active("0: 500Mhz\n1: 1200Mhz\n"),
            Err(SampleStatus::Unavailable)
        );
        assert_eq!(
            parse_dpm_active("0: 500Mhz *\n1: 1200Mhz *\n"),
            Err(SampleStatus::Unavailable)
        );
        assert_eq!(parse_performance_level("manual\n"), Ok(3.0));
        assert_eq!(
            parse_performance_level("bogus"),
            Err(SampleStatus::Unavailable)
        );

        assert_eq!(parse_ras_err_count("ue: 0\nce: 4\n"), Ok((4.0, 0.0)));
        assert_eq!(parse_ras_err_count("ue: 1\nce: 2\nde: 3\n"), Ok((2.0, 1.0)));
        assert_eq!(
            parse_ras_err_count("ue: 0\n"),
            Err(SampleStatus::Unavailable)
        );
        assert_eq!(
            parse_ras_err_count("ue: 0\nce: 1\nce: 2\n"),
            Err(SampleStatus::Unavailable)
        );

        assert_eq!(parse_bad_pages(""), Ok(0.0));
        assert_eq!(
            parse_bad_pages("0x00001000 : 0x00001000 : R\n0x00002000 : 0x00001000 : P\n"),
            Ok(2.0)
        );
        assert_eq!(
            parse_bad_pages("0x1000 : 0x0 : R\n"),
            Err(SampleStatus::Unavailable)
        );
        assert_eq!(
            parse_bad_pages("0x1000 : 0x1000 : X\n"),
            Err(SampleStatus::Unavailable)
        );
    }
}
