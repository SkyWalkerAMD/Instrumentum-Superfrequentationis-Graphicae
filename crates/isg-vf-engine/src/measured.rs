use super::{trunc_i32, validate, MAX_POINTS};
use isg_protocol::{IsgError, IsgResult, VfCurve, VfLock, VfPoint};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MeasuredPoint {
    pub voltage_uv: u32,
    pub clock_khz: u32,
    pub offset_khz: i32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EncodedOffsets {
    pub compare_mv: Vec<i32>,
    pub matched_rows: Vec<Option<usize>>,
    pub offset_khz: Vec<i32>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MeasuredLock {
    Unlocked,
    DeviceRow { index: usize },
    Clock { khz: u32 },
}

fn first_matching_voltage(
    mut voltages_uv: impl Iterator<Item = u32>,
    key_mv: i32,
) -> Option<usize> {
    voltages_uv.position(|uv| i64::from(uv / 1000) == i64::from(key_mv))
}

/// Converts a draft lock for a provider that actually exposes a measured V/F
/// table. None denotes a missing voltage match in the newly read table.
pub fn encode_lock(curve: &VfCurve, device_voltages_uv: &[u32]) -> IsgResult<Option<MeasuredLock>> {
    validate(curve)?;
    if device_voltages_uv.len() > MAX_POINTS {
        return Err(IsgError::invalid("device point table exceeds 256 rows"));
    }
    Ok(match curve.lock {
        VfLock::None => Some(MeasuredLock::Unlocked),
        VfLock::Node { index } => {
            let key = trunc_i32(curve.points[index].mv)?;
            first_matching_voltage(device_voltages_uv.iter().copied(), key)
                .map(|index| MeasuredLock::DeviceRow { index })
        }
        VfLock::Frequency { mhz } => {
            let khz = u32::try_from(mhz)
                .ok()
                .and_then(|v| v.checked_mul(1000))
                .ok_or_else(|| {
                    IsgError::invalid("frequency lock exceeds the device kHz representation")
                })?;
            Some(MeasuredLock::Clock { khz })
        }
    })
}

/// A valid measured-table row takes precedence over a simultaneous clock
/// readback. Row indices refer to the same fresh table supplied to decode_rows.
pub fn decode_lock(
    curve: &VfCurve,
    node_row: Option<usize>,
    clock_khz: Option<u32>,
) -> IsgResult<VfLock> {
    validate(curve)?;
    Ok(
        if let Some(index) = node_row.filter(|&i| i < curve.points.len()) {
            VfLock::Node { index }
        } else if let Some(khz) = clock_khz {
            VfLock::Frequency {
                mhz: (khz / 1000) as i32,
            }
        } else {
            VfLock::None
        },
    )
}

fn check_units(multiplier: f64, rows: usize) -> IsgResult<()> {
    if !multiplier.is_finite() || multiplier <= 0.0 || !(1000.0 * multiplier).is_finite() {
        return Err(IsgError::invalid(
            "clock multiplier must be positive and representable",
        ));
    }
    if rows > MAX_POINTS {
        return Err(IsgError::invalid("device point table exceeds 256 rows"));
    }
    Ok(())
}

/// Input is the effective device clock, including its signed offset.
pub fn decode_rows(rows: &[MeasuredPoint], multiplier: f64) -> IsgResult<VfCurve> {
    check_units(multiplier, rows.len())?;
    let divisor = 1000.0 * multiplier;
    let points = rows
        .iter()
        .map(|row| VfPoint {
            mv: f64::from(row.voltage_uv) / 1000.0,
            base_mhz: (f64::from(row.clock_khz) - f64::from(row.offset_khz)) / divisor,
            offset_mhz: f64::from(row.offset_khz) / divisor,
        })
        .collect();
    let curve = VfCurve {
        points,
        ..Default::default()
    };
    validate(&curve)?;
    Ok(curve)
}

/// Re-align editor (mV, MHz) entries to a freshly read (µV, offset kHz)
/// table. Looking up the first row preserves the device's index ordering.
pub fn encode_rows(
    device_rows: &[(u32, i32)],
    edits: &[(f64, f64)],
    multiplier: f64,
) -> IsgResult<EncodedOffsets> {
    check_units(multiplier, device_rows.len())?;
    if edits.len() > MAX_POINTS {
        return Err(IsgError::invalid("too many voltage edits"));
    }
    let mut result = EncodedOffsets {
        compare_mv: Vec::with_capacity(edits.len()),
        matched_rows: Vec::with_capacity(edits.len()),
        offset_khz: device_rows.iter().map(|&(_, khz)| khz).collect(),
    };
    for &(mv, offset) in edits {
        let key = trunc_i32(mv)?;
        if !offset.is_finite() {
            return Err(IsgError::invalid("device offset must be finite"));
        }
        let row = first_matching_voltage(device_rows.iter().map(|&(uv, _)| uv), key);
        result.compare_mv.push(key);
        result.matched_rows.push(row);
        if let Some(index) = row {
            result.offset_khz[index] = trunc_i32(multiplier * offset * 1000.0)?;
        }
    }
    Ok(result)
}
