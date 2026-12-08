use super::{DraftKey, RpcCall, Store};
use isg_protocol::{
    BootGuardStatus, GuardDetail, PciBdf, ProbeResult, RpcError, Sample, SampleStatus, ScanPhase,
    ScanProgress, StatusResult, StreamKey, TelemetryCursor, TelemetryDelta, TelemetryFrame,
    TimeBasis, WatchdogStatus,
};
use serde::de::DeserializeOwned;
use serde_json::{json, Value};
use std::collections::BTreeSet;
use std::time::{Duration, Instant};

const HISTORY_LIMIT: usize = 120;
const STREAM_LIMIT: usize = 512;

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub(crate) enum Poll {
    Inventory,
    Telemetry,
    Watchdog,
    Status,
    Guard,
    Boot,
    Scanner,
}

const POLLS: [Poll; 7] = [
    Poll::Inventory,
    Poll::Telemetry,
    Poll::Watchdog,
    Poll::Status,
    Poll::Guard,
    Poll::Boot,
    Poll::Scanner,
];

impl Poll {
    fn interval(self) -> Duration {
        Duration::from_millis(match self {
            Self::Telemetry => 500,
            Self::Watchdog | Self::Scanner => 1_000,
            Self::Guard => 2_000,
            Self::Status | Self::Boot => 4_000,
            Self::Inventory => 5_000,
        })
    }

    pub(super) fn call(self, device: Option<&PciBdf>, cursor: Option<TelemetryCursor>) -> RpcCall {
        let (method, params) = match self {
            Self::Inventory => ("probe-caps", json!({})),
            Self::Telemetry => (
                "telemetry-delta",
                json!({ "device": device, "cursor": cursor }),
            ),
            Self::Watchdog => ("watchdog-status", json!({ "device": device })),
            Self::Status => ("status", json!({ "device": device })),
            Self::Guard => ("safeguard-detail", json!({ "device": device })),
            Self::Boot => ("bootguard-status", json!({ "device": device })),
            Self::Scanner => ("scan-status", json!({ "device": device })),
        };
        RpcCall {
            key: String::new(),
            method: method.into(),
            params,
            write: false,
        }
    }
}

#[derive(Copy, Clone, Default)]
struct Schedule {
    pending: bool,
    unsupported: bool,
    next: Option<Instant>,
}

#[derive(Default)]
pub(super) struct Polls([Schedule; POLLS.len()]);

impl Polls {
    pub(super) fn reset_selection(&mut self) {
        for entry in &mut self.0 {
            entry.pending = false;
            entry.next = None;
        }
    }

    pub(super) fn refresh(&mut self) {
        for entry in &mut self.0 {
            entry.next = None;
        }
    }

    pub(super) fn next(&mut self, now: Instant, has_device: bool) -> Option<Poll> {
        for poll in POLLS {
            let entry = &mut self.0[poll as usize];
            if !entry.pending
                && !entry.unsupported
                && (has_device || poll == Poll::Inventory)
                && entry.next.is_none_or(|deadline| now >= deadline)
            {
                entry.pending = true;
                return Some(poll);
            }
        }
        None
    }
}

pub(super) struct Clock {
    server_ns: u64,
    received: Instant,
}

impl Clock {
    fn at(&self, at: Instant, virtual_clock: bool) -> u64 {
        if virtual_clock {
            return self.server_ns;
        }
        let elapsed = at.saturating_duration_since(self.received).as_nanos();
        self.server_ns
            .saturating_add(u64::try_from(elapsed).unwrap_or(u64::MAX))
    }
}

fn decode<T: DeserializeOwned>(value: Value) -> Result<T, RpcError> {
    serde_json::from_value(value)
        .map_err(|e| RpcError::new(-32603, format!("Invalid daemon result: {e}")))
}

fn stale(message: &str) -> RpcError {
    RpcError::new(-32010, message)
}

impl Store {
    pub(super) fn cursor(&self) -> Option<TelemetryCursor> {
        let frame = self.telemetry.as_ref().filter(|_| self.telemetry_current)?;
        Some(TelemetryCursor {
            bus_epoch: frame.bus_epoch,
            frame_seq: frame.frame_seq,
        })
    }

    fn observe_clock(&mut self, ns: u64, at: Instant) {
        let server_ns = self
            .clock
            .as_ref()
            .map_or(ns, |c| ns.max(c.at(at, self.virtual_clock)));
        self.clock = Some(Clock {
            server_ns,
            received: at,
        });
    }

    /// The simulator advances only when the daemon publishes a new virtual timestamp.
    pub fn server_now_ns(&self) -> Option<u64> {
        let clock = self.clock.as_ref()?;
        self.connected
            .then(|| clock.at(Instant::now(), self.virtual_clock))
    }

    pub fn watchdog_remaining_ms(&self) -> Option<u64> {
        let status = self.watchdog.as_ref()?;
        status.transaction.as_ref()?;
        let now = self.server_now_ns()?;
        let elapsed = now.saturating_sub(status.observed_mono_ns) / 1_000_000;
        Some(
            status.remaining_ms?.saturating_sub(elapsed).min(
                status
                    .deadline_mono_ns?
                    .saturating_sub(now)
                    .div_ceil(1_000_000),
            ),
        )
    }

    /// A last good reading cannot override a later source failure or provider restart.
    pub fn sample_is_fresh(&self, sample: &Sample) -> bool {
        let Some(now) = self.server_now_ns() else {
            return false;
        };
        let Some(frame) = self.telemetry.as_ref().filter(|_| self.telemetry_current) else {
            return false;
        };
        if frame.bus_epoch != sample.bus_epoch {
            return false;
        }
        let Ok(index) = frame.samples.binary_search_by(|s| s.key.cmp(&sample.key)) else {
            return false;
        };
        let latest = &frame.samples[index];
        latest == sample
            && !sample.stale
            && !sample.provider_epoch.is_empty()
            && matches!(sample.last_status, SampleStatus::Ok | SampleStatus::Pending)
            && sample.sample_seq.is_some()
            && sample.value.is_some_and(f64::is_finite)
            && sample.time_basis != TimeBasis::Unknown
            && sample
                .collected_at_mono_ns
                .and_then(|t| now.checked_sub(t))
                .is_some_and(|age| age < sample.ttl_ns)
    }

    fn inventory(&mut self, probe: ProbeResult) -> Result<(), RpcError> {
        let mut addresses = BTreeSet::new();
        if probe
            .devices
            .iter()
            .any(|c| c.identity.uuid.is_empty() || !addresses.insert(&c.identity.bdf))
        {
            return Err(stale(
                "Inventory has an empty UUID or duplicate PCI address.",
            ));
        }
        let old = self.draft_key();
        if self.identity.is_none() {
            self.virtual_clock = probe.mode == "sim";
        }
        self.devices = probe.devices;
        self.dirty.retain(|d, _| {
            self.devices
                .iter()
                .all(|c| c.identity.bdf != d.bdf || DraftKey::from(&c.identity) == *d)
        });
        let next = self
            .preferred
            .as_ref()
            .and_then(|preferred| {
                self.devices
                    .iter()
                    .find(|cap| &cap.identity.bdf == preferred)
            })
            .or_else(|| self.devices.first())
            .map(|cap| DraftKey::from(&cap.identity));
        if next != old {
            self.clear_selection();
            self.selected = next.map(|id| id.bdf);
            if self.selected.is_some() {
                self.preferred.clone_from(&self.selected);
            }
        }
        Ok(())
    }

    fn forget_inventory(&mut self) {
        self.clear_selection();
        self.devices.clear();
    }

    fn status_result(&mut self, value: Value, at: Instant) -> Result<(), RpcError> {
        let mut snapshot: StatusResult = decode(value)?;
        if snapshot.devices.len() != 1
            || self.draft_key() != Some(DraftKey::from(&snapshot.devices[0].identity))
        {
            self.forget_inventory();
            return Err(stale(
                "Device identity changed. Reading the inventory again.",
            ));
        }
        if self.polls.0[Poll::Telemetry as usize].unsupported {
            let mut frame = snapshot.telemetry;
            let base = self.cursor();
            let reset = base.is_none_or(|cursor| cursor.bus_epoch != frame.bus_epoch);
            let mut removed = Vec::new();
            if let Some(previous) = self.telemetry.as_ref().filter(|_| !reset) {
                // A 0.1 daemon exposes only whole status frames. Keep the same history semantics.
                let present: BTreeSet<_> = frame.samples.iter().map(|s| &s.key).collect();
                removed.extend(
                    previous
                        .samples
                        .iter()
                        .filter(|s| !present.contains(&s.key))
                        .map(|s| s.key.clone()),
                );
                frame.samples.retain(|s| {
                    position(&previous.samples, &s.key).map_or(true, |i| previous.samples[i] != *s)
                });
            }
            self.delta(
                base,
                TelemetryDelta {
                    cursor: TelemetryCursor {
                        bus_epoch: frame.bus_epoch,
                        frame_seq: frame.frame_seq,
                    },
                    published_at_mono_ns: frame.published_at_mono_ns,
                    reset,
                    samples: frame.samples,
                    removed,
                },
                at,
            )?;
        }
        self.status = snapshot.devices.pop();
        Ok(())
    }

    fn watchdog_result(&mut self, next: WatchdogStatus, at: Instant) -> Result<(), RpcError> {
        let active = next.transaction.is_some();
        if self.selected.as_ref() != Some(&next.device)
            || active != next.phase.is_some()
            || next.remaining_ms.is_some() != next.deadline_mono_ns.is_some()
            || (!active && next.deadline_mono_ns.is_some())
        {
            return Err(stale("Inconsistent watchdog result."));
        }
        if let Some(old) = &self.watchdog {
            if next.observed_mono_ns < old.observed_mono_ns
                || (active
                    && next.transaction == old.transaction
                    && next.deadline_mono_ns != old.deadline_mono_ns)
            {
                return Err(stale(
                    "Watchdog clock or transaction deadline changed unexpectedly.",
                ));
            }
        }
        self.observe_clock(next.observed_mono_ns, at);
        if !self.pending.values().any(|p| p.holds_watchdog) {
            self.watchdog = Some(next);
        }
        Ok(())
    }

    pub(super) fn poll_result(
        &mut self,
        poll: Poll,
        base: Option<TelemetryCursor>,
        result: Result<Value, RpcError>,
        at: Instant,
    ) {
        let result = result.and_then(|value| match poll {
            Poll::Inventory => self.inventory(decode(value)?),
            Poll::Telemetry => self.delta(base, decode(value)?, at),
            Poll::Status => self.status_result(value, at),
            Poll::Watchdog => self.watchdog_result(decode(value)?, at),
            Poll::Scanner => self.adopt_scan(decode(value)?),
            Poll::Guard => {
                let detail: GuardDetail = decode(value)?;
                if self.selected.as_ref() != Some(&detail.device) {
                    return Err(stale("Safeguard report identifies a different GPU."));
                }
                self.guard = Some(detail);
                Ok(())
            }
            Poll::Boot => {
                let detail: BootGuardStatus = decode(value)?;
                if self.selected.as_ref() != Some(&detail.device) {
                    return Err(stale("Boot guard identifies a different GPU."));
                }
                self.bootguard = Some(detail);
                Ok(())
            }
        });
        if let Err(e) = &result {
            match poll {
                Poll::Inventory => self.forget_inventory(),
                Poll::Telemetry => self.invalidate_telemetry(),
                Poll::Status => {
                    self.status = None;
                    if self.polls.0[Poll::Telemetry as usize].unsupported {
                        self.invalidate_telemetry();
                    }
                }
                Poll::Watchdog => self.watchdog = None,
                Poll::Guard => self.guard = None,
                Poll::Boot => self.bootguard = None,
                Poll::Scanner => {
                    self.scan = None;
                    self.scan_error = Some(e.clone());
                }
            }
            if e.code == -32005 {
                self.forget_inventory();
            }
            if poll != Poll::Scanner || e.code != -32601 {
                self.notice = format!("{poll:?}: {}", e.message);
            }
        }
        let entry = &mut self.polls.0[poll as usize];
        entry.pending = false;
        entry.unsupported = result.as_ref().is_err_and(|e| e.code == -32601);
        let interval = if poll == Poll::Inventory && self.selected.is_none() {
            Duration::from_secs(2)
        } else if poll == Poll::Scanner
            && self.scan.as_ref().is_some_and(|p| {
                matches!(
                    p.phase,
                    ScanPhase::MeasureQuantum
                        | ScanPhase::Probe
                        | ScanPhase::Stress
                        | ScanPhase::Restoring
                )
            })
        {
            Duration::from_millis(125)
        } else {
            poll.interval()
        };
        entry.next = Some(at + interval);
    }

    fn invalidate_telemetry(&mut self) {
        self.telemetry_current = false;
        if let Some(frame) = &mut self.telemetry {
            for sample in &mut frame.samples {
                sample.stale = true;
            }
        }
    }

    pub(super) fn adopt_scan(&mut self, progress: ScanProgress) -> Result<(), RpcError> {
        if self.selected.as_ref() != Some(&progress.device) {
            return Err(stale("Scanner report identifies a different GPU."));
        }
        self.scan = Some(progress);
        self.scan_error = None;
        Ok(())
    }

    fn selected_stream(&self, key: &StreamKey) -> bool {
        let Some(selected) = self.selected_caps() else {
            return false;
        };
        if key.provider.is_empty()
            || key.device_id.is_empty()
            || key.channel_id.is_empty()
            || key.metric.is_empty()
            || key.unit.is_empty()
        {
            return false;
        }
        if key.device_id == selected.identity.uuid
            || key.device_id == selected.identity.bdf.as_str()
        {
            return true;
        }
        // The selected daemon feed can also contain explicitly bound PSU/plugin inputs.
        !matches!(key.provider.as_str(), "nvml" | "sim.nvml")
            && !self.devices.iter().any(|d| {
                key.device_id == d.identity.uuid || key.device_id == d.identity.bdf.as_str()
            })
    }

    fn delta(
        &mut self,
        base: Option<TelemetryCursor>,
        delta: TelemetryDelta,
        at: Instant,
    ) -> Result<(), RpcError> {
        if self.cursor() != base
            || (base.is_none_or(|b| b.bus_epoch != delta.cursor.bus_epoch) && !delta.reset)
        {
            return Err(stale("Telemetry cursor requires a new snapshot."));
        }
        if let Some(previous) = self
            .telemetry
            .as_ref()
            .filter(|f| f.bus_epoch == delta.cursor.bus_epoch)
        {
            if delta.cursor.frame_seq < previous.frame_seq
                || delta.published_at_mono_ns < previous.published_at_mono_ns
                || (!delta.reset
                    && delta.cursor.frame_seq == previous.frame_seq
                    && (!delta.samples.is_empty() || !delta.removed.is_empty()))
            {
                return Err(stale("Out-of-order telemetry delta."));
            }
        }
        let mut keys = BTreeSet::new();
        if delta.samples.iter().any(|s| {
            s.bus_epoch != delta.cursor.bus_epoch
                || s.provider_epoch.is_empty()
                || !self.selected_stream(&s.key)
                || !keys.insert(&s.key)
        }) || delta
            .removed
            .iter()
            .any(|key| !self.selected_stream(key) || !keys.insert(key))
        {
            return Err(stale(
                "Telemetry contains a foreign, duplicate or invalid stream.",
            ));
        }
        let previous = self.telemetry.as_ref().filter(|_| !delta.reset);
        let mut count = previous.map_or(0, |frame| frame.samples.len());
        if let Some(frame) = previous {
            for key in &delta.removed {
                if position(&frame.samples, key).is_ok() {
                    count -= 1;
                }
            }
        }
        for sample in &delta.samples {
            let old = previous.and_then(|f| {
                position(&f.samples, &sample.key)
                    .ok()
                    .map(|i| &f.samples[i])
            });
            if let Some(old) = old {
                if sample.provider_epoch == old.provider_epoch
                    && (regresses(old.sample_seq, sample.sample_seq)
                        || regresses(old.collected_at_mono_ns, sample.collected_at_mono_ns))
                {
                    return Err(stale("Out-of-order source sample."));
                }
            } else {
                count += 1;
            }
        }
        if count > STREAM_LIMIT {
            return Err(RpcError::new(
                -32603,
                "Desktop telemetry stream limit exceeded.",
            ));
        }

        if self
            .telemetry
            .as_ref()
            .is_some_and(|old| old.bus_epoch != delta.cursor.bus_epoch)
        {
            let selected = self.selected.take();
            self.clear_selection();
            self.selected = selected;
        }
        if delta.reset {
            self.history.clear();
            self.telemetry = None;
        }
        let frame = self.telemetry.get_or_insert_with(|| TelemetryFrame {
            bus_epoch: delta.cursor.bus_epoch,
            frame_seq: delta.cursor.frame_seq,
            published_at_mono_ns: delta.published_at_mono_ns,
            samples: Vec::new(),
        });
        frame.frame_seq = delta.cursor.frame_seq;
        frame.published_at_mono_ns = delta.published_at_mono_ns;
        for key in delta.removed {
            self.history.remove(&key);
            if let Ok(i) = position(&frame.samples, &key) {
                frame.samples.remove(i);
            }
        }
        for sample in delta.samples {
            let history = self.history.entry(sample.key.clone()).or_default();
            if history
                .back()
                .is_some_and(|s| s.provider_epoch != sample.provider_epoch)
            {
                history.clear();
            }
            if let Some(last) = history.back_mut().filter(|last| {
                last.sample_seq == sample.sample_seq
                    && last.collected_at_mono_ns == sample.collected_at_mono_ns
                    && last.last_status == sample.last_status
                    && last.stale == sample.stale
                    && last.value == sample.value
            }) {
                last.clone_from(&sample);
            } else {
                if history.len() == HISTORY_LIMIT {
                    history.pop_front();
                }
                history.push_back(sample.clone());
            }
            match position(&frame.samples, &sample.key) {
                Ok(i) => frame.samples[i] = sample,
                Err(i) => frame.samples.insert(i, sample),
            }
        }
        self.telemetry_current = true;
        self.observe_clock(delta.published_at_mono_ns, at);
        Ok(())
    }
}

fn position(samples: &[Sample], key: &StreamKey) -> Result<usize, usize> {
    samples.binary_search_by(|sample| sample.key.cmp(key))
}

fn regresses(previous: Option<u64>, current: Option<u64>) -> bool {
    previous.zip(current).is_some_and(|(old, new)| new < old)
}
