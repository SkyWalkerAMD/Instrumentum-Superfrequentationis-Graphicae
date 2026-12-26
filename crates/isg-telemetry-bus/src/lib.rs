use isg_protocol::{
    ErrorKind, IsgError, IsgResult, Reading, Sample, SampleStatus, StreamKey, TelemetryFrame,
    TimeBasis,
};
use std::collections::BTreeMap;

mod export;
mod recording;
mod replay;
pub use export::{export_json, export_prometheus, export_v2_json, export_v2_prometheus};
pub use isg_plugin_sdk::PLUGIN_PROTOCOL_VERSION;
pub use recording::{Recorder, MAX_RECORD_BYTES, MAX_RECORD_PAGE};
pub use replay::{Replay, ReplaySummary};

#[cfg(target_os = "linux")]
mod plugin;
#[cfg(target_os = "linux")]
pub use plugin::*;

/// System-wide monotonic time including time spent suspended, in nanoseconds.
#[cfg(target_os = "linux")]
pub fn boottime_ns() -> IsgResult<u64> {
    let t = nix::time::clock_gettime(nix::time::ClockId::CLOCK_BOOTTIME)
        .map_err(|e| IsgError::new(ErrorKind::Io, e.to_string()))?;
    u64::try_from(t.tv_sec())
        .ok()
        .and_then(|s| s.checked_mul(1_000_000_000))
        .and_then(|ns| ns.checked_add(u64::try_from(t.tv_nsec()).ok()?))
        .ok_or_else(|| IsgError::new(ErrorKind::Internal, "CLOCK_BOOTTIME is out of range"))
}

#[cfg(not(target_os = "linux"))]
pub fn boottime_ns() -> IsgResult<u64> {
    Err(IsgError::unsupported("CLOCK_BOOTTIME requires Linux"))
}

#[derive(Debug, Default, Clone, PartialEq)]
pub struct SampleStats {
    pub count: u64,
    pub min: Option<f64>,
    pub max: Option<f64>,
    pub mean: Option<f64>,
}

impl SampleStats {
    fn observe(&mut self, value: f64) {
        self.count += 1;
        let n = self.count as f64;
        self.min = Some(self.min.map_or(value, |old| old.min(value)));
        self.max = Some(self.max.map_or(value, |old| old.max(value)));
        self.mean = Some(match self.mean {
            None => value,
            // Avoid overflowing the difference between opposite finite extremes.
            Some(old) if old.is_sign_positive() != value.is_sign_positive() => {
                old * ((n - 1.0) / n) + value / n
            }
            Some(old) => old + (value - old) / n,
        });
    }
}

fn within_ttl(sample: &Sample, now_ns: u64) -> bool {
    matches!(sample.last_status, SampleStatus::Ok | SampleStatus::Pending)
        && sample.value.is_some()
        && sample.sample_seq.is_some()
        && sample.time_basis != TimeBasis::Unknown
        && sample
            .collected_at_mono_ns
            .and_then(|collected| now_ns.checked_sub(collected))
            .is_some_and(|age| age < sample.ttl_ns)
}

/// Recheck a published sample at its actual point of use, including the TTL boundary.
pub fn sample_is_fresh(sample: &Sample, now_ns: u64) -> bool {
    !sample.stale && within_ttl(sample, now_ns)
}

/// Recheck a raw reading at its actual point of use, mirroring `sample_is_fresh`
/// TTL semantics (`age < ttl_ns`, rejecting future timestamps, unknown time bases,
/// non-finite values, zero TTL, and any non-`Ok` status).
pub fn reading_is_fresh(reading: &Reading, now_ns: u64) -> bool {
    reading.status == SampleStatus::Ok
        && reading.value.is_some_and(f64::is_finite)
        && reading.time_basis != TimeBasis::Unknown
        && reading.ttl_ns > 0
        && reading
            .collected_at_mono_ns
            .and_then(|collected| now_ns.checked_sub(collected))
            .is_some_and(|age| age < reading.ttl_ns)
}

fn stale(message: &str) -> IsgError {
    IsgError::new(ErrorKind::Stale, message)
}

#[derive(Debug, Clone)]
struct Stream {
    sample: Sample,
    stats: SampleStats,
    // A delayed success from before a known failure cannot re-arm this stream.
    failed_at_ns: Option<u64>,
    future_seq: Option<u64>,
    trusted: bool,
    source_stale: bool,
}

impl Stream {
    fn new(
        key: StreamKey,
        bus_epoch: u64,
        provider_epoch: &str,
        ttl_ns: u64,
        trusted: bool,
    ) -> Self {
        Self {
            sample: Sample {
                key,
                bus_epoch,
                provider_epoch: provider_epoch.to_owned(),
                sample_seq: None,
                value: None,
                collected_at_mono_ns: None,
                time_basis: TimeBasis::Unknown,
                last_attempt_mono_ns: None,
                last_status: SampleStatus::Pending,
                ttl_ns,
                stale: true,
            },
            stats: SampleStats::default(),
            failed_at_ns: None,
            future_seq: None,
            trusted,
            source_stale: false,
        }
    }

    fn mark(&mut self, status: SampleStatus, now_ns: u64) {
        self.sample.last_attempt_mono_ns = Some(now_ns);
        if status != SampleStatus::Pending {
            self.failed_at_ns = Some(now_ns);
            self.sample.last_status = status;
        } else if self.failed_at_ns.is_none() {
            self.sample.last_status = SampleStatus::Pending;
        }
        self.sample.stale = self.source_stale || !within_ttl(&self.sample, now_ns);
    }

    fn ingest(&mut self, reading: &Reading, now_ns: u64) -> IsgResult<()> {
        self.ingest_with_stale(reading, now_ns, false)
    }

    fn ingest_with_stale(
        &mut self,
        reading: &Reading,
        now_ns: u64,
        source_stale: bool,
    ) -> IsgResult<()> {
        if self.sample.last_attempt_mono_ns.is_some_and(|t| now_ns < t) {
            return Err(stale("attempt predates the last result"));
        }
        if reading
            .sample_seq
            .zip(self.sample.sample_seq)
            .is_some_and(|(new, old)| new < old)
        {
            return Err(stale("sample sequence went backwards"));
        }
        if reading.status != SampleStatus::Ok || reading.time_basis == TimeBasis::Unknown {
            let status = if reading.status == SampleStatus::Ok {
                SampleStatus::UnknownTime
            } else {
                reading.status
            };
            self.source_stale |= source_stale;
            self.mark(status, now_ns);
            return Ok(());
        }
        let (Some(seq), Some(value), Some(collected)) = (
            reading.sample_seq,
            reading.value,
            reading.collected_at_mono_ns,
        ) else {
            self.mark(SampleStatus::Unavailable, now_ns);
            return Err(IsgError::invalid(
                "an ageable sample needs a sequence, value and time",
            ));
        };
        if seq == 0 || !value.is_finite() {
            self.mark(SampleStatus::Unavailable, now_ns);
            return Err(IsgError::invalid("invalid sample sequence or value"));
        }
        let source_stale = source_stale
            || (self.source_stale
                && self
                    .sample
                    .collected_at_mono_ns
                    .is_some_and(|old| collected <= old));
        if let Some(previous) = self.sample.sample_seq {
            if seq == previous {
                if self.sample.value == Some(value)
                    && self.sample.collected_at_mono_ns == Some(collected)
                    && self.sample.time_basis == reading.time_basis
                {
                    if source_stale {
                        self.source_stale = true;
                        self.sample.stale = true;
                    }
                    return Ok(());
                }
                return Err(IsgError::invalid(
                    "sequence reused with different sample contents",
                ));
            }
            if self
                .sample
                .collected_at_mono_ns
                .is_some_and(|t| collected < t)
            {
                return Err(stale("collection time went backwards"));
            }
        }
        if self.future_seq.is_some_and(|rejected| seq <= rejected) {
            return Err(stale("sample sequence was already rejected"));
        }
        if collected > now_ns {
            self.future_seq = Some(seq);
            self.mark(SampleStatus::UnknownTime, now_ns);
            return Err(stale("collection time is in the future"));
        }
        if self.failed_at_ns.is_some_and(|t| collected < t) {
            return Err(stale("sample was collected before the last failure"));
        }
        self.failed_at_ns = None;
        self.future_seq = None;
        self.source_stale = source_stale;
        self.sample.ttl_ns = reading.ttl_ns;
        self.sample.sample_seq = Some(seq);
        self.sample.value = Some(value);
        self.sample.collected_at_mono_ns = Some(collected);
        self.sample.time_basis = reading.time_basis;
        self.sample.last_attempt_mono_ns = Some(now_ns);
        self.sample.last_status = SampleStatus::Ok;
        self.sample.stale = source_stale || !within_ttl(&self.sample, now_ns);
        if !self.sample.stale {
            self.stats.observe(value);
        }
        Ok(())
    }
}

#[derive(Default)]
pub struct TelemetryBus {
    epoch: u64,
    frame_seq: u64,
    streams: BTreeMap<StreamKey, Stream>,
    // HALs may reconnect individual devices independently under one provider name.
    native_epochs: BTreeMap<(String, String), String>,
    #[cfg(target_os = "linux")]
    plugin_sessions: BTreeMap<String, plugin::Registration>,
}

impl TelemetryBus {
    pub fn new(epoch: u64) -> Self {
        Self {
            epoch,
            ..Self::default()
        }
    }

    pub fn epoch(&self) -> u64 {
        self.epoch
    }

    pub fn reset_epoch(&mut self, epoch: u64) {
        if self.epoch != epoch {
            *self = Self::new(epoch);
        }
    }

    /// Called by a trusted backend after rebinding the physical device.
    pub fn set_provider_epoch(
        &mut self,
        provider: &str,
        device_id: &str,
        epoch: &str,
    ) -> IsgResult<()> {
        if provider.is_empty() || device_id.is_empty() || epoch.is_empty() {
            return Err(IsgError::invalid(
                "provider, device and epoch must be nonempty",
            ));
        }
        #[cfg(target_os = "linux")]
        if self.plugin_sessions.contains_key(provider) {
            return Err(IsgError::new(
                ErrorKind::Conflict,
                "provider name is already registered",
            ));
        }
        let key = (provider.to_owned(), device_id.to_owned());
        let previous = self.native_epochs.insert(key, epoch.to_owned());
        if previous.is_some_and(|old| old != epoch) {
            self.streams
                .retain(|k, _| k.provider != provider || k.device_id != device_id);
        }
        Ok(())
    }

    /// Ingest one result from an in-process trusted backend.
    pub fn ingest(&mut self, reading: Reading, now_ns: u64) -> IsgResult<()> {
        if reading.bus_epoch != self.epoch {
            return Err(stale("reading belongs to another bus epoch"));
        }
        if reading.ttl_ns == 0
            || reading.key.channel_id.is_empty()
            || reading.key.metric.is_empty()
            || reading.key.unit.is_empty()
            || reading.provider_epoch.is_empty()
        {
            return Err(IsgError::invalid("missing stream metadata or positive TTL"));
        }
        let k = &reading.key;
        match self
            .native_epochs
            .get(&(k.provider.clone(), k.device_id.clone()))
        {
            Some(epoch) if epoch != &reading.provider_epoch => {
                return Err(stale("reading belongs to another provider epoch"));
            }
            None => self.set_provider_epoch(&k.provider, &k.device_id, &reading.provider_epoch)?,
            _ => {}
        }
        let stream = self.streams.entry(k.clone()).or_insert_with(|| {
            Stream::new(
                k.clone(),
                self.epoch,
                &reading.provider_epoch,
                reading.ttl_ns,
                true,
            )
        });
        stream.ingest(&reading, now_ns)
    }

    /// Mark all known streams for one trusted device after a backend-wide failure.
    pub fn invalidate_device(&mut self, provider: &str, device_id: &str, now_ns: u64) {
        for (key, stream) in &mut self.streams {
            if stream.trusted
                && key.provider == provider
                && key.device_id == device_id
                && stream
                    .sample
                    .last_attempt_mono_ns
                    .is_none_or(|last| now_ns >= last)
            {
                stream.mark(SampleStatus::Unavailable, now_ns);
            }
        }
    }

    pub fn stats(&self, key: &StreamKey) -> Option<&SampleStats> {
        self.streams.get(key).map(|stream| &stream.stats)
    }

    pub fn fresh_for_control(&self, key: &StreamKey, now_ns: u64) -> Option<&Sample> {
        let stream = self.streams.get(key)?;
        (stream.trusted && sample_is_fresh(&stream.sample, now_ns)).then_some(&stream.sample)
    }

    pub fn snapshot(&mut self, now_ns: u64) -> TelemetryFrame {
        self.frame_seq = self.frame_seq.saturating_add(1);
        let samples = self
            .streams
            .values()
            .map(|stream| {
                let mut sample = stream.sample.clone();
                sample.stale = stream.source_stale || !within_ttl(&sample, now_ns);
                sample
            })
            .collect();
        TelemetryFrame {
            bus_epoch: self.epoch,
            frame_seq: self.frame_seq,
            published_at_mono_ns: now_ns,
            samples,
        }
    }
}
