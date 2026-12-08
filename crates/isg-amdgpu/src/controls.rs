use isg_protocol::v04::{AmdRange, AmdTuning, AmdTuningCaps};
use isg_protocol::{ErrorKind, IsgError, IsgResult};
use std::ops::RangeInclusive;

struct Limit {
    field: &'static str,
    min: i64,
    max: i64,
    grid: Option<(i64, i64)>,
}

impl Limit {
    fn from_cap(field: &'static str, range: Option<&AmdRange>) -> IsgResult<Self> {
        let range = range.ok_or_else(|| {
            IsgError::unsupported(format!("device does not report the AMD {field} range"))
        })?;
        let malformed = |reason: &str| {
            IsgError::new(
                ErrorKind::Readback,
                format!("reported AMD {field} range {reason}"),
            )
        };
        let min = i64::from(range.min);
        let max = i64::from(range.max);
        if min > max {
            return Err(malformed("has reversed bounds"));
        }
        let grid = match (range.step, range.step_origin) {
            (None, None) => None,
            (Some(0), _) => return Err(malformed("has a zero step")),
            (Some(step), Some(origin)) => {
                let origin = i64::from(origin);
                let step = i64::from(step);
                let first = min + (origin - min).rem_euclid(step);
                if first > max {
                    return Err(malformed("contains no value at the reported step"));
                }
                Some((origin, step))
            }
            _ => return Err(malformed("has incomplete step information")),
        };
        Ok(Self {
            field,
            min,
            max,
            grid,
        })
    }

    fn check(&self, value: i64) -> IsgResult<()> {
        if !(self.min..=self.max).contains(&value) {
            return Err(IsgError::invalid(format!(
                "AMD {} value {value} is outside {}..={}",
                self.field, self.min, self.max
            )));
        }
        if let Some((origin, step)) = self.grid {
            if (value - origin).rem_euclid(step) != 0 {
                return Err(IsgError::invalid(format!(
                    "AMD {} value {value} does not align with step {step} from {origin}",
                    self.field
                )));
            }
        }
        Ok(())
    }

    fn nearest<T>(&self, requested: T, domain: RangeInclusive<T>) -> IsgResult<T>
    where
        T: Copy + Into<i64> + TryFrom<i64>,
    {
        let min = self.min.max((*domain.start()).into());
        let max = self.max.min((*domain.end()).into());
        let no_value = || {
            IsgError::new(
                ErrorKind::Readback,
                format!(
                    "reported AMD {} range contains no representable setting",
                    self.field
                ),
            )
        };
        if min > max {
            return Err(no_value());
        }
        let value = requested.into();
        let effective = if let Some((origin, step)) = self.grid {
            // Work in i64: even a signed i32 endpoint and u32::MAX step fit.
            let first = min + (origin - min).rem_euclid(step);
            let last = max - (max - origin).rem_euclid(step);
            if first > last {
                return Err(no_value());
            }
            let bounded = value.clamp(first, last);
            let lower = bounded - (bounded - origin).rem_euclid(step);
            let upper = (lower + step).min(last);
            if bounded - lower <= upper - bounded {
                lower
            } else {
                upper
            }
        } else {
            value.clamp(min, max)
        };
        T::try_from(effective).map_err(|_| no_value())
    }
}

struct TuningLimits {
    core_min: Limit,
    core_max: Limit,
    voltage: Limit,
    temperature: Limit,
    duty: Limit,
}

impl TuningLimits {
    fn from_caps(caps: &AmdTuningCaps) -> IsgResult<Self> {
        Ok(Self {
            core_min: Limit::from_cap("core_min_mhz", caps.core_min_mhz.as_ref())?,
            core_max: Limit::from_cap("core_max_mhz", caps.core_max_mhz.as_ref())?,
            voltage: Limit::from_cap("voltage_offset_mv", caps.voltage_offset_mv.as_ref())?,
            temperature: Limit::from_cap("fan_temperature_c", caps.fan_temperature_c.as_ref())?,
            duty: Limit::from_cap("fan_duty_percent", caps.fan_duty_percent.as_ref())?,
        })
    }

    fn check(&self, tuning: &AmdTuning) -> IsgResult<()> {
        tuning.validate()?;
        self.core_min.check(i64::from(tuning.core_min_mhz))?;
        self.core_max.check(i64::from(tuning.core_max_mhz))?;
        self.voltage.check(i64::from(tuning.voltage_offset_mv))?;
        for anchor in &tuning.fan_curve {
            self.temperature.check(i64::from(anchor.temperature_c))?;
            self.duty.check(i64::from(anchor.duty_percent))?;
        }
        Ok(())
    }
}

/// Check a complete candidate against the ranges reported for the bound device.
pub fn validate_tuning(caps: &AmdTuningCaps, tuning: &AmdTuning) -> IsgResult<()> {
    TuningLimits::from_caps(caps)?.check(tuning)
}

/// Compute the complete effective candidate for an explicitly requested simulated clamp.
pub fn clamp_tuning(caps: &AmdTuningCaps, tuning: &AmdTuning) -> IsgResult<AmdTuning> {
    let limits = TuningLimits::from_caps(caps)?;
    tuning.validate_order()?;
    let mut result = tuning.clone();
    result.core_min_mhz = limits.core_min.nearest(tuning.core_min_mhz, 0..=u32::MAX)?;
    result.core_max_mhz = limits.core_max.nearest(tuning.core_max_mhz, 0..=u32::MAX)?;
    result.voltage_offset_mv = limits
        .voltage
        .nearest(tuning.voltage_offset_mv, i32::MIN..=i32::MAX)?;
    for point in &mut result.fan_curve {
        point.temperature_c = limits
            .temperature
            .nearest(point.temperature_c, i32::MIN..=i32::MAX)?;
        point.duty_percent = limits.duty.nearest(point.duty_percent, 0..=100)?;
    }
    limits.check(&result)?;
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;
    use isg_protocol::v04::AmdFanAnchor;

    fn range(min: i32, max: i32, step: Option<u32>, step_origin: Option<i32>) -> AmdRange {
        AmdRange {
            min,
            max,
            step,
            step_origin,
        }
    }

    fn caps() -> AmdTuningCaps {
        AmdTuningCaps {
            core_min_mhz: Some(range(500, 2000, None, None)),
            core_max_mhz: Some(range(1000, 3000, None, None)),
            voltage_offset_mv: Some(range(-91, 29, Some(10), Some(-1))),
            fan_temperature_c: Some(range(-10, 110, None, None)),
            fan_duty_percent: Some(range(0, 100, None, None)),
        }
    }

    fn tuning() -> AmdTuning {
        AmdTuning {
            core_min_mhz: 500,
            core_max_mhz: 3000,
            voltage_offset_mv: -91,
            fan_curve: [(-10, 0), (0, 15), (40, 55), (85, 55), (110, 100)].map(
                |(temperature_c, duty_percent)| AmdFanAnchor {
                    temperature_c,
                    duty_percent,
                },
            ),
        }
    }

    #[test]
    fn inclusive_ranges_allow_equal_core_clocks_and_fan_duty_plateaus() {
        let mut candidate = tuning();
        validate_tuning(&caps(), &candidate).unwrap();
        candidate.voltage_offset_mv = 29;
        candidate.core_min_mhz = 1531;
        candidate.core_max_mhz = 1531;
        validate_tuning(&caps(), &candidate).unwrap();
    }

    #[test]
    fn signed_steps_use_the_reported_origin_at_both_integer_extremes() {
        let mut caps = caps();
        caps.voltage_offset_mv = Some(range(i32::MIN, i32::MAX, Some(u32::MAX), Some(i32::MAX)));
        let mut candidate = tuning();
        for endpoint in [i32::MIN, i32::MAX] {
            candidate.voltage_offset_mv = endpoint;
            validate_tuning(&caps, &candidate).unwrap();
        }
        candidate.voltage_offset_mv = i32::MIN + 1;
        assert_eq!(
            validate_tuning(&caps, &candidate).unwrap_err().kind,
            ErrorKind::Invalid
        );
    }

    #[test]
    fn step_origin_can_be_outside_the_reported_range() {
        let mut caps = caps();
        caps.voltage_offset_mv = Some(range(-98, 2, Some(10), Some(19)));
        let mut candidate = tuning();
        validate_tuning(&caps, &candidate).unwrap();
        for offset in [-98, -90] {
            candidate.voltage_offset_mv = offset;
            assert_eq!(
                validate_tuning(&caps, &candidate).unwrap_err().kind,
                ErrorKind::Invalid
            );
        }
    }

    #[test]
    fn missing_ranges_are_unsupported_and_malformed_ranges_are_readback_errors() {
        let mut caps = caps();
        caps.voltage_offset_mv = None;
        assert_eq!(
            validate_tuning(&caps, &tuning()).unwrap_err().kind,
            ErrorKind::Unsupported
        );
        for malformed in [
            range(5, -5, None, None),
            range(-5, 5, Some(0), Some(0)),
            range(-5, 5, Some(2), None),
            range(-5, 5, None, Some(0)),
            range(7, 8, Some(10), Some(0)),
        ] {
            caps.voltage_offset_mv = Some(malformed);
            assert_eq!(
                validate_tuning(&caps, &tuning()).unwrap_err().kind,
                ErrorKind::Readback
            );
        }
    }

    #[test]
    fn core_limits_reject_inversion_and_large_unsigned_values() {
        for (min, max) in [(1001, 1000), (500, u32::MAX), (u32::MAX, 3000)] {
            let mut candidate = tuning();
            candidate.core_min_mhz = min;
            candidate.core_max_mhz = max;
            assert_eq!(
                validate_tuning(&caps(), &candidate).unwrap_err().kind,
                ErrorKind::Invalid
            );
        }
    }

    #[test]
    fn checks_the_last_anchor_and_preserves_curve_order() {
        let mut caps = caps();
        caps.fan_duty_percent = Some(range(0, 255, Some(5), Some(0)));
        for (temperature_c, duty_percent) in [
            (85, 100),
            (84, 100),
            (110, 50),
            (111, 100),
            (110, 99),
            (110, 105),
        ] {
            let mut candidate = tuning();
            candidate.fan_curve[4] = AmdFanAnchor {
                temperature_c,
                duty_percent,
            };
            assert_eq!(
                validate_tuning(&caps, &candidate).unwrap_err().kind,
                ErrorKind::Invalid
            );
        }
    }
}
