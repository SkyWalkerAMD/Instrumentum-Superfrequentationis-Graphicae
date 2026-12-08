//! Read-only interpretation of explicitly labeled amdgpu OverDrive attributes.
use crate::{sensors::status, sysfs::Dir};
use isg_protocol::{
    AmdFanAnchor, AmdRange, AmdTuning, AmdTuningCaps, AmdTuningState, ErrorKind, GpuBinding,
    IsgError, IsgResult, SampleStatus,
};
use std::{collections::BTreeMap, ffi::OsStr};

type Evidence<T> = Result<T, SampleStatus>;
const PP: &str = "pp_od_clk_voltage";
const FAN: &str = "gpu_od/fan_ctrl/fan_curve";
const MHZ: &[&str] = &["MHz", "Mhz"];
const MV: &[&str] = &["mV", "mv"];
const CELSIUS: &[&str] = &["C", "°C"];
const DUTY: &[&str] = &["%"];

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

    fn rows(&self, name: &str) -> Evidence<&[&'a str]> {
        match self.0.get(name) {
            None => Err(SampleStatus::Unsupported),
            Some(Some(rows)) if !rows.is_empty() => Ok(rows),
            _ => Err(SampleStatus::Unavailable),
        }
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
        input = spellings
            .iter()
            .find_map(|unit| with_unit.strip_prefix(unit))
            .ok_or(SampleStatus::Unavailable)?;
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

fn offset(rows: &[&str]) -> Evidence<i32> {
    let [line] = rows else {
        return Err(SampleStatus::Unavailable);
    };
    let value = if line.contains(':') {
        indexed(line, 0)?
    } else {
        line
    };
    let [offset] = quantities(value, [MV])?;
    Ok(offset)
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

fn range(
    source: &Evidence<Sections<'_>>,
    name: &str,
    unit: &[&str],
    limits: std::ops::RangeInclusive<i32>,
) -> Evidence<AmdRange> {
    let rows = section(source, "OD_RANGE")?;
    let mut matches = rows.iter().filter_map(|line| {
        let (label, values) = line.split_once(':')?;
        (label.trim() == name).then_some(values)
    });
    let values = matches.next().ok_or(SampleStatus::Unsupported)?;
    if matches.next().is_some() {
        return Err(SampleStatus::Unavailable);
    }
    let [min, max] = quantities(values, [unit, unit])?;
    if min > max || !limits.contains(&min) || !limits.contains(&max) {
        return Err(SampleStatus::Unavailable);
    }
    Ok(AmdRange {
        min,
        max,
        step: None,
        step_origin: None,
    })
}

#[derive(PartialEq, Eq)]
pub(super) struct PhysicalTuning {
    clocks: Evidence<[i32; 2]>,
    offset: Evidence<i32>,
    fan: Evidence<Vec<AmdFanAnchor>>,
    clock_range: Evidence<AmdRange>,
    offset_range: Evidence<AmdRange>,
    temperature_range: Evidence<AmdRange>,
    duty_range: Evidence<AmdRange>,
}

impl PhysicalTuning {
    pub(super) fn read(device: &Dir) -> Self {
        let pp_text = device.text(PP).map_err(status);
        let fan_text = device
            .child(OsStr::new("gpu_od"))
            .and_then(|d| d.child(OsStr::new("fan_ctrl")))
            .and_then(|d| d.text("fan_curve"))
            .map_err(status);
        let pp = pp_text.as_deref().map(Sections::parse).map_err(|e| *e);
        let fan = fan_text.as_deref().map(Sections::parse).map_err(|e| *e);
        Self {
            clocks: section(&pp, "OD_SCLK").and_then(clocks),
            offset: section(&pp, "OD_VDDGFX_OFFSET").and_then(offset),
            fan: section(&fan, "OD_FAN_CURVE").and_then(fan_points),
            clock_range: range(&pp, "SCLK", MHZ, 0..=i32::MAX),
            offset_range: range(&pp, "VDDGFX_OFFSET", MV, i32::MIN..=i32::MAX),
            temperature_range: range(
                &fan,
                "FAN_CURVE(hotspot temp)",
                CELSIUS,
                i32::MIN..=i32::MAX,
            ),
            duty_range: range(&fan, "FAN_CURVE(fan speed)", DUTY, 0..=100),
        }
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
            "pp_od_clk_voltage#OD_VDDGFX_OFFSET",
            "configured_voltage_offset",
            "mV",
            self.offset.map(f64::from),
        );
        for (source, metric, unit, result) in [
            (
                "pp_od_clk_voltage#OD_RANGE/SCLK",
                "core_clock_range",
                "MHz",
                self.clock_range,
            ),
            (
                "pp_od_clk_voltage#OD_RANGE/VDDGFX_OFFSET",
                "voltage_offset_range",
                "mV",
                self.offset_range,
            ),
            (
                "gpu_od/fan_ctrl/fan_curve#OD_RANGE/FAN_CURVE(hotspot temp)",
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
