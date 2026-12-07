//! Offline V/F editing and bounded, capability-scoped clock planning.
//! Voltages are mV and clock values are MHz unless a device unit is named.

mod editor;
mod measured;
mod planner;

pub use editor::{drag_mode, edit, edit_in_view, lookup, prefill, LookupMode};
pub use measured::{
    decode_lock, decode_rows, encode_lock, encode_rows, EncodedOffsets, MeasuredLock, MeasuredPoint,
};
pub use planner::{approximate, fit_fixed_cap, ClockFit};

use isg_protocol::{IsgError, IsgResult, VfCurve, VfLock, VfPoint, MAX_FRAME};

pub const MAX_POINTS: usize = 256;

fn check_point(point: &VfPoint) -> IsgResult<()> {
    if !point.mv.is_finite()
        || !point.base_mhz.is_finite()
        || !point.offset_mhz.is_finite()
        || !frequency(point).is_finite()
    {
        return Err(IsgError::invalid(
            "V/F coordinates and effective frequency must be finite",
        ));
    }
    Ok(())
}

fn frequency(point: &VfPoint) -> f64 {
    point.base_mhz + point.offset_mhz
}

fn point_at(curve: &VfCurve, index: usize) -> IsgResult<VfPoint> {
    curve
        .points
        .get(index)
        .copied()
        .ok_or_else(|| IsgError::invalid("V/F point index out of bounds"))
}

fn trunc_i32(value: f64) -> IsgResult<i32> {
    let value = value.trunc();
    if !(f64::from(i32::MIN)..=f64::from(i32::MAX)).contains(&value) {
        return Err(IsgError::invalid(
            "V/F value exceeds the signed integer representation",
        ));
    }
    Ok(value as i32)
}

/// Stable order within equal voltages identifies the incoming and outgoing
/// sides of a discontinuity. Sorting a malformed imported curve would also
/// change its active node lock.
pub fn validate(curve: &VfCurve) -> IsgResult<()> {
    if curve.points.len() > MAX_POINTS {
        return Err(IsgError::invalid("V/F curve exceeds 256 points"));
    }
    for point in &curve.points {
        check_point(point)?;
    }
    if curve.points.windows(2).any(|pair| pair[0].mv > pair[1].mv) {
        return Err(IsgError::invalid("V/F points must be ordered by voltage"));
    }
    if let VfLock::Node { index } = curve.lock {
        point_at(curve, index)?;
    }
    Ok(())
}

/// Portable draft format shared with RPC. Round-trips the node order, f64
/// coordinates, and offline lock intent without applying any device settings.
pub fn export_json(curve: &VfCurve) -> IsgResult<Vec<u8>> {
    validate(curve)?;
    serde_json::to_vec(curve).map_err(|err| IsgError::invalid(err.to_string()))
}

pub fn import_json(bytes: &[u8]) -> IsgResult<VfCurve> {
    if bytes.len() > MAX_FRAME {
        return Err(IsgError::invalid(
            "V/F draft exceeds the protocol frame size",
        ));
    }
    let json =
        isg_protocol::parse_json(bytes, 8).map_err(|err| IsgError::invalid(err.to_string()))?;
    let curve: VfCurve =
        serde_json::from_value(json).map_err(|err| IsgError::invalid(err.to_string()))?;
    validate(&curve)?;
    Ok(curve)
}
