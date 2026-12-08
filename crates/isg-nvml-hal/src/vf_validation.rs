use isg_protocol::{ErrorKind, IsgError, IsgResult, VfCurve, VfLock};

const MAX_POINTS: usize = 256;

fn valid_target(base_mhz: f64, offset_mhz: f64) -> bool {
    let target_mhz = base_mhz + offset_mhz;
    target_mhz > 0.0 && target_mhz <= f64::from(i32::MAX)
}

fn check_curve(curve: &VfCurve, kind: ErrorKind) -> IsgResult<()> {
    if !(1..=MAX_POINTS).contains(&curve.points.len()) {
        return Err(IsgError::new(kind, "expected 1–256 V/F curve points"));
    }
    match curve.lock {
        VfLock::Node { index } if index >= curve.points.len() => {
            return Err(IsgError::new(kind, "V/F lock references a missing node"));
        }
        VfLock::Frequency { mhz } if mhz <= 0 => {
            return Err(IsgError::new(kind, "V/F lock frequency must be positive"));
        }
        _ => {}
    }
    for (index, point) in curve.points.iter().enumerate() {
        if !point.mv.is_finite() || point.mv <= 0.0 {
            return Err(IsgError::new(
                kind,
                format!("invalid V/F voltage at node {index}"),
            ));
        }
        if !point.base_mhz.is_finite() || point.base_mhz <= 0.0 {
            return Err(IsgError::new(
                kind,
                format!("invalid V/F base clock at node {index}"),
            ));
        }
        if !point.offset_mhz.is_finite() || !valid_target(point.base_mhz, point.offset_mhz) {
            return Err(IsgError::new(
                kind,
                format!("invalid V/F effective clock at node {index}"),
            ));
        }
    }
    Ok(())
}

/// Validate a device-sourced table before publishing or caching it.
pub fn validate_vf_observation(curve: &VfCurve) -> IsgResult<()> {
    check_curve(curve, ErrorKind::Readback)
}

/// Replace absolute per-node offsets in a fresh device table. Limits apply to
/// requested offsets. Other rows retain their original values and index order.
pub fn apply_vf_offsets(
    before: &VfCurve,
    offsets: &[(u16, i32)],
    min_mhz: i32,
    max_mhz: i32,
) -> IsgResult<VfCurve> {
    if !(1..=MAX_POINTS).contains(&offsets.len()) {
        return Err(IsgError::invalid("expected 1–256 V/F offset updates"));
    }
    if min_mhz > max_mhz {
        return Err(IsgError::new(
            ErrorKind::Readback,
            "inverted device V/F offset limits",
        ));
    }
    validate_vf_observation(before)?;
    let mut candidate = before.clone();
    let mut seen = [false; MAX_POINTS];
    for &(index, offset_mhz) in offsets {
        let index = usize::from(index);
        let point = candidate.points.get_mut(index).ok_or_else(|| {
            IsgError::invalid(format!("V/F node {index} is outside the device table"))
        })?;
        if seen[index] {
            return Err(IsgError::invalid(format!("duplicate V/F node {index}")));
        }
        seen[index] = true;
        if !(min_mhz..=max_mhz).contains(&offset_mhz) {
            return Err(IsgError::invalid(format!(
                "V/F offset at node {index} is outside the device limits"
            )));
        }
        let offset_mhz = f64::from(offset_mhz);
        if !valid_target(point.base_mhz, offset_mhz) {
            return Err(IsgError::invalid(format!(
                "V/F effective clock at node {index} is outside the positive signed MHz range"
            )));
        }
        point.offset_mhz = offset_mhz;
    }
    Ok(candidate)
}

/// Verify every indexed coordinate, offset and the lock against a fresh read
/// from the same device and clock domain. The caller owns that binding.
pub fn verify_vf_curve(expected: &VfCurve, observed: &VfCurve) -> IsgResult<()> {
    validate_vf_observation(observed)?;
    check_curve(expected, ErrorKind::Invalid)?;
    if expected.points.len() != observed.points.len() {
        return Err(IsgError::new(
            ErrorKind::Readback,
            "V/F readback point count differs",
        ));
    }
    if let Some(index) = expected
        .points
        .iter()
        .zip(&observed.points)
        .position(|(a, b)| a != b)
    {
        return Err(IsgError::new(
            ErrorKind::Readback,
            format!("V/F readback differs at node {index}"),
        ));
    }
    if expected.lock != observed.lock {
        return Err(IsgError::new(
            ErrorKind::Readback,
            "V/F readback lock differs",
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use isg_protocol::VfPoint;

    fn curve(count: usize) -> VfCurve {
        VfCurve {
            points: (0..count)
                .map(|index| VfPoint {
                    mv: 750.0 + index as f64,
                    base_mhz: 1200.0 + index as f64,
                    offset_mhz: 0.0,
                })
                .collect(),
            lock: VfLock::None,
        }
    }

    #[test]
    fn sparse_updates_preserve_untouched_offsets_axes_and_lock() {
        let mut before = curve(3);
        before.lock = VfLock::Node { index: 1 };
        before.points[0].offset_mhz = 6.0;
        before.points[1].offset_mhz = 73.25;
        let mut expected = before.clone();
        expected.points[0].offset_mhz = 40.0;
        expected.points[2].offset_mhz = -35.0;
        let candidate = apply_vf_offsets(&before, &[(2, -35), (0, 40)], -35, 40).unwrap();
        assert_eq!(candidate, expected);
        verify_vf_curve(&expected, &candidate).unwrap();
    }

    #[test]
    fn accepts_singleton_and_all_256_indices_in_arbitrary_request_order() {
        let single = curve(1);
        assert_eq!(apply_vf_offsets(&single, &[(0, 0)], 0, 0).unwrap(), single);
        let before = curve(256);
        let offsets: Vec<_> = (0..=255_u16)
            .rev()
            .map(|index| (index, i32::from(index) - 128))
            .collect();
        let changed = apply_vf_offsets(&before, &offsets, -128, 127).unwrap();
        for (index, row) in changed.points.iter().enumerate() {
            assert_eq!(row.offset_mhz, index as f64 - 128.0);
        }
    }

    #[test]
    fn rejects_empty_excessive_repeated_missing_and_out_of_range_requests() {
        let before = curve(2);
        for offsets in [
            vec![],
            vec![(0, 0); 257],
            vec![(0, -2), (0, 2)],
            vec![(0, 2), (2, 1)],
            vec![(u16::MAX, 0)],
            vec![(0, -3)],
            vec![(1, 3)],
        ] {
            assert_eq!(
                apply_vf_offsets(&before, &offsets, -2, 2).unwrap_err().kind,
                ErrorKind::Invalid
            );
        }
        assert_eq!(
            apply_vf_offsets(&before, &[(0, 0)], 1, -1)
                .unwrap_err()
                .kind,
            ErrorKind::Readback
        );
    }

    #[test]
    fn requested_target_must_fit_the_positive_clock_representation() {
        let mut before = curve(1);
        before.points[0].base_mhz = 1.0;
        for offset in [-2, -1, i32::MAX] {
            assert_eq!(
                apply_vf_offsets(&before, &[(0, offset)], i32::MIN, i32::MAX)
                    .unwrap_err()
                    .kind,
                ErrorKind::Invalid
            );
        }
        let top = i32::MAX - 1;
        assert!(apply_vf_offsets(&before, &[(0, top)], top, top).is_ok());
    }

    #[test]
    fn rejects_malformed_table_size_and_lock() {
        let mut bad_lock = curve(2);
        for lock in [
            VfLock::Node { index: 2 },
            VfLock::Frequency { mhz: 0 },
            VfLock::Frequency { mhz: -1 },
        ] {
            bad_lock.lock = lock;
            assert_eq!(
                apply_vf_offsets(&bad_lock, &[(0, 0)], -1, 1)
                    .unwrap_err()
                    .kind,
                ErrorKind::Readback
            );
            assert_eq!(
                verify_vf_curve(&bad_lock, &bad_lock).unwrap_err().kind,
                ErrorKind::Readback
            );
        }
        for malformed in [curve(0), curve(257)] {
            assert_eq!(
                apply_vf_offsets(&malformed, &[(0, 0)], -1, 1)
                    .unwrap_err()
                    .kind,
                ErrorKind::Readback
            );
            assert_eq!(
                verify_vf_curve(&curve(1), &malformed).unwrap_err().kind,
                ErrorKind::Readback
            );
        }
    }

    #[test]
    fn rejects_malformed_untouched_baselines_and_observations() {
        let expected = curve(2);
        let row = expected.points[1];
        for point in [
            VfPoint { mv: 0.0, ..row },
            VfPoint {
                mv: f64::INFINITY,
                ..row
            },
            VfPoint {
                base_mhz: -1.0,
                ..row
            },
            VfPoint {
                base_mhz: f64::NAN,
                ..row
            },
            VfPoint {
                offset_mhz: f64::NEG_INFINITY,
                ..row
            },
            VfPoint {
                offset_mhz: -row.base_mhz,
                ..row
            },
            VfPoint {
                base_mhz: f64::MAX,
                offset_mhz: f64::MAX,
                ..row
            },
        ] {
            let mut malformed = expected.clone();
            malformed.points[1] = point;
            assert_eq!(
                apply_vf_offsets(&malformed, &[(0, 1)], -1, 1)
                    .unwrap_err()
                    .kind,
                ErrorKind::Readback
            );
            assert_eq!(
                verify_vf_curve(&expected, &malformed).unwrap_err().kind,
                ErrorKind::Readback
            );
            assert_eq!(
                verify_vf_curve(&malformed, &expected).unwrap_err().kind,
                ErrorKind::Invalid
            );
        }
    }

    #[test]
    fn exact_readback_compares_row_order_axes_every_offset_and_lock() {
        let expected = curve(3);
        let mut reordered = expected.clone();
        reordered.points.swap(0, 1);
        let mut voltage = expected.clone();
        voltage.points[2].mv += 0.25;
        let mut base = expected.clone();
        base.points[2].base_mhz += 0.25;
        let mut offset = expected.clone();
        offset.points[2].offset_mhz += f64::EPSILON;
        let mut lock = expected.clone();
        lock.lock = VfLock::Frequency { mhz: 1300 };
        for different in [curve(2), reordered, voltage, base, offset, lock] {
            assert_eq!(
                verify_vf_curve(&expected, &different).unwrap_err().kind,
                ErrorKind::Readback
            );
        }
    }
}
