//! Per-connector PSU protection. The caller binds the connector to a physical GPU
//! and serializes the power-limit read, decision, write and configuration readback.
//!
//! ISG requires six fresh pins for software decisions. An optional mean uses
//! distinct observations in the four available slots. A positive `recovery_ms`
//! requires a continuous normal interval before rearming a completed episode.
//! Loss of valid input interrupts the episode and retains its protective ceiling.
//! The golden tests separately model the observed plugin's partial-pin and HID
//! cache rules and its host's timer and absolute/relative percentage requests.

mod watchdog;

pub use watchdog::{watchdog_action, WatchdogAction, WatchdogEvent, WithdrawReason};

use isg_protocol::{
    AlarmSource, ErrorKind, IsgError, IsgResult, PowerCaps, PsuFrame, SafeguardPolicy,
};
use serde::Serialize;

const NS_PER_MS: u64 = 1_000_000;

fn milliseconds(value: u64) -> IsgResult<u64> {
    value
        .checked_mul(NS_PER_MS)
        .ok_or_else(|| IsgError::invalid("duration exceeds the nanosecond time range"))
}

fn fresh(collected: u64, now: u64, ttl: u64) -> bool {
    now.checked_sub(collected).is_some_and(|age| age < ttl)
}

/// An independent input stream retains its last sample for diagnostics. A failed
/// read invalidates it immediately. Only a newer collection can clear that failure.
#[derive(Debug, Default)]
struct Stream<T> {
    sample: Option<(u64, T)>,
    watermark: Option<u64>,
    invalidated: bool,
}

impl<T: PartialEq> Stream<T> {
    fn update(&mut self, at: Option<u64>, value: Option<T>, stale: bool, now: u64) {
        let Some(at) = at.filter(|t| *t <= now) else {
            self.invalidated = true;
            return;
        };
        if self.watermark.is_some_and(|seen| at < seen) {
            return;
        }
        if self.watermark == Some(at) {
            let cached = self.sample.as_ref().map(|(_, v)| v);
            self.invalidated |= stale || value.is_none() || value.as_ref() != cached;
            return;
        }
        self.watermark = Some(at);
        self.invalidated = stale || value.is_none();
        if let Some(value) = value {
            self.sample = Some((at, value));
        }
    }

    fn latest(&self) -> Option<(u64, &T)> {
        let (at, value) = self.sample.as_ref()?;
        (!self.invalidated).then_some((*at, value))
    }

    fn usable(&self, now: u64, ttl: u64) -> Option<(u64, &T)> {
        self.latest().filter(|(at, _)| fresh(*at, now, ttl))
    }
}

/// The observed predicate ignores invalid pins. The ISG control path additionally
/// requires all six readings from a single fresh acquisition before using it.
fn pin_alarm(pins: &[Option<u32>; 6], pin_limit: u32, spread_limit: u32) -> bool {
    let mut valid = pins.iter().flatten().copied();
    let Some(first) = valid.next() else {
        return false;
    };
    let (min, max) = valid.fold((first, first), |(min, max), v| (min.min(v), max.max(v)));
    max > pin_limit || max - min > spread_limit
}

#[derive(Debug, Default)]
struct Window {
    slots: [f64; 4],
    next: usize,
    count: usize,
}

impl Window {
    fn push(&mut self, value: f64) {
        self.slots[self.next] = value;
        self.next = (self.next + 1) % self.slots.len();
        self.count = self.slots.len().min(self.count + 1);
    }

    fn mean(&self) -> f64 {
        if self.count == 0 {
            return 0.0;
        }
        self.slots[..self.count].iter().sum::<f64>() / self.count as f64
    }
}

#[derive(Debug, Default)]
struct Episode {
    since: Option<u64>,
    attempted: bool,
    normal_since: Option<u64>,
}

impl Episode {
    fn check(&mut self, alarm: bool, now: u64, delay: u64, recovery: u64) -> bool {
        if alarm {
            self.normal_since = None;
            let entered = *self.since.get_or_insert(now);
            if !self.attempted && now.saturating_sub(entered) >= delay {
                self.attempted = true;
                return true;
            }
        } else {
            self.since = None;
            if self.attempted {
                let normal = *self.normal_since.get_or_insert(now);
                if now.saturating_sub(normal) >= recovery {
                    self.attempted = false;
                    self.normal_since = None;
                }
            }
        }
        false
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Signal {
    at: u64,
    alarm: bool,
}

// A fresh positive is sufficient evidence for an OR. Clearing it requires both
// sources to be freshly normal. The earlier negative expires first.
fn either(currents: Option<Signal>, firmware: Option<Signal>) -> Option<Signal> {
    [currents, firmware]
        .into_iter()
        .flatten()
        .filter(|s| s.alarm)
        .max_by_key(|s| s.at)
        .or_else(|| {
            Some(Signal {
                at: currents?.at.min(firmware?.at),
                alarm: false,
            })
        })
}

/// Two source changes can arrive in one snapshot with different collection
/// times. At least one old positive must cover the first still-valid positive.
/// An earlier explicit clear on that same source cuts its coverage short.
fn either_continues(
    previous: [Option<Signal>; 2],
    latest: [Option<Signal>; 2],
    prior_check: u64,
    now: u64,
    ttl: u64,
) -> bool {
    let first = latest
        .into_iter()
        .flatten()
        .filter(|s| s.alarm && fresh(s.at, now, ttl))
        .map(|s| s.at)
        .min();
    let Some(first) = first else { return false };
    first <= prior_check
        || previous.into_iter().zip(latest).any(|(old, new)| {
            old.is_some_and(|s| s.alarm && fresh(s.at, first, ttl))
                && new.is_some_and(|s| s.alarm || s.at >= first)
        })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum AlarmState {
    Unknown,
    Normal,
    Holding,
    Triggered,
    Recovering,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum WriteResult {
    Pending,
    Verified {
        readback_mw: u32,
    },
    Failed {
        error: IsgError,
        readback_mw: Option<u32>,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PowerAttempt {
    pub requested_at_ns: u64,
    pub requested_mw: u32,
    pub result: WriteResult,
}

#[derive(Debug, Serialize)]
pub struct SafeguardStatus<'a> {
    pub connector: &'a str,
    pub state: AlarmState,
    pub evaluated_at_ns: Option<u64>,
    pub currents_at_ns: Option<u64>,
    pub currents_stale: bool,
    pub alarm_at_ns: Option<u64>,
    pub alarm_stale: bool,
    pub alarm_since_ns: Option<u64>,
    pub protected_limit_mw: Option<u32>,
    pub last_attempt: Option<&'a PowerAttempt>,
}

#[derive(Debug)]
pub struct Safeguard {
    policy: SafeguardPolicy,
    hold_ns: u64,
    recovery_ns: u64,
    ttl_ns: u64,
    currents: Stream<[Option<u32>; 6]>,
    firmware: Stream<bool>,
    last_check: Option<u64>,
    last_signal: Option<Signal>,
    window: Window,
    episode: Episode,
    state: AlarmState,
    protected_limit_mw: Option<u32>,
    last_attempt: Option<PowerAttempt>,
}

impl Safeguard {
    pub fn new(policy: SafeguardPolicy) -> IsgResult<Self> {
        if policy.connector.trim().is_empty() || policy.connector.chars().any(char::is_control) {
            return Err(IsgError::invalid("a connector identifier is required"));
        }
        if policy.ttl_ms == 0 {
            return Err(IsgError::invalid("PSU sample TTL must be positive"));
        }
        Ok(Self {
            hold_ns: milliseconds(policy.hold_ms)?,
            recovery_ns: milliseconds(policy.recovery_ms)?,
            ttl_ns: milliseconds(policy.ttl_ms)?,
            policy,
            currents: Stream::default(),
            firmware: Stream::default(),
            last_check: None,
            last_signal: None,
            window: Window::default(),
            episode: Episode::default(),
            state: AlarmState::Unknown,
            protected_limit_mw: None,
            last_attempt: None,
        })
    }

    /// State at the most recent evaluation, including each input's failure flag.
    pub fn status(&self) -> SafeguardStatus<'_> {
        self.status_at(self.last_check.unwrap_or(0))
    }

    /// Age the two inputs independently at display time even if polling stopped.
    /// Viewing a snapshot cannot start a new episode or issue a power request.
    pub fn status_at(&self, now_ns: u64) -> SafeguardStatus<'_> {
        let usable = self.signal(now_ns).is_some();
        SafeguardStatus {
            connector: &self.policy.connector,
            state: if usable {
                self.state
            } else {
                AlarmState::Unknown
            },
            evaluated_at_ns: self.last_check,
            currents_at_ns: self.currents.sample.as_ref().map(|s| s.0),
            currents_stale: self.currents.usable(now_ns, self.ttl_ns).is_none(),
            alarm_at_ns: self.firmware.sample.as_ref().map(|s| s.0),
            alarm_stale: self.firmware.usable(now_ns, self.ttl_ns).is_none(),
            alarm_since_ns: self.episode.since.filter(|_| usable),
            protected_limit_mw: self.protected_limit_mw,
            last_attempt: self.last_attempt.as_ref(),
        }
    }

    /// Ceiling for automatic recovery. This protects the stricter of the observed
    /// setting and the emergency request, even while its write result is unknown.
    /// `status().last_attempt` records whether hardware actually confirmed it.
    pub fn protected_limit_mw(&self) -> Option<u32> {
        self.protected_limit_mw
    }

    fn interrupt(&mut self) {
        self.window = Window::default();
        self.episode = Episode::default();
        self.last_signal = None;
        self.state = AlarmState::Unknown;
    }

    /// Invalidate this binding on provider loss, sleep, or re-enumeration. A
    /// repeat of the old sample cannot restart the timer after reconnection.
    pub fn disconnect(&mut self) {
        self.currents.invalidated = true;
        self.firmware.invalidated = true;
        self.interrupt();
    }

    fn sources(&self) -> [Option<Signal>; 2] {
        let currents = self.currents.latest().and_then(|(at, pins)| {
            pins.iter().all(Option::is_some).then(|| Signal {
                at,
                alarm: pin_alarm(pins, self.policy.pin_limit_ma, self.policy.spread_limit_ma),
            })
        });
        let firmware = self
            .firmware
            .latest()
            .map(|(at, &alarm)| Signal { at, alarm });
        [currents, firmware]
    }

    fn signal(&self, now: u64) -> Option<Signal> {
        let [currents, firmware] = self
            .sources()
            .map(|s| s.filter(|v| fresh(v.at, now, self.ttl_ns)));
        match self.policy.source {
            AlarmSource::Software => currents,
            AlarmSource::Firmware => firmware,
            AlarmSource::Either => either(currents, firmware),
        }
    }

    /// `current_mw` must be the configured limit read on this GPU. A returned
    /// value consumes this episode's attempt before the caller performs I/O.
    pub fn observe(
        &mut self,
        frame: &PsuFrame,
        now_ns: u64,
        caps: &PowerCaps,
        current_mw: u32,
    ) -> IsgResult<Option<u32>> {
        if frame.connector != self.policy.connector {
            return Ok(None);
        }
        if self.last_check.is_some_and(|prior| now_ns < prior) {
            self.disconnect();
            return Err(IsgError::new(
                ErrorKind::Stale,
                "PSU observation clock moved backwards",
            ));
        }
        let prior_check = self.last_check.unwrap_or(now_ns);
        let prior_sources = self
            .sources()
            .map(|s| s.filter(|v| fresh(v.at, prior_check, self.ttl_ns)));
        self.last_check = Some(now_ns);
        self.currents.update(
            frame.currents_at_ns,
            Some(frame.pins_ma),
            frame.currents_stale,
            now_ns,
        );
        self.firmware.update(
            frame.alarm_at_ns,
            frame.firmware_alarm,
            frame.alarm_stale,
            now_ns,
        );
        let Some(signal) = self.signal(now_ns) else {
            self.interrupt();
            return Ok(None);
        };
        // Also detect uncovered intervals when no consumer poll occurred at expiry.
        let gap = self.last_signal.is_some_and(|s| {
            if self.policy.source == AlarmSource::Either && s.alarm && signal.alarm {
                !either_continues(
                    prior_sources,
                    self.sources(),
                    prior_check,
                    now_ns,
                    self.ttl_ns,
                )
            } else {
                signal.at.saturating_sub(s.at) >= self.ttl_ns
            }
        });
        if gap {
            self.interrupt();
        }
        if self
            .last_signal
            .is_none_or(|s| s.alarm != signal.alarm || s.at < signal.at)
        {
            self.window.push(f64::from(u8::from(signal.alarm)));
        }
        // Under Either, a newer positive can clear while an older positive on
        // the other source is still usable. Its earlier expiry now bounds the
        // continuous interval, even though it adds no new filter sample.
        self.last_signal = Some(signal);
        let alarm = if self.policy.average_four {
            self.window.mean() >= 1.0
        } else {
            signal.alarm
        };
        let due = self
            .episode
            .check(alarm, now_ns, self.hold_ns, self.recovery_ns);
        self.state = match (alarm, self.episode.attempted) {
            (false, false) => AlarmState::Normal,
            (true, false) => AlarmState::Holding,
            (true, true) => AlarmState::Triggered,
            (false, true) => AlarmState::Recovering,
        };
        if !due {
            return Ok(None);
        }
        let Some(limit) = emergency_limit(caps, current_mw)? else {
            return Ok(None);
        };
        self.protected_limit_mw = Some(
            self.protected_limit_mw
                .map_or(limit, |prior| prior.min(limit)),
        );
        if limit == current_mw {
            return Ok(None);
        }
        self.last_attempt = Some(PowerAttempt {
            requested_at_ns: now_ns,
            requested_mw: limit,
            result: WriteResult::Pending,
        });
        Ok(Some(limit))
    }

    /// Record the user's bound GPU's write error or its subsequent configuration
    /// readback. A mismatch remains visible with the value that the driver returned.
    pub fn complete_write(&mut self, requested_mw: u32, readback: IsgResult<u32>) -> IsgResult<()> {
        let attempt = self
            .last_attempt
            .as_mut()
            .filter(|a| a.requested_mw == requested_mw && a.result == WriteResult::Pending)
            .ok_or_else(|| {
                IsgError::new(
                    ErrorKind::Conflict,
                    "no matching pending safeguard power write",
                )
            })?;
        let actual = readback.as_ref().ok().copied();
        let result = readback.and_then(|value| {
            if value == requested_mw {
                Ok(())
            } else {
                Err(IsgError::new(
                    ErrorKind::Readback,
                    format!("requested {requested_mw} mW, configured limit reads {value} mW"),
                ))
            }
        });
        attempt.result = match &result {
            Ok(()) => WriteResult::Verified {
                readback_mw: requested_mw,
            },
            Err(error) => WriteResult::Failed {
                error: error.clone(),
                readback_mw: actual,
            },
        };
        result
    }
}

/// Returns the ceiling for this episode, including the current value when it is
/// already lower. Compare the exact 75% fraction to both limits before rounding.
pub fn emergency_limit(caps: &PowerCaps, current: u32) -> IsgResult<Option<u32>> {
    if caps.min_mw > caps.max_mw || caps.default_mw == 0 || caps.step_mw == Some(0) {
        return Err(IsgError::invalid(
            "invalid device power bounds, default or step",
        ));
    }
    let desired = (u64::from(caps.default_mw) * 3).max(u64::from(caps.min_mw) * 4);
    if desired > u64::from(caps.max_mw) * 4 {
        return Ok(None);
    }
    if !(caps.min_mw..=caps.max_mw).contains(&current) {
        return Err(IsgError::new(
            ErrorKind::Readback,
            "configured power limit is outside the device range",
        ));
    }
    if desired >= u64::from(current) * 4 {
        return Ok(Some(current));
    }
    let below = (desired / 4) as u32;
    // Known synthetic steps start at the minimum. With no published quantum,
    // request whole mW and require an exact configuration readback.
    let step = caps.step_mw.unwrap_or(1);
    Ok(Some(caps.min_mw + ((below - caps.min_mw) / step) * step))
}

#[cfg(test)]
mod golden;
#[cfg(test)]
mod tests;
