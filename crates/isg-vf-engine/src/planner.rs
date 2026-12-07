use super::{frequency, validate};
use isg_protocol::{
    ClockDomain, ClockRange, DeviceCaps, ErrorKind, IsgError, IsgResult, OffsetApi, OffsetCaps,
    Setting, VfCurve, VfLock, VfPlan, WriteSupport,
};
use std::{cmp::Ordering, ops::Range};

#[derive(Debug, Clone, PartialEq)]
pub struct ClockFit {
    pub offset_mhz: i32,
    pub predicted_mhz: Vec<f64>,
    /// Predicted minus desired, in the original voltage order.
    pub error_mhz: Vec<f64>,
    pub max_abs_error_mhz: f64,
    pub sum_squared_error_mhz2: f64,
    pub rms_error_mhz: f64,
}

#[derive(Clone, Copy)]
enum Offsets<'a> {
    List(&'a [i32]),
    Grid { first: i64, step: i64, count: u64 },
}

impl Offsets<'_> {
    fn for_device(caps: &OffsetCaps) -> IsgResult<Self> {
        let step = i64::from(caps.step_mhz.unwrap_or(1));
        if step == 0 || caps.min_mhz > caps.max_mhz {
            return Err(IsgError::invalid("invalid graphics offset range or step"));
        }
        // Signed offset levels are anchored at zero, including negative levels.
        let first = -(-i64::from(caps.min_mhz)).div_euclid(step) * step;
        let last = i64::from(caps.max_mhz).div_euclid(step) * step;
        if first > last {
            return Err(IsgError::unsupported(
                "no permitted offset level in the reported range",
            ));
        }
        Ok(Self::Grid {
            first,
            step,
            count: ((last - first) / step + 1) as u64,
        })
    }

    fn len(self) -> u64 {
        match self {
            Self::List(values) => values.len() as u64,
            Self::Grid { count, .. } => count,
        }
    }

    fn get(self, index: u64) -> i32 {
        match self {
            Self::List(values) => values[index as usize],
            Self::Grid { first, step, .. } => (first + index as i64 * step) as i32,
        }
    }
}

fn first_matching(range: Range<u64>, predicate: impl Fn(u64) -> bool) -> u64 {
    let (mut lo, mut hi) = (range.start, range.end);
    while lo < hi {
        let mid = lo + (hi - lo) / 2;
        if predicate(mid) {
            hi = mid;
        } else {
            lo = mid + 1;
        }
    }
    lo
}

#[derive(Clone, Copy)]
struct Score {
    worst: f64,
    squared: f64,
    offset: i32,
}

impl Score {
    fn cmp(&self, other: &Self) -> Ordering {
        self.worst
            .total_cmp(&other.worst)
            .then_with(|| self.squared.total_cmp(&other.squared))
            .then_with(|| self.offset.unsigned_abs().cmp(&other.offset.unsigned_abs()))
            .then_with(|| self.offset.cmp(&other.offset))
    }
}

fn prediction(base: f64, offset: i32, cap: Option<f64>) -> f64 {
    let shifted = base + f64::from(offset);
    cap.map_or(shifted, |upper| shifted.min(upper))
}

fn score(curve: &VfCurve, offset: i32, cap: Option<f64>) -> Score {
    let mut worst = 0.0_f64;
    let mut squared = 0.0;
    for point in &curve.points {
        let error = prediction(point.base_mhz, offset, cap) - frequency(point);
        worst = worst.max(error.abs());
        squared += error * error;
    }
    Score {
        worst,
        squared,
        offset,
    }
}

fn minimax_window(curve: &VfCurve, offsets: Offsets<'_>, cap: Option<f64>) -> Range<u64> {
    // Underprediction can only decrease with d, overprediction can only
    // increase. Their crossing gives the global minimax error, including flat
    // regions introduced by a cap or the precision of the input coordinates.
    let errors = |index| {
        let offset = offsets.get(index);
        curve
            .points
            .iter()
            .fold((0.0_f64, 0.0_f64), |(under, over), point| {
                let error = prediction(point.base_mhz, offset, cap) - frequency(point);
                (under.max(-error), over.max(error))
            })
    };
    let end = offsets.len();
    let crossing = first_matching(0..end, |i| {
        let (under, over) = errors(i);
        over >= under
    });
    let worst = |i| {
        let (under, over) = errors(i);
        under.max(over)
    };
    let limit = worst(crossing.saturating_sub(1)).min(worst(crossing.min(end - 1)));
    let first = first_matching(0..end, |i| errors(i).0 <= limit);
    let past_last = first_matching(first..end, |i| errors(i).1 > limit);
    first..past_last
}

fn fit(curve: &VfCurve, offsets: Offsets<'_>, cap: Option<f64>) -> IsgResult<ClockFit> {
    let feasible = minimax_window(curve, offsets, cap);
    let mut cuts = vec![feasible.start, feasible.end];
    if let Some(cap) = cap {
        cuts.extend(curve.points.iter().map(|p| {
            first_matching(feasible.clone(), |i| {
                p.base_mhz + f64::from(offsets.get(i)) >= cap
            })
        }));
        cuts.sort_unstable();
        cuts.dedup();
    }

    // Each point changes from linear to constant at most once. Within each
    // remaining interval, SSE and |offset| are convex in that priority order.
    // The sign tie-break makes the discrete minimum unique, even for a list
    // with gaps. Search indices, never enumerate the span of an i32 range.
    let mut best = None::<Score>;
    for bounds in cuts.windows(2) {
        let (mut lo, mut hi) = (bounds[0], bounds[1] - 1);
        while lo < hi {
            let mid = lo + (hi - lo) / 2;
            let left = score(curve, offsets.get(mid), cap);
            let right = score(curve, offsets.get(mid + 1), cap);
            if left.cmp(&right).is_gt() {
                lo = mid + 1;
            } else {
                hi = mid;
            }
        }
        let candidate = score(curve, offsets.get(lo), cap);
        if best.is_none_or(|old| candidate.cmp(&old).is_lt()) {
            best = Some(candidate);
        }
    }
    let best =
        best.ok_or_else(|| IsgError::invalid("at least one offset candidate is required"))?;
    if !best.squared.is_finite() {
        return Err(IsgError::invalid(
            "clock fit error exceeds the reportable numerical range",
        ));
    }
    let predicted_mhz: Vec<_> = curve
        .points
        .iter()
        .map(|p| prediction(p.base_mhz, best.offset, cap))
        .collect();
    let error_mhz = predicted_mhz
        .iter()
        .zip(&curve.points)
        .map(|(p, node)| p - frequency(node))
        .collect();
    Ok(ClockFit {
        offset_mhz: best.offset,
        predicted_mhz,
        error_mhz,
        max_abs_error_mhz: best.worst,
        sum_squared_error_mhz2: best.squared,
        rms_error_mhz: (best.squared / curve.points.len() as f64).sqrt(),
    })
}

fn validate_targets(curve: &VfCurve) -> IsgResult<()> {
    validate(curve)?;
    if curve.points.is_empty() {
        return Err(IsgError::invalid(
            "at least one V/F target point is required",
        ));
    }
    Ok(())
}

/// Fits an externally specified clock ceiling and an explicit set of possible
/// integer offsets, including lists with holes. Uses the same solver as RPC.
pub fn fit_fixed_cap(
    curve: &VfCurve,
    allowed_offsets_mhz: &[i32],
    cap_mhz: f64,
) -> IsgResult<ClockFit> {
    validate_targets(curve)?;
    if !cap_mhz.is_finite() || allowed_offsets_mhz.is_empty() {
        return Err(IsgError::invalid(
            "a finite cap and nonempty offset list are required",
        ));
    }
    let mut levels = allowed_offsets_mhz.to_vec();
    levels.sort_unstable();
    levels.dedup();
    fit(curve, Offsets::List(&levels), Some(cap_mhz))
}

fn graphics_offset(device: &DeviceCaps, pstate: u32) -> IsgResult<&OffsetCaps> {
    // Automatic requests have already been resolved to a concrete scope.
    // The legacy setter accepts only the domain-wide sentinel.
    let api = if pstate == u32::MAX {
        OffsetApi::LegacyVfOffset
    } else {
        OffsetApi::ClockOffsets
    };
    let mut matches = device
        .offsets
        .iter()
        .filter(|c| c.domain == ClockDomain::Graphics && c.pstate == pstate && c.api == api);
    let caps = matches.next().ok_or_else(|| {
        IsgError::unsupported("graphics offset unavailable in the requested scope")
    })?;
    if matches.next().is_some() {
        return Err(IsgError::invalid(
            "duplicate graphics offset capability in the requested scope",
        ));
    }
    match caps.write_support {
        WriteSupport::Verified | WriteSupport::Untested => Ok(caps),
        WriteSupport::Denied => Err(IsgError::new(
            ErrorKind::Permission,
            "graphics offset write denied",
        )),
        WriteSupport::ReadOnly | WriteSupport::Unsupported => Err(IsgError::unsupported(
            "graphics offset is not writable in the requested scope",
        )),
    }
}

/// A locked-clock range uses levels starting at its reported minimum. Ties
/// choose the lower clock. The maximum may lie between levels after reprobe.
fn clock_cap(range: &ClockRange, step: Option<u32>, target: f64) -> IsgResult<ClockRange> {
    let step = step.unwrap_or(1);
    if range.min_mhz > range.max_mhz || step == 0 {
        return Err(IsgError::invalid("invalid locked-clock range or step"));
    }
    let last = range.min_mhz + (range.max_mhz - range.min_mhz) / step * step;
    let target = target.clamp(f64::from(range.min_mhz), f64::from(last));
    let index = ((target - f64::from(range.min_mhz)) / f64::from(step)).floor() as u32;
    let lower = range.min_mhz + index * step;
    let upper = lower.saturating_add(step).min(last);
    let selected = if f64::from(upper) - target < target - f64::from(lower) {
        upper
    } else {
        lower
    };
    Ok(ClockRange {
        min_mhz: range.min_mhz,
        max_mhz: selected,
    })
}

fn select_fit(
    curve: &VfCurve,
    levels: Offsets<'_>,
    cap: Option<ClockRange>,
) -> IsgResult<(ClockFit, Option<ClockRange>)> {
    let Some(cap) = cap else {
        return Ok((fit(curve, levels, None)?, None));
    };
    let capped = fit(curve, levels, Some(f64::from(cap.max_mhz)));
    if !matches!(curve.lock, VfLock::None) {
        return Ok((capped?, Some(cap)));
    }
    match (capped, fit(curve, levels, None)) {
        (Ok(capped), Ok(open)) => {
            let error_order = capped
                .max_abs_error_mhz
                .total_cmp(&open.max_abs_error_mhz)
                .then_with(|| {
                    capped
                        .sum_squared_error_mhz2
                        .total_cmp(&open.sum_squared_error_mhz2)
                });
            if error_order.is_lt() {
                Ok((capped, Some(cap)))
            } else {
                Ok((open, None))
            }
        }
        (Ok(capped), Err(_)) => Ok((capped, Some(cap))),
        (Err(_), Ok(open)) => Ok((open, None)),
        (Err(error), Err(_)) => Err(error),
    }
}

/// Chooses the achievable offset for a fixed ceiling. The draft lock fixes
/// its target; otherwise the proposed ceiling is the highest desired clock.
/// An unrequested ceiling is omitted unless it improves pointwise fit.
pub fn approximate(curve: &VfCurve, device: &DeviceCaps, pstate: u32) -> IsgResult<VfPlan> {
    validate_targets(curve)?;
    let pstate = device.resolve_offset_pstate(ClockDomain::Graphics, pstate)?;
    let caps = graphics_offset(device, pstate)?;
    let levels = Offsets::for_device(caps)?;
    let mut limitations = vec![
        "Predictions use the supplied baseline and a domain offset; physical per-voltage clocks and voltage control are unavailable.".to_owned()
    ];
    if caps.api == OffsetApi::LegacyVfOffset {
        limitations.push(
            "Legacy offset affects the whole graphics domain across performance states.".into(),
        );
    }
    if caps.write_support == WriteSupport::Untested {
        limitations.push("Offset write has not been verified on this device and scope.".into());
    }
    limitations.push(match caps.step_mhz {
        Some(step) => format!("Reported graphics offset step: {step} MHz on a zero-based grid."),
        None => "Offset step unknown; planning at integer-MHz request resolution pending device readback.".into(),
    });
    let target = match curve.lock {
        VfLock::Node { index } => {
            limitations.push("Voltage-node lock remains offline; the selected node supplies a frequency ceiling only.".into());
            frequency(&curve.points[index])
        }
        VfLock::Frequency { mhz } => {
            limitations.push("The draft frequency lock supplies an upper clock bound; the model permits lower clocks.".into());
            f64::from(mhz)
        }
        VfLock::None => curve
            .points
            .iter()
            .map(frequency)
            .fold(f64::NEG_INFINITY, f64::max),
    };
    let candidate = match &device.locked_clocks {
        Some(range) => Some(clock_cap(range, device.locked_clock_step_mhz, target)?),
        None => {
            limitations
                .push("Locked-clock range unavailable; this plan uses an offset alone.".into());
            None
        }
    };
    let (fit, selected_cap) = select_fit(curve, levels, candidate)?;
    if let Some(cap) = &selected_cap {
        limitations.push(match device.locked_clock_step_mhz {
            None => "Locked-clock step unknown; the requested integer MHz ceiling may be rounded or refused.".into(),
            Some(step) => format!("Reported locked-clock step: {step} MHz from {} MHz.", cap.min_mhz),
        });
        if f64::from(cap.max_mhz) != target {
            limitations.push(format!(
                "Requested ceiling {target} MHz maps to {} MHz within the reported range.",
                cap.max_mhz
            ));
        }
        if !device.locked_clock_readback {
            limitations.push("Exact locked-clock policy readback is unavailable; driver acknowledgement and sampled clocks are distinct.".into());
        }
        if fit
            .predicted_mhz
            .iter()
            .any(|&mhz| mhz < f64::from(cap.min_mhz))
        {
            limitations.push("Some modeled points lie below the requested lock range; the upper-cap model does not predict the hardware floor.".into());
        }
    }
    Ok(plan(fit, selected_cap, caps, limitations))
}

fn plan(
    fit: ClockFit,
    cap: Option<ClockRange>,
    caps: &OffsetCaps,
    limitations: Vec<String>,
) -> VfPlan {
    let mut settings = vec![Setting::ClockOffset {
        domain: caps.domain,
        pstate: caps.pstate,
        mhz: fit.offset_mhz,
    }];
    if let Some(range) = &cap {
        settings.push(Setting::LockedClocks {
            range: Some(range.clone()),
        });
    }
    VfPlan {
        settings,
        offset_mhz: fit.offset_mhz,
        cap,
        max_abs_error_mhz: fit.max_abs_error_mhz,
        rms_error_mhz: fit.rms_error_mhz,
        point_count: fit.error_mhz.len(),
        approximate: true,
        offset_api: caps.api,
        pstate: caps.pstate,
        predicted_mhz: fit.predicted_mhz,
        error_mhz: fit.error_mhz,
        sum_squared_error_mhz2: fit.sum_squared_error_mhz2,
        limitations,
    }
}
