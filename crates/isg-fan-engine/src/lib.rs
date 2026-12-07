//! Software fan curves. Each emitted request updates the control history even
//! when the driver subsequently rejects it. Hardware ownership uses a separate
//! journal and fresh mode/target readbacks (see [`prepare_fan_write`]).

mod ownership;

use isg_protocol::{ErrorKind, FanCaps, FanMode, FanPolicy, IsgError, IsgResult, Setting};
use std::collections::BTreeSet;

pub use ownership::{confirm_fan_write, fan_release_action, prepare_fan_write, FanRelease};

pub const DEFAULT_INTERVAL_MS: u64 = 5_000;
const NS_PER_MS: u64 = 1_000_000;

#[derive(Debug, Clone, Default)]
struct RefreshClock {
    last_tick_ns: Option<u64>,
    last_call_ns: Option<u64>,
    force_pending: bool,
}

impl RefreshClock {
    fn poll(&mut self, now_ns: u64, interval_ms: u64, force: bool) -> IsgResult<Option<bool>> {
        if self.last_call_ns.is_some_and(|last| now_ns < last) {
            return Err(IsgError::new(ErrorKind::Stale, "fan clock moved backwards"));
        }
        self.last_call_ns = Some(now_ns);
        self.force_pending |= force;
        if self
            .last_tick_ns
            .is_some_and(|last| now_ns - last < interval_ms * NS_PER_MS)
        {
            return Ok(None);
        }
        self.last_tick_ns = Some(now_ns);
        Ok(Some(std::mem::take(&mut self.force_pending)))
    }
}

fn validate_temperature(temp_c: f64) -> IsgResult<()> {
    if temp_c.is_finite() {
        Ok(())
    } else {
        Err(IsgError::invalid("fan temperature must be finite"))
    }
}

/// One software fan channel. Installing a new controller clears both latches
/// and makes the first tick immediately due.
#[derive(Debug, Clone)]
pub struct FanController {
    policy: FanPolicy,
    caps: FanCaps,
    last_percent: Option<u8>,
    latched_temp_c: f64,
    clock: RefreshClock,
}

impl FanController {
    pub fn new(mut policy: FanPolicy, caps: FanCaps) -> IsgResult<Self> {
        if !(100..=60_000).contains(&policy.interval_ms) {
            return Err(IsgError::invalid("fan interval must be 100–60000 ms"));
        }
        if !(0.0..=15.0).contains(&policy.hysteresis_c) {
            return Err(IsgError::invalid("fan hysteresis must be 0–15 °C"));
        }
        if policy.nodes.len() > 8 {
            return Err(IsgError::invalid(
                "a fan curve supports at most eight nodes",
            ));
        }
        for node in &policy.nodes {
            validate_temperature(node.temp_c)?;
            if !(0.0..=100.0).contains(&node.percent) {
                return Err(IsgError::invalid("fan target must be 0–100 percent"));
            }
        }
        // Stable sorting preserves insertion order within each duplicate group.
        policy
            .nodes
            .sort_by(|a, b| a.temp_c.partial_cmp(&b.temp_c).unwrap());
        if policy.nodes.windows(2).any(|w| w[0].percent > w[1].percent) {
            return Err(IsgError::invalid("fan targets must be nondecreasing"));
        }
        if caps.min_percent > 100
            || caps.max_percent > 100
            || (caps.max_percent != 0 && caps.min_percent > caps.max_percent)
        {
            return Err(IsgError::invalid("invalid fan target limits"));
        }
        if !policy.nodes.is_empty() && !(caps.manual && caps.restore_auto) {
            return Err(IsgError::unsupported(
                "software control requires manual and restore-auto support",
            ));
        }
        Ok(Self {
            policy,
            caps,
            last_percent: None,
            latched_temp_c: 0.0,
            clock: RefreshClock::default(),
        })
    }

    /// Evaluate the continuous curve without advancing the timer or the latch.
    pub fn raw_percent(&self, temp_c: f64) -> IsgResult<Option<f64>> {
        validate_temperature(temp_c)?;
        Ok(self.curve_value(temp_c))
    }

    fn curve_value(&self, temp_c: f64) -> Option<f64> {
        let nodes = &self.policy.nodes;
        let first = nodes.first()?;
        let right_index = nodes.partition_point(|point| point.temp_c <= temp_c);
        if right_index == 0 {
            return Some(first.percent);
        }
        let left = nodes[right_index - 1];
        let Some(right) = nodes.get(right_index) else {
            return Some(left.percent);
        };
        if self.policy.mode == FanMode::Step || temp_c == left.temp_c {
            return Some(left.percent);
        }
        let mut span = right.temp_c - left.temp_c;
        let mut offset = temp_c - left.temp_c;
        // Opposite finite endpoints can be more than f64::MAX apart.
        if !span.is_finite() {
            span = right.temp_c * 0.5 - left.temp_c * 0.5;
            offset = temp_c * 0.5 - left.temp_c * 0.5;
        }
        let rise = right.percent - left.percent;
        let numerator = offset * rise;
        let delta = if numerator.is_finite() {
            numerator / span
        } else {
            (offset / span) * rise
        };
        Some(left.percent + delta)
    }

    /// Last requested, limited target and temperature. The temperature starts at
    /// zero when the curve is installed. Device mode and RPM are sampled separately.
    pub fn request_cache(&self) -> (Option<u8>, f64) {
        (self.last_percent, self.latched_temp_c)
    }

    /// Poll at CLOCK_BOOTTIME nanoseconds. A one-shot force supplied between
    /// periods is consumed by the next due tick. Missed periods coalesce.
    pub fn tick(&mut self, temp_c: f64, now_ns: u64, force: bool) -> IsgResult<Option<Setting>> {
        validate_temperature(temp_c)?;
        let Some(force) = self.clock.poll(now_ns, self.policy.interval_ms, force)? else {
            return Ok(None);
        };
        Ok(self.decide(temp_c, force, self.caps.min_percent, self.caps.max_percent))
    }

    fn decide(&mut self, temp_c: f64, force: bool, lower: u8, upper: u8) -> Option<Setting> {
        let raw = self.curve_value(temp_c)?.trunc() as u8;
        let mut target = raw.max(lower);
        if upper != 0 {
            target = target.min(upper);
        }
        if !(force || self.policy.force_refresh) {
            if self.last_percent == Some(target) {
                return None;
            }
            if self.last_percent.is_some()
                && temp_c < self.latched_temp_c
                && self.latched_temp_c - temp_c <= self.policy.hysteresis_c
            {
                return None;
            }
        }
        self.last_percent = Some(target);
        self.latched_temp_c = temp_c;
        Some(Setting::Fan {
            index: self.caps.index,
            percent: if self.policy.zero_auto && raw == 0 {
                None
            } else {
                Some(target)
            },
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FanControlMode {
    Independent,
    Synchronized,
}

/// One requested operation. Broadcast recipients still have independent
/// hardware ownership, write acknowledgements and readbacks.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FanDispatch {
    pub indices: Vec<u32>,
    pub percent: Option<u8>,
}

impl FanDispatch {
    pub fn settings(&self) -> impl Iterator<Item = Setting> + '_ {
        self.indices.iter().map(|&index| Setting::Fan {
            index,
            percent: self.percent,
        })
    }
}

/// GPU-wide refresh. All channels use the leader's software limits and one
/// timer. The HAL validates actual limits for each addressed hardware channel.
#[derive(Debug, Clone)]
pub struct FanGroup {
    mode: FanControlMode,
    channels: Vec<(bool, FanController)>,
}

impl FanGroup {
    pub fn new(mode: FanControlMode, channels: Vec<(bool, FanController)>) -> IsgResult<Self> {
        let Some((_, leader)) = channels.first() else {
            return Err(IsgError::invalid("a fan group needs a leading channel"));
        };
        let mut indices = BTreeSet::new();
        for (_, controller) in &channels {
            if !indices.insert(controller.caps.index) {
                return Err(IsgError::invalid("duplicate fan index"));
            }
            if controller.policy.interval_ms != leader.policy.interval_ms {
                return Err(IsgError::invalid(
                    "grouped fans must use one refresh interval",
                ));
            }
        }
        Ok(Self { mode, channels })
    }

    /// Take one GPU temperature sample and return the ordered hardware requests.
    pub fn tick(&mut self, temp_c: f64, now_ns: u64, force: bool) -> IsgResult<Vec<FanDispatch>> {
        validate_temperature(temp_c)?;
        let (leader_enabled, leader) = &mut self.channels[0];
        let Some(force) = leader
            .clock
            .poll(now_ns, leader.policy.interval_ms, force)?
        else {
            return Ok(Vec::new());
        };
        let (lower, upper) = (leader.caps.min_percent, leader.caps.max_percent);
        if self.mode == FanControlMode::Synchronized {
            if *leader_enabled {
                if let Some(Setting::Fan { percent, .. }) =
                    leader.decide(temp_c, force, lower, upper)
                {
                    let indices = self.channels.iter().map(|(_, ch)| ch.caps.index).collect();
                    return Ok(vec![FanDispatch { indices, percent }]);
                }
            }
            return Ok(Vec::new());
        }
        let mut requests = Vec::new();
        for (enabled, ch) in &mut self.channels {
            if *enabled {
                if let Some(Setting::Fan { index, percent }) =
                    ch.decide(temp_c, force, lower, upper)
                {
                    requests.push(FanDispatch {
                        indices: vec![index],
                        percent,
                    });
                }
            }
        }
        Ok(requests)
    }

    pub fn request_caches(&self) -> impl Iterator<Item = (Option<u8>, f64)> + '_ {
        let count = match self.mode {
            FanControlMode::Synchronized => 1,
            FanControlMode::Independent => self.channels.len(),
        };
        self.channels[..count]
            .iter()
            .map(|(_, channel)| channel.request_cache())
    }
}

#[cfg(test)]
mod golden;
#[cfg(test)]
mod tests;
