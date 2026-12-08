use crate::ScanBaseline;
use isg_protocol::{IsgError, IsgResult, ScanAnchor, VfCurve, VfLock, VfPoint};

pub(crate) fn clock_mhz(point: &VfPoint, offset: f64) -> Option<i32> {
    let clock = point.base_mhz + offset;
    (0.0..=f64::from(i32::MAX))
        .contains(&clock)
        .then(|| clock.trunc() as i32)
}

pub(crate) fn anchor_indices(baseline: &ScanBaseline) -> IsgResult<[usize; 4]> {
    let points = &baseline.curve.points;
    if points.len() > 256
        || points.iter().any(|p| {
            !(0.0 < p.mv && p.mv <= f64::from(u32::MAX))
                || clock_mhz(p, 0.0).is_none()
                || clock_mhz(p, p.offset_mhz).is_none()
        })
        || points.windows(2).any(|p| p[0].mv >= p[1].mv)
    {
        return Err(IsgError::invalid("invalid_curve"));
    }
    match baseline.curve.lock {
        VfLock::Node { index } if index >= points.len() => {
            return Err(IsgError::invalid("invalid_lock"));
        }
        VfLock::Frequency { mhz } if mhz < 0 => return Err(IsgError::invalid("invalid_lock")),
        _ => {}
    }
    let ceiling = points
        .get(baseline.upper_lock_index)
        .ok_or_else(|| IsgError::invalid("invalid_lock_range"))?
        .mv
        - 30.0;
    let low = baseline
        .base_index
        .checked_add(2)
        .ok_or_else(|| IsgError::invalid("invalid_anchor_span"))?;
    let high = (low..=baseline.upper_lock_index)
        .rev()
        .find(|&i| points[i].mv <= ceiling)
        .ok_or_else(|| IsgError::invalid("invalid_anchor_span"))?;
    let stride = (high - low) / 3;
    if stride == 0 {
        return Err(IsgError::invalid("invalid_anchor_span"));
    }
    Ok([low, low + stride, low + 2 * stride, high])
}

pub(crate) fn zero_readback_matches(before: &ScanBaseline, read: &ScanBaseline) -> bool {
    before.curve.points.len() == read.curve.points.len()
        && before
            .curve
            .points
            .iter()
            .zip(&read.curve.points)
            .all(|(a, b)| a.mv == b.mv && a.base_mhz == b.base_mhz && b.offset_mhz == 0.0)
}

fn exact_uv(mv: f64) -> Option<i64> {
    let uv = (mv * 1000.0).round() as i64;
    (uv as f64 / 1000.0 == mv).then_some(uv)
}

fn offset_between(mv: f64, lo: f64, hi: f64, first: i32, last: i32) -> f64 {
    if first == last {
        return f64::from(first);
    }
    // Device tables express voltages in µV. Interpolate those values exactly:
    // a binary approximation just below an integer would otherwise lose 1 MHz.
    if let (Some(v), Some(a), Some(b)) = (exact_uv(mv), exact_uv(lo), exact_uv(hi)) {
        let weighted = i128::from(first) * i128::from(b - v) + i128::from(last) * i128::from(v - a);
        return (weighted / i128::from(b - a)) as f64;
    }
    let fraction = (mv - lo) / (hi - lo);
    fraction
        .mul_add(f64::from(last) - f64::from(first), f64::from(first))
        .trunc()
}

pub(crate) fn interpolate(
    baseline: &ScanBaseline,
    indices: [usize; 4],
    anchors: &[ScanAnchor],
) -> Result<VfCurve, &'static str> {
    let mut curve = baseline.curve.clone();
    curve.lock = VfLock::None;
    let points = &baseline.curve.points;
    for (i, point) in curve.points.iter_mut().enumerate() {
        let after = indices.partition_point(|&index| index < i);
        point.offset_mhz = match after {
            0 => f64::from(anchors[0].offset_mhz),
            4 => f64::from(anchors[3].offset_mhz),
            right if indices[right] == i => f64::from(anchors[right].offset_mhz),
            right => {
                let left = right - 1;
                offset_between(
                    point.mv,
                    points[indices[left]].mv,
                    points[indices[right]].mv,
                    anchors[left].offset_mhz,
                    anchors[right].offset_mhz,
                )
            }
        };
        if clock_mhz(point, point.offset_mhz).is_none() {
            return Err("clock_out_of_range");
        }
    }
    Ok(curve)
}
