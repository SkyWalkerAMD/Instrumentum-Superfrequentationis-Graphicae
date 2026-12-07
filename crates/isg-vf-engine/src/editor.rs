use super::{check_point, frequency, point_at, trunc_i32, validate, MAX_POINTS};
use isg_protocol::{DragMode, IsgError, IsgResult, VfCurve, VfEdit, VfLock, VfPoint};
use std::ops::Range;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LookupMode {
    Linear,
    Step,
}

pub fn drag_mode(alt: bool, shift: bool, ctrl: bool) -> DragMode {
    if alt {
        DragMode::Relative
    } else if shift {
        DragMode::All
    } else if ctrl {
        DragMode::Tilt
    } else {
        DragMode::Assign
    }
}

pub fn prefill(point: &VfPoint) -> IsgResult<(String, String)> {
    check_point(point)?;
    Ok((
        format!("{:+}", trunc_i32(point.offset_mhz)?),
        trunc_i32(frequency(point))?.to_string(),
    ))
}

fn fraction(from: f64, to: f64, x: f64) -> f64 {
    if (to - from).is_finite() {
        (x - from) / (to - from)
    } else {
        (x * 0.5 - from * 0.5) / (to * 0.5 - from * 0.5)
    }
}

fn interpolate_value(from: f64, to: f64, t: f64) -> f64 {
    if t == 0.0 || from == to {
        from
    } else if t == 1.0 {
        to
    } else if from.is_sign_positive() == to.is_sign_positive() {
        from + (to - from) * t
    } else {
        (1.0 - t) * from + t * to
    }
}

pub fn lookup(curve: &VfCurve, mv: f64, mode: LookupMode) -> IsgResult<Option<f64>> {
    validate(curve)?;
    if !mv.is_finite() {
        return Err(IsgError::invalid("lookup voltage must be finite"));
    }
    let points = &curve.points;
    let end = points.partition_point(|p| p.mv <= mv);
    let Some(left) = end.checked_sub(1).map(|i| &points[i]) else {
        return Ok(points.first().map(frequency));
    };
    let Some(right) = points.get(end) else {
        return Ok(Some(frequency(left)));
    };
    if mode == LookupMode::Step || left.mv == mv {
        return Ok(Some(frequency(left)));
    }
    let t = fraction(left.mv, right.mv, mv);
    let base = interpolate_value(left.base_mhz, right.base_mhz, t);
    let offset = interpolate_value(left.offset_mhz, right.offset_mhz, t);
    let result = base + offset;
    if !result.is_finite() {
        return Err(IsgError::invalid(
            "interpolated frequency is not representable",
        ));
    }
    Ok(Some(result))
}

fn selected_points(points: &[VfPoint], selection: Option<[f64; 2]>) -> IsgResult<Range<usize>> {
    let Some([a, b]) = selection else {
        return Ok(0..points.len());
    };
    if !a.is_finite() || !b.is_finite() {
        return Err(IsgError::invalid("selection voltage must be finite"));
    }
    Ok(points.partition_point(|p| p.mv < a.min(b))..points.partition_point(|p| p.mv <= a.max(b)))
}

fn assignment(
    points: &[VfPoint],
    selection: Option<[f64; 2]>,
    index: usize,
) -> IsgResult<Range<usize>> {
    let range = selected_points(points, selection)?;
    Ok(if selection.is_some() && range.contains(&index) {
        range
    } else {
        index..index + 1
    })
}

fn frequency_bounds([lower, upper]: [f64; 2]) -> IsgResult<(f64, f64)> {
    if !lower.is_finite() || !upper.is_finite() || lower > upper {
        return Err(IsgError::invalid(
            "frequency bounds must be finite and ordered",
        ));
    }
    Ok((lower, upper))
}

fn fill_line(points: &mut [VfPoint], from: VfPoint, to: VfPoint) {
    for point in points {
        let t = fraction(from.mv, to.mv, point.mv);
        point.offset_mhz = interpolate_value(from.offset_mhz, to.offset_mhz, t);
    }
}

fn tilt(points: &mut [VfPoint], active: VfPoint, range: Range<usize>, offset: f64) {
    if range.is_empty() {
        return;
    }
    let left = points[range.start].mv;
    let right = points[range.end - 1].mv;
    let anchor_mv = if active.mv >= left.midpoint(right) {
        left
    } else {
        right
    };
    let anchor = points[points.partition_point(|p| p.mv <= anchor_mv) - 1];
    if anchor.mv == active.mv || left == right {
        for point in &mut points[range] {
            point.offset_mhz = anchor.offset_mhz;
        }
    } else {
        let target = VfPoint {
            offset_mhz: offset,
            ..active
        };
        fill_line(&mut points[range], anchor, target);
    }
}

/// RPC drag targets are already mapped to MHz. A caller with a horizontally
/// panned editor can supply its visible voltage interval to `edit_in_view`.
pub fn edit(curve: &mut VfCurve, operation: &VfEdit) -> IsgResult<()> {
    edit_in_view(curve, operation, None)
}

/// Mutations are atomic, including representational overflow after group edits.
/// The visible interval only determines a Ctrl-drag extent without a selection.
pub fn edit_in_view(
    curve: &mut VfCurve,
    operation: &VfEdit,
    view_mv: Option<[f64; 2]>,
) -> IsgResult<()> {
    validate(curve)?;
    let mut next = curve.clone();
    apply_edit(&mut next, operation, view_mv)?;
    validate(&next)?;
    *curve = next;
    Ok(())
}

fn apply_edit(curve: &mut VfCurve, operation: &VfEdit, view_mv: Option<[f64; 2]>) -> IsgResult<()> {
    match *operation {
        VfEdit::Add { point } => {
            if curve.points.len() == MAX_POINTS {
                return Err(IsgError::invalid("V/F curve is full"));
            }
            check_point(&point)?;
            let position = curve.points.partition_point(|p| p.mv <= point.mv);
            curve.points.insert(position, point);
            if let VfLock::Node { index } = &mut curve.lock {
                if *index >= position {
                    *index += 1;
                }
            }
        }
        VfEdit::Drag {
            index,
            target_mhz,
            selection_mv,
            bounds_mhz,
            mode,
        } => {
            let active = point_at(curve, index)?;
            let (lower, upper) = frequency_bounds(bounds_mhz)?;
            if !target_mhz.is_finite() {
                return Err(IsgError::invalid("drag target must be finite"));
            }
            let offset = target_mhz.clamp(lower, upper) - active.base_mhz;
            let selected = selected_points(&curve.points, selection_mv)?;
            match mode {
                DragMode::Assign => {
                    let range = assignment(&curve.points, selection_mv, index)?;
                    for point in &mut curve.points[range] {
                        point.offset_mhz = offset;
                    }
                }
                DragMode::Relative => {
                    let delta = offset - active.offset_mhz;
                    for point in &mut curve.points[selected] {
                        point.offset_mhz += delta;
                    }
                }
                DragMode::All => {
                    for point in &mut curve.points {
                        point.offset_mhz = offset;
                    }
                }
                DragMode::Tilt => {
                    let visible = selected_points(&curve.points, selection_mv.or(view_mv))?;
                    tilt(&mut curve.points, active, visible, offset);
                }
            }
        }
        VfEdit::Interpolate { from, to } => {
            let mut left = point_at(curve, from)?;
            let mut right = point_at(curve, to)?;
            if left.mv > right.mv {
                std::mem::swap(&mut left, &mut right);
            }
            if left.mv < right.mv {
                let range = selected_points(&curve.points, Some([left.mv, right.mv]))?;
                fill_line(&mut curve.points[range], left, right);
            }
        }
        VfEdit::Flatten {
            selection_mv,
            target_mhz,
        } => {
            if !target_mhz.is_finite() {
                return Err(IsgError::invalid("flatten target must be finite"));
            }
            let range = selected_points(&curve.points, Some(selection_mv))?;
            for point in &mut curve.points[range] {
                point.offset_mhz = target_mhz - point.base_mhz;
            }
        }
        VfEdit::Text {
            index,
            selection_mv,
            value_mhz,
            absolute,
            bounds_mhz,
        } => {
            point_at(curve, index)?;
            let range = assignment(&curve.points, selection_mv, index)?;
            let (lower, upper) = frequency_bounds(bounds_mhz)?;
            for point in &mut curve.points[range] {
                let entry = f64::from(value_mhz);
                let offset = if absolute {
                    entry - point.base_mhz.trunc()
                } else {
                    entry
                };
                point.offset_mhz = (point.base_mhz + offset).clamp(lower, upper) - point.base_mhz;
            }
        }
        VfEdit::Nudge {
            index,
            up,
            tens,
            selection_mv,
            bounds_mhz,
        } => {
            let active = point_at(curve, index)?;
            let current = frequency(&active).trunc();
            let target_mhz = match (tens, up) {
                (false, true) => current + 1.0,
                (false, false) => current - 1.0,
                (true, true) => ((current / 10.0).floor() + 1.0) * 10.0,
                (true, false) => ((current / 10.0).ceil() - 1.0) * 10.0,
            };
            apply_edit(
                curve,
                &VfEdit::Drag {
                    index,
                    target_mhz,
                    selection_mv,
                    bounds_mhz,
                    mode: DragMode::Assign,
                },
                view_mv,
            )?;
        }
        VfEdit::ToggleLock { index } => {
            curve.lock = match index {
                None => VfLock::None,
                Some(index) => {
                    let point = point_at(curve, index)?;
                    match curve.lock {
                        VfLock::None => VfLock::Node { index },
                        VfLock::Node { index: old } if old != index => VfLock::Node { index },
                        VfLock::Node { .. } => VfLock::Frequency {
                            mhz: trunc_i32(frequency(&point))?,
                        },
                        VfLock::Frequency { mhz } => {
                            let next = trunc_i32(frequency(&point))?;
                            if mhz == next {
                                VfLock::None
                            } else {
                                VfLock::Frequency { mhz: next }
                            }
                        }
                    }
                }
            };
        }
        VfEdit::Reset => {
            for point in &mut curve.points {
                point.offset_mhz = 0.0;
            }
            curve.lock = VfLock::None;
        }
    }
    Ok(())
}
