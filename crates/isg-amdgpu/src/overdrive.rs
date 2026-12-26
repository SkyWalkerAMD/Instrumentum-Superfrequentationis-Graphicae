//! Read-only interpretation of explicitly labeled amdgpu OverDrive attributes.
#[cfg(target_os = "linux")]
use crate::{sensors::status, sysfs::Dir};
use isg_protocol::{
    AmdFanAnchor, AmdRange, AmdTuning, AmdTuningCaps, AmdTuningState, ErrorKind, GpuBinding,
    IsgError, IsgResult, SampleStatus,
};
use std::collections::BTreeMap;
#[cfg(target_os = "linux")]
use std::ffi::OsStr;
use std::ops::RangeInclusive;

type Evidence<T> = Result<T, SampleStatus>;
#[cfg(target_os = "linux")]
const PP: &str = "pp_od_clk_voltage";
const FAN: &str = "gpu_od/fan_ctrl/fan_curve";
const MHZ: &[&str] = &["MHz", "Mhz"];
const MV: &[&str] = &["mV", "mv"];
const CELSIUS: &[&str] = &["C", "°C"];
const DUTY: &[&str] = &["%"];
const BARE_ONLY: &[&str] = &[""];
const BARE_OR_CELSIUS: &[&str] = &["C", "°C", ""];
const BARE_OR_DUTY: &[&str] = &["%", ""];
const BARE_OR_RPM: &[&str] = &["RPM", "rpm", ""];

struct Sections<'a>(BTreeMap<&'a str, Option<Vec<&'a str>>>);

impl<'a> Sections<'a> {
    fn parse(text: &'a str) -> Self {
        let mut sections = BTreeMap::new();
        let mut current = None;
        for line in text.lines().map(str::trim).filter(|s| !s.is_empty()) {
            if let Some(heading) = line.strip_suffix(':').filter(|s| {
                !s.is_empty()
                    && s.bytes()
                        .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b'_')
            }) {
                use std::collections::btree_map::Entry;
                match sections.entry(heading) {
                    Entry::Vacant(entry) => {
                        entry.insert(Some(Vec::new()));
                    }
                    Entry::Occupied(mut entry) => {
                        entry.insert(None);
                    }
                }
                current = Some(heading);
            } else if let Some(Some(rows)) = current.and_then(|name| sections.get_mut(name)) {
                rows.push(line);
            }
        }
        Self(sections)
    }

    fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    fn rows(&self, name: &str) -> Evidence<&[&'a str]> {
        match self.0.get(name) {
            None => Err(SampleStatus::Unsupported),
            Some(Some(rows)) if !rows.is_empty() => Ok(rows),
            _ => Err(SampleStatus::Unavailable),
        }
    }

    fn rows_any(&self, names: &[&str]) -> Evidence<&[&'a str]> {
        let mut found = None;
        for &name in names {
            match self.0.get(name) {
                None => {}
                Some(Some(rows)) if !rows.is_empty() => {
                    if found.is_some() {
                        return Err(SampleStatus::Unavailable);
                    }
                    found = Some(rows.as_slice());
                }
                _ => return Err(SampleStatus::Unavailable),
            }
        }
        found.ok_or(SampleStatus::Unsupported)
    }
}

fn section<'s, 'a>(source: &'s Evidence<Sections<'a>>, name: &str) -> Evidence<&'s [&'a str]> {
    source.as_ref().map_err(|e| *e)?.rows(name)
}

/// Consume exactly one signed integer and its case-sensitive driver unit per operand.
fn quantities<const N: usize>(mut input: &str, units: [&[&str]; N]) -> Evidence<[i32; N]> {
    let mut values = [0; N];
    for (index, spellings) in units.iter().enumerate() {
        input = input.trim_start();
        let digits = input.strip_prefix(['-', '+']).unwrap_or(input);
        let count = digits.bytes().take_while(u8::is_ascii_digit).count();
        if count == 0 {
            return Err(SampleStatus::Unavailable);
        }
        let end = input.len() - digits.len() + count;
        values[index] = input[..end]
            .parse()
            .map_err(|_| SampleStatus::Unavailable)?;
        let with_unit = input[end..].trim_start();
        let matched = spellings
            .iter()
            .filter(|unit| !unit.is_empty())
            .find_map(|unit| with_unit.strip_prefix(unit))
            .or_else(|| {
                let allows_bare = spellings.contains(&"");
                let rest = &input[end..];
                (allows_bare && (rest.is_empty() || rest.starts_with(char::is_whitespace)))
                    .then_some(rest)
            });
        input = matched.ok_or(SampleStatus::Unavailable)?;
        if !input.is_empty() && !input.starts_with(char::is_whitespace) {
            return Err(SampleStatus::Unavailable);
        }
    }
    if !input.trim().is_empty() {
        return Err(SampleStatus::Unavailable);
    }
    Ok(values)
}

fn indexed(line: &str, expected: usize) -> Evidence<&str> {
    let (index, value) = line.split_once(':').ok_or(SampleStatus::Unavailable)?;
    if index.trim() != expected.to_string() {
        return Err(SampleStatus::Unavailable);
    }
    Ok(value.trim())
}

fn clocks(rows: &[&str]) -> Evidence<[i32; 2]> {
    // A legacy list of performance states or voltage/frequency pairs does not
    // establish an independently readable minimum and maximum clock setting.
    if rows.len() != 2
        || rows
            .iter()
            .any(|row| row.to_ascii_lowercase().contains("mv"))
    {
        return Err(SampleStatus::Unsupported);
    }
    let [min] = quantities(indexed(rows[0], 0)?, [MHZ])?;
    let [max] = quantities(indexed(rows[1], 1)?, [MHZ])?;
    if min < 0 || min > max {
        return Err(SampleStatus::Unavailable);
    }
    Ok([min, max])
}

fn signed_scalar(rows: &[&str], unit: &[&str]) -> Evidence<i32> {
    let [line] = rows else {
        return Err(SampleStatus::Unavailable);
    };
    let value = if line.contains(':') {
        indexed(line, 0)?
    } else {
        line
    };
    let [parsed] = quantities(value, [unit])?;
    Ok(parsed)
}

fn fan_points(rows: &[&str]) -> Evidence<Vec<AmdFanAnchor>> {
    // Keep even a future, unknown driver table bounded on the public observation wire.
    if rows.len() > 32 {
        return Err(SampleStatus::Unsupported);
    }
    let mut points: Vec<AmdFanAnchor> = Vec::with_capacity(rows.len());
    for (index, line) in rows.iter().enumerate() {
        let [temperature_c, duty] = quantities(indexed(line, index)?, [CELSIUS, DUTY])?;
        let duty_percent = u8::try_from(duty).map_err(|_| SampleStatus::Unavailable)?;
        // Stock unprogrammed RDNA3 tables (0: 0C 0% ... 4: 0C 0%) fail strict temperature
        // monotonicity and cleanly map to Unavailable instead of fabricating zero anchors.
        if duty_percent > 100
            || points
                .last()
                .is_some_and(|p| temperature_c <= p.temperature_c || duty_percent < p.duty_percent)
        {
            return Err(SampleStatus::Unavailable);
        }
        points.push(AmdFanAnchor {
            temperature_c,
            duty_percent,
        });
    }
    Ok(points)
}

fn range_any(
    source: &Evidence<Sections<'_>>,
    names: &[&str],
    unit: &[&str],
    limits: RangeInclusive<i32>,
) -> Evidence<(&'static str, AmdRange)> {
    let rows = section(source, "OD_RANGE")?;
    let mut matched: Option<(&'static str, &str)> = None;
    for line in rows {
        let Some((label, values)) = line.split_once(':') else {
            continue;
        };
        let label = label.trim();
        let Some(&canonical) = names.iter().find(|&&name| name == label) else {
            continue;
        };
        // Avoid borrowing non-'static names by returning the matched static label below.
        let _ = canonical;
        if matched.is_some() {
            return Err(SampleStatus::Unavailable);
        }
        matched = Some((
            match label {
                "FAN_CURVE(temp)" => "FAN_CURVE(temp)",
                "FAN_CURVE(hotspot temp)" => "FAN_CURVE(hotspot temp)",
                _ => "",
            },
            values,
        ));
    }
    let (matched_name, values) = matched.ok_or(SampleStatus::Unsupported)?;
    let [min, max] = quantities(values, [unit, unit])?;
    if min > max || !limits.contains(&min) || !limits.contains(&max) {
        return Err(SampleStatus::Unavailable);
    }
    Ok((
        matched_name,
        AmdRange {
            min,
            max,
            step: None,
            step_origin: None,
        },
    ))
}

fn range(
    source: &Evidence<Sections<'_>>,
    name: &str,
    unit: &[&str],
    limits: RangeInclusive<i32>,
) -> Evidence<AmdRange> {
    range_any(source, &[name], unit, limits).map(|(_, range)| range)
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct FanControlSpec {
    file: &'static str,
    headings: &'static [&'static str],
    range_keys: &'static [&'static str],
    units: &'static [&'static str],
    min_limit: i32,
    max_limit: i32,
    metric: &'static str,
    unit: &'static str,
    emit_range: bool,
}

const FAN_CONTROL_SPECS: [FanControlSpec; 6] = [
    FanControlSpec {
        file: "fan_zero_rpm_enable",
        headings: &[
            "FAN_ZERO_RPM_ENABLE",
            "FAN_ZERO_RPM",
            "OD_FAN_ZERO_RPM_ENABLE",
        ],
        range_keys: &["ZERO_RPM_ENABLE", "FAN_ZERO_RPM_ENABLE", "ZERO_RPM"],
        units: BARE_ONLY,
        min_limit: 0,
        max_limit: 1,
        metric: "fan_zero_rpm_enable",
        unit: "bool",
        emit_range: false,
    },
    FanControlSpec {
        file: "fan_zero_rpm_stop_temperature",
        headings: &[
            "FAN_ZERO_RPM_STOP_TEMPERATURE",
            "OD_FAN_ZERO_RPM_STOP_TEMPERATURE",
        ],
        range_keys: &["ZERO_RPM_STOP_TEMPERATURE", "FAN_ZERO_RPM_STOP_TEMPERATURE"],
        units: BARE_OR_CELSIUS,
        min_limit: -273,
        max_limit: i32::MAX,
        metric: "fan_zero_rpm_stop_temperature",
        unit: "C",
        emit_range: true,
    },
    FanControlSpec {
        file: "fan_minimum_pwm",
        headings: &["FAN_MINIMUM_PWM", "OD_FAN_MINIMUM_PWM"],
        range_keys: &["MINIMUM_PWM", "FAN_MINIMUM_PWM"],
        units: BARE_OR_DUTY,
        min_limit: 0,
        max_limit: 100,
        metric: "fan_minimum_pwm",
        unit: "%",
        emit_range: true,
    },
    FanControlSpec {
        file: "fan_target_temperature",
        headings: &["FAN_TARGET_TEMPERATURE", "OD_FAN_TARGET_TEMPERATURE"],
        range_keys: &["TARGET_TEMPERATURE", "FAN_TARGET_TEMPERATURE"],
        units: BARE_OR_CELSIUS,
        min_limit: -273,
        max_limit: i32::MAX,
        metric: "fan_target_temperature",
        unit: "C",
        emit_range: true,
    },
    FanControlSpec {
        file: "acoustic_limit_rpm_threshold",
        headings: &[
            "ACOUSTIC_LIMIT",
            "OD_ACOUSTIC_LIMIT",
            "ACOUSTIC_LIMIT_RPM_THRESHOLD",
        ],
        range_keys: &["ACOUSTIC_LIMIT", "ACOUSTIC_LIMIT_RPM_THRESHOLD"],
        units: BARE_OR_RPM,
        min_limit: 0,
        max_limit: i32::MAX,
        metric: "acoustic_limit_rpm_threshold",
        unit: "RPM",
        emit_range: true,
    },
    FanControlSpec {
        file: "acoustic_target_rpm_threshold",
        headings: &[
            "ACOUSTIC_TARGET",
            "OD_ACOUSTIC_TARGET",
            "ACOUSTIC_TARGET_RPM_THRESHOLD",
        ],
        range_keys: &["ACOUSTIC_TARGET", "ACOUSTIC_TARGET_RPM_THRESHOLD"],
        units: BARE_OR_RPM,
        min_limit: 0,
        max_limit: i32::MAX,
        metric: "acoustic_target_rpm_threshold",
        unit: "RPM",
        emit_range: true,
    },
];

#[derive(Clone, Copy, PartialEq, Eq)]
struct FanControlReading {
    value: Evidence<i32>,
    range: Evidence<AmdRange>,
}

fn parse_fan_control(raw: Evidence<&str>, spec: &FanControlSpec) -> FanControlReading {
    let limits = spec.min_limit..=spec.max_limit;
    let text = match raw {
        Ok(text) => text,
        Err(status) => {
            return FanControlReading {
                value: Err(status),
                range: Err(status),
            };
        }
    };
    let sections = Sections::parse(text);
    if sections.is_empty() {
        let lines: Vec<&str> = text
            .lines()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .collect();
        let value = match lines.as_slice() {
            [only] => quantities(only, [spec.units]).and_then(|[v]| {
                limits
                    .contains(&v)
                    .then_some(v)
                    .ok_or(SampleStatus::Unavailable)
            }),
            _ => Err(SampleStatus::Unavailable),
        };
        return FanControlReading {
            value,
            range: Err(SampleStatus::Unsupported),
        };
    }
    let parsed = Ok(sections);
    let value = parsed
        .as_ref()
        .map_err(|e| *e)
        .and_then(|s| s.rows_any(spec.headings))
        .and_then(|rows| signed_scalar(rows, spec.units))
        .and_then(|v| {
            limits
                .contains(&v)
                .then_some(v)
                .ok_or(SampleStatus::Unavailable)
        });
    let range = range_any(&parsed, spec.range_keys, spec.units, limits).map(|(_, r)| r);
    FanControlReading { value, range }
}

#[derive(PartialEq, Eq)]
pub(super) struct PhysicalTuning {
    clocks: Evidence<[i32; 2]>,
    core_clock_offset: Evidence<i32>,
    memory_clocks: Evidence<[i32; 2]>,
    offset: Evidence<i32>,
    fan: Evidence<Vec<AmdFanAnchor>>,
    clock_range: Evidence<AmdRange>,
    core_clock_offset_range: Evidence<AmdRange>,
    memory_clock_range: Evidence<AmdRange>,
    offset_range: Evidence<AmdRange>,
    temperature_range: Evidence<AmdRange>,
    temperature_range_label: &'static str,
    duty_range: Evidence<AmdRange>,
    fan_controls: [FanControlReading; 6],
}

impl PhysicalTuning {
    fn parse(
        pp_text: Evidence<&str>,
        fan_text: Evidence<&str>,
        fan_ctrl_texts: [Evidence<&str>; 6],
    ) -> Self {
        let pp = pp_text.map(Sections::parse);
        let fan = fan_text.map(Sections::parse);
        let (temperature_range_label, temperature_range) = match range_any(
            &fan,
            &["FAN_CURVE(hotspot temp)", "FAN_CURVE(temp)"],
            CELSIUS,
            i32::MIN..=i32::MAX,
        ) {
            Ok((label, range)) => (label, Ok(range)),
            Err(status) => ("FAN_CURVE(hotspot temp)", Err(status)),
        };
        let fan_controls = std::array::from_fn(|index| {
            parse_fan_control(fan_ctrl_texts[index], &FAN_CONTROL_SPECS[index])
        });
        Self {
            clocks: section(&pp, "OD_SCLK").and_then(clocks),
            core_clock_offset: section(&pp, "OD_SCLK_OFFSET")
                .and_then(|rows| signed_scalar(rows, MHZ)),
            memory_clocks: section(&pp, "OD_MCLK").and_then(clocks),
            offset: section(&pp, "OD_VDDGFX_OFFSET").and_then(|rows| signed_scalar(rows, MV)),
            fan: section(&fan, "OD_FAN_CURVE").and_then(fan_points),
            clock_range: range(&pp, "SCLK", MHZ, 0..=i32::MAX),
            core_clock_offset_range: range(&pp, "SCLK_OFFSET", MHZ, i32::MIN..=i32::MAX),
            memory_clock_range: range(&pp, "MCLK", MHZ, 0..=i32::MAX),
            offset_range: range(&pp, "VDDGFX_OFFSET", MV, i32::MIN..=i32::MAX),
            temperature_range,
            temperature_range_label,
            duty_range: range(&fan, "FAN_CURVE(fan speed)", DUTY, 0..=100),
            fan_controls,
        }
    }

    #[cfg(target_os = "linux")]
    pub(super) fn read(device: &Dir) -> Self {
        let pp_text = device.text(PP).map_err(status);
        let fan_ctrl = device
            .child(OsStr::new("gpu_od"))
            .and_then(|d| d.child(OsStr::new("fan_ctrl")))
            .map_err(status);
        let read_fan_ctrl = |name: &str| match &fan_ctrl {
            Ok(dir) => dir.text(name).map_err(status),
            Err(e) => Err(*e),
        };
        let fan_text = read_fan_ctrl("fan_curve");
        let sibling_texts: [Evidence<String>; 6] =
            std::array::from_fn(|index| read_fan_ctrl(FAN_CONTROL_SPECS[index].file));
        let sibling_refs =
            std::array::from_fn(|index| sibling_texts[index].as_deref().map_err(|e| *e));
        Self::parse(
            pp_text.as_deref().map_err(|e| *e),
            fan_text.as_deref().map_err(|e| *e),
            sibling_refs,
        )
    }

    pub(super) fn readings(&self, mut emit: impl FnMut(&str, &str, &str, Evidence<f64>)) {
        emit(
            "pp_od_clk_voltage#OD_SCLK[0]",
            "configured_core_min_clock",
            "MHz",
            self.clocks.map(|v| f64::from(v[0])),
        );
        emit(
            "pp_od_clk_voltage#OD_SCLK[1]",
            "configured_core_max_clock",
            "MHz",
            self.clocks.map(|v| f64::from(v[1])),
        );
        emit(
            "pp_od_clk_voltage#OD_SCLK_OFFSET",
            "configured_core_clock_offset",
            "MHz",
            self.core_clock_offset.map(f64::from),
        );
        emit(
            "pp_od_clk_voltage#OD_MCLK[0]",
            "configured_memory_min_clock",
            "MHz",
            self.memory_clocks.map(|v| f64::from(v[0])),
        );
        emit(
            "pp_od_clk_voltage#OD_MCLK[1]",
            "configured_memory_max_clock",
            "MHz",
            self.memory_clocks.map(|v| f64::from(v[1])),
        );
        emit(
            "pp_od_clk_voltage#OD_VDDGFX_OFFSET",
            "configured_voltage_offset",
            "mV",
            self.offset.map(f64::from),
        );
        let temp_range_source = format!("{FAN}#OD_RANGE/{}", self.temperature_range_label);
        for (source, metric, unit, result) in [
            (
                "pp_od_clk_voltage#OD_RANGE/SCLK",
                "core_clock_range",
                "MHz",
                self.clock_range,
            ),
            (
                "pp_od_clk_voltage#OD_RANGE/SCLK_OFFSET",
                "core_clock_offset_range",
                "MHz",
                self.core_clock_offset_range,
            ),
            (
                "pp_od_clk_voltage#OD_RANGE/MCLK",
                "memory_clock_range",
                "MHz",
                self.memory_clock_range,
            ),
            (
                "pp_od_clk_voltage#OD_RANGE/VDDGFX_OFFSET",
                "voltage_offset_range",
                "mV",
                self.offset_range,
            ),
            (
                temp_range_source.as_str(),
                "fan_temperature_range",
                "C",
                self.temperature_range,
            ),
            (
                "gpu_od/fan_ctrl/fan_curve#OD_RANGE/FAN_CURVE(fan speed)",
                "fan_duty_range",
                "%",
                self.duty_range,
            ),
        ] {
            emit(
                source,
                &format!("{metric}_min"),
                unit,
                result.map(|r| f64::from(r.min)),
            );
            emit(
                source,
                &format!("{metric}_max"),
                unit,
                result.map(|r| f64::from(r.max)),
            );
        }
        emit(
            FAN,
            "fan_curve_point_count",
            "points",
            self.fan.as_ref().map(|p| p.len() as f64).map_err(|e| *e),
        );
        if let Ok(points) = &self.fan {
            for (index, point) in points.iter().enumerate() {
                let source = format!("{FAN}#OD_FAN_CURVE[{index}]");
                let (temperature, duty) = if points.len() == 5 {
                    ("configured_fan_temperature", "configured_fan_duty")
                } else {
                    ("driver_fan_point_temperature", "driver_fan_point_duty")
                };
                emit(
                    &source,
                    temperature,
                    "C",
                    Ok(f64::from(point.temperature_c)),
                );
                emit(&source, duty, "%", Ok(f64::from(point.duty_percent)));
            }
        }
        for (spec, reading) in FAN_CONTROL_SPECS.iter().zip(self.fan_controls.iter()) {
            let source = format!("gpu_od/fan_ctrl/{}", spec.file);
            emit(
                &source,
                spec.metric,
                spec.unit,
                reading.value.map(f64::from),
            );
            if spec.emit_range {
                let range_source = format!("{source}#OD_RANGE");
                emit(
                    &range_source,
                    &format!("{}_range_min", spec.metric),
                    spec.unit,
                    reading.range.map(|r| f64::from(r.min)),
                );
                emit(
                    &range_source,
                    &format!("{}_range_max", spec.metric),
                    spec.unit,
                    reading.range.map(|r| f64::from(r.max)),
                );
            }
        }
    }

    pub(super) fn state(&self, binding: &GpuBinding) -> IsgResult<AmdTuningState> {
        let [min, max] = self
            .clocks
            .map_err(|s| read_error("core clock endpoints", s))?;
        let voltage = self.offset.map_err(|s| read_error("voltage offset", s))?;
        let points = self
            .fan
            .as_deref()
            .map_err(|s| read_error("fan curve", *s))?;
        let fan_curve: [AmdFanAnchor; 5] = points.try_into().map_err(|_| {
            IsgError::unsupported("the driver does not expose a five-anchor fan curve")
        })?;
        let core = optional("core clock range", self.clock_range)?;
        let offset = optional("voltage offset range", self.offset_range)?;
        let temperature = optional("fan temperature range", self.temperature_range)?;
        let duty = optional("fan duty range", self.duty_range)?;
        for (field, value, reported) in [
            ("minimum core clock", min, core),
            ("maximum core clock", max, core),
            ("voltage offset", voltage, offset),
        ] {
            within(field, value, reported)?;
        }
        for point in &fan_curve {
            within("fan temperature", point.temperature_c, temperature)?;
            within("fan duty", i32::from(point.duty_percent), duty)?;
        }
        Ok(AmdTuningState {
            binding: binding.clone(),
            simulated: false,
            capabilities: AmdTuningCaps {
                core_min_mhz: core,
                core_max_mhz: core,
                voltage_offset_mv: offset,
                fan_temperature_c: temperature,
                fan_duty_percent: duty,
            },
            tuning: AmdTuning {
                core_min_mhz: min as u32,
                core_max_mhz: max as u32,
                voltage_offset_mv: voltage,
                fan_curve,
            },
        })
    }
}

fn read_error(field: &str, status: SampleStatus) -> IsgError {
    let kind = match status {
        SampleStatus::Unsupported => ErrorKind::Unsupported,
        SampleStatus::PermissionDenied => ErrorKind::Permission,
        SampleStatus::Timeout => ErrorKind::Timeout,
        _ => ErrorKind::Readback,
    };
    IsgError::new(kind, format!("cannot establish AMD {field}: {status:?}"))
}

fn optional(label: &str, value: Evidence<AmdRange>) -> IsgResult<Option<AmdRange>> {
    match value {
        Ok(range) => Ok(Some(range)),
        Err(SampleStatus::Unsupported) => Ok(None),
        Err(s) => Err(read_error(label, s)),
    }
}

fn within(field: &str, value: i32, range: Option<AmdRange>) -> IsgResult<()> {
    if range.is_some_and(|r| !(r.min..=r.max).contains(&value)) {
        return Err(IsgError::new(
            ErrorKind::Readback,
            format!("AMD {field} is outside the reported range"),
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use isg_protocol::GpuVendor;

    fn test_binding() -> GpuBinding {
        GpuBinding {
            bdf: "0000:05:00.0".parse().unwrap(),
            uuid: None,
            generation: 1,
            vendor: GpuVendor::Amd,
        }
    }

    fn collect_map(tuning: &PhysicalTuning) -> BTreeMap<String, (String, String, Evidence<f64>)> {
        let mut out = BTreeMap::new();
        tuning.readings(|source, metric, unit, result| {
            out.insert(
                metric.to_owned(),
                (source.to_owned(), unit.to_owned(), result),
            );
        });
        out
    }

    #[test]
    fn rdna4_offset_mclk_fan_temp_label_and_fan_ctrl_siblings_parse() {
        let pp = "OD_SCLK_OFFSET:\n0: +150MHz\nOD_MCLK:\n0: 97Mhz\n1: 1250MHz\nOD_VDDGFX_OFFSET:\n0: -45mv\nOD_RANGE:\nSCLK_OFFSET: -500 MHz 1000 MHz\nMCLK: 97Mhz 1500MHz\nVDDGFX_OFFSET: -200mV 0mV\n";
        let fan = "OD_FAN_CURVE:\n0: 30 °C 20 %\n1: 45°C 35%\n2: 60C 55%\n3: 75C 75%\n4: 90C 100%\nOD_RANGE:\nFAN_CURVE(temp): 25°C 100°C\nFAN_CURVE(fan speed): 15% 100%\n";
        let siblings = [
            Ok("FAN_ZERO_RPM_ENABLE:\n1\nOD_RANGE:\nZERO_RPM_ENABLE: 0 1\n"),
            Ok("FAN_ZERO_RPM_STOP_TEMPERATURE:\n50C\nOD_RANGE:\nZERO_RPM_STOP_TEMPERATURE: 40C 100C\n"),
            Ok("FAN_MINIMUM_PWM:\n20\nOD_RANGE:\nMINIMUM_PWM: 15 100\n"),
            Ok("FAN_TARGET_TEMPERATURE:\n85\nOD_RANGE:\nTARGET_TEMPERATURE: 60 105\n"),
            Ok("OD_ACOUSTIC_LIMIT:\n2800\nOD_RANGE:\nACOUSTIC_LIMIT: 500 3200\n"),
            Ok("OD_ACOUSTIC_TARGET:\n2100 RPM\nOD_RANGE:\nACOUSTIC_TARGET: 500 RPM 3200 RPM\n"),
        ];
        let parsed = PhysicalTuning::parse(Ok(pp), Ok(fan), siblings);
        // RDNA4 exposes OD_SCLK_OFFSET instead of absolute OD_SCLK -> full tuning state stays Unsupported.
        assert_eq!(
            parsed.state(&test_binding()).unwrap_err().kind,
            ErrorKind::Unsupported
        );
        let map = collect_map(&parsed);
        assert_eq!(
            map["configured_core_min_clock"].2,
            Err(SampleStatus::Unsupported)
        );
        assert_eq!(map["configured_core_clock_offset"].2, Ok(150.0));
        assert_eq!(map["core_clock_offset_range_min"].2, Ok(-500.0));
        assert_eq!(map["core_clock_offset_range_max"].2, Ok(1000.0));
        assert_eq!(map["configured_memory_min_clock"].2, Ok(97.0));
        assert_eq!(map["configured_memory_max_clock"].2, Ok(1250.0));
        assert_eq!(map["memory_clock_range_min"].2, Ok(97.0));
        assert_eq!(map["memory_clock_range_max"].2, Ok(1500.0));
        assert_eq!(map["configured_voltage_offset"].2, Ok(-45.0));
        assert_eq!(
            map["fan_temperature_range_min"].0,
            "gpu_od/fan_ctrl/fan_curve#OD_RANGE/FAN_CURVE(temp)"
        );
        assert_eq!(map["fan_temperature_range_min"].2, Ok(25.0));
        assert_eq!(map["fan_temperature_range_max"].2, Ok(100.0));
        assert_eq!(map["fan_zero_rpm_enable"].2, Ok(1.0));
        assert_eq!(map["fan_zero_rpm_stop_temperature"].2, Ok(50.0));
        assert_eq!(map["fan_zero_rpm_stop_temperature_range_min"].2, Ok(40.0));
        assert_eq!(map["fan_zero_rpm_stop_temperature_range_max"].2, Ok(100.0));
        assert_eq!(map["fan_minimum_pwm"].2, Ok(20.0));
        assert_eq!(map["fan_minimum_pwm_range_min"].2, Ok(15.0));
        assert_eq!(map["fan_target_temperature"].2, Ok(85.0));
        assert_eq!(map["acoustic_limit_rpm_threshold"].2, Ok(2800.0));
        assert_eq!(map["acoustic_target_rpm_threshold"].2, Ok(2100.0));
    }

    #[test]
    fn stock_rdna3_all_zero_fan_curve_and_malformed_edge_cases() {
        let pp = "OD_SCLK:\n0: 500Mhz\n1: 2500MHz\nOD_VDDGFX_OFFSET:\n+15mV\nOD_RANGE:\nSCLK: 500Mhz 3000MHz\nVDDGFX_OFFSET: -150mV 50mV\n";
        let stock_zero_fan = "OD_FAN_CURVE:\n0: 0C 0%\n1: 0C 0%\n2: 0C 0%\n3: 0C 0%\n4: 0C 0%\nOD_RANGE:\nFAN_CURVE(hotspot temp): 25C 100C\nFAN_CURVE(fan speed): 20% 100%\n";
        let siblings = [
            Ok("0\n"),
            Err(SampleStatus::Unsupported),
            Err(SampleStatus::PermissionDenied),
            Ok("invalid\n"),
            Ok("3000\n"),
            Ok("ACOUSTIC_TARGET:\n-10\n"),
        ];
        let parsed = PhysicalTuning::parse(Ok(pp), Ok(stock_zero_fan), siblings);
        assert_eq!(
            parsed.state(&test_binding()).unwrap_err().kind,
            ErrorKind::Readback
        );
        let map = collect_map(&parsed);
        assert_eq!(map["configured_core_min_clock"].2, Ok(500.0));
        assert_eq!(map["configured_core_max_clock"].2, Ok(2500.0));
        assert_eq!(map["configured_voltage_offset"].2, Ok(15.0));
        assert_eq!(
            map["fan_curve_point_count"].2,
            Err(SampleStatus::Unavailable)
        );
        assert!(!map.contains_key("configured_fan_temperature"));
        assert_eq!(map["fan_temperature_range_min"].2, Ok(25.0));
        assert_eq!(map["fan_duty_range_max"].2, Ok(100.0));
        assert_eq!(map["fan_zero_rpm_enable"].2, Ok(0.0));
        assert_eq!(
            map["fan_zero_rpm_stop_temperature"].2,
            Err(SampleStatus::Unsupported)
        );
        assert_eq!(
            map["fan_minimum_pwm"].2,
            Err(SampleStatus::PermissionDenied)
        );
        assert_eq!(
            map["fan_target_temperature"].2,
            Err(SampleStatus::Unavailable)
        );
        assert_eq!(map["acoustic_limit_rpm_threshold"].2, Ok(3000.0));
        assert_eq!(
            map["acoustic_target_rpm_threshold"].2,
            Err(SampleStatus::Unavailable)
        );

        // Edge cases: trailing tokens, inverted/negative SCLK, >32 fan points, >100% duty, duplicate/reversed OD_RANGE.
        let mut long_fan = String::from("OD_FAN_CURVE:\n");
        for i in 0..33 {
            long_fan.push_str(&format!("{i}: {}C {}%\n", 20 + i, 10 + i));
        }
        let bad_pp = "OD_SCLK:\n0: 2500Mhz\n1: 500Mhz\nOD_MCLK:\n0: -10Mhz\n1: 1000Mhz\nOD_VDDGFX_OFFSET:\n-25mV trailing\nOD_RANGE:\nSCLK: 3000Mhz 500Mhz\nMCLK: 100Mhz 200Mhz\nMCLK: 100Mhz 200Mhz\n";
        let dup_temp = "OD_FAN_CURVE:\n0: 30C 101%\nOD_RANGE:\nFAN_CURVE(temp): 20C 100C\nFAN_CURVE(hotspot temp): 20C 100C\n";
        let bad = PhysicalTuning::parse(
            Ok(bad_pp),
            Ok(&long_fan),
            [Err(SampleStatus::Unsupported); 6],
        );
        let bad_map = collect_map(&bad);
        assert_eq!(
            bad_map["configured_core_min_clock"].2,
            Err(SampleStatus::Unavailable)
        );
        assert_eq!(
            bad_map["configured_memory_min_clock"].2,
            Err(SampleStatus::Unavailable)
        );
        assert_eq!(
            bad_map["configured_voltage_offset"].2,
            Err(SampleStatus::Unavailable)
        );
        assert_eq!(
            bad_map["core_clock_range_min"].2,
            Err(SampleStatus::Unavailable)
        );
        assert_eq!(
            bad_map["memory_clock_range_min"].2,
            Err(SampleStatus::Unavailable)
        );
        assert_eq!(
            bad_map["fan_curve_point_count"].2,
            Err(SampleStatus::Unsupported)
        );

        let dup = PhysicalTuning::parse(
            Err(SampleStatus::Unsupported),
            Ok(dup_temp),
            [Err(SampleStatus::Unsupported); 6],
        );
        let dup_map = collect_map(&dup);
        assert_eq!(
            dup_map["fan_curve_point_count"].2,
            Err(SampleStatus::Unavailable)
        );
        assert_eq!(
            dup_map["fan_temperature_range_min"].2,
            Err(SampleStatus::Unavailable)
        );
    }
}
