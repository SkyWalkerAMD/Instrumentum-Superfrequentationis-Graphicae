use crate::{reading_is_fresh, sample_is_fresh, MAX_RECORD_BYTES};
use isg_protocol::{
    ErrorKind, GpuBinding, IsgError, IsgResult, RecordedObservations, RecordingEvent,
    RecordingLine, ReplayedStressRun, SampleStatus, TelemetryFrame, TimeBasis,
    RECORDING_VERSION_V1,
};
use std::collections::{BTreeMap, BTreeSet};
use std::fs::{File, OpenOptions};
use std::io::{BufRead, BufReader, Read};
use std::path::Path;

pub(crate) const MAX_LINE_BYTES: usize = 1024 * 1024;
pub(crate) const MAX_LINES: usize = 131_072;

pub(crate) fn io_error(e: std::io::Error) -> IsgError {
    IsgError::new(ErrorKind::Io, e.to_string())
}

pub(crate) fn open_regular(path: &Path) -> IsgResult<File> {
    let mut options = OpenOptions::new();
    options.read(true);
    #[cfg(target_os = "linux")]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(nix::libc::O_NONBLOCK | nix::libc::O_CLOEXEC);
    }
    let file = options.open(path).map_err(io_error)?;
    let meta = file.metadata().map_err(io_error)?;
    if !meta.is_file() || meta.len() > MAX_RECORD_BYTES {
        return Err(IsgError::invalid(
            "expected a regular recording file of at most 64 MiB",
        ));
    }
    Ok(file)
}

pub(crate) fn visit(file: File, mut accept: impl FnMut(RecordingLine)) -> IsgResult<Option<u32>> {
    let mut reader = BufReader::new(file);
    let mut row = Vec::new();
    let mut bytes = 0;
    let mut count = 0;
    let mut clock = 0;
    let mut file_version = None;
    loop {
        row.clear();
        let n = (&mut reader)
            .take(MAX_LINE_BYTES as u64 + 1)
            .read_until(b'\n', &mut row)
            .map_err(io_error)?;
        if n == 0 {
            return Ok(file_version);
        }
        bytes += n as u64;
        count += 1;
        if bytes > MAX_RECORD_BYTES
            || count > MAX_LINES
            || n > MAX_LINE_BYTES
            || row.last() != Some(&b'\n')
        {
            return Err(IsgError::invalid("incomplete or oversized JSONL recording"));
        }
        // The wire parser also rejects duplicate keys and bounds nesting.
        let parsed =
            isg_protocol::parse_json(&row, 16).map_err(|e| IsgError::invalid(e.to_string()))?;
        let line: RecordingLine =
            serde_json::from_value(parsed).map_err(|e| IsgError::invalid(e.to_string()))?;
        if line.at_mono_ns < clock {
            return Err(IsgError::invalid(
                "invalid recording version or regressing clock",
            ));
        }
        line.validate()?;
        match file_version {
            None => file_version = Some(line.version),
            Some(expected) if expected != line.version => {
                return Err(IsgError::invalid(
                    "recording mixes incompatible format versions",
                ));
            }
            Some(_) => {}
        }
        clock = line.at_mono_ns;
        if !crate::recording::event_fits(&line.event) {
            return Err(IsgError::invalid(
                "recording event exceeds supported bounds",
            ));
        }
        accept(line);
    }
}

/// Summary of a loaded recording timeline: metadata, per-kind event counts, and distinct GPUs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReplaySummary {
    pub version: u32,
    pub entry_count: usize,
    pub duration_ns: u64,
    pub frame_count: usize,
    pub observation_count: usize,
    pub stress_event_count: usize,
    pub gap_count: usize,
    pub safeguard_count: usize,
    pub scanner_count: usize,
    pub devices: Vec<GpuBinding>,
}

/// Local, read-only timeline. Its times are always in the recorded clock domain.
#[derive(Debug)]
pub struct Replay {
    version: u32,
    lines: Vec<RecordingLine>,
    // A gap invalidates the preceding snapshot. Index both for cheap random access.
    frames_and_gaps: Vec<usize>,
    observations_and_gaps: Vec<usize>,
    stress_events: Vec<usize>,
    gaps: Vec<usize>,
}

impl Replay {
    pub fn open(path: impl AsRef<Path>) -> IsgResult<Self> {
        let mut timeline = Self {
            version: RECORDING_VERSION_V1,
            lines: Vec::new(),
            frames_and_gaps: Vec::new(),
            observations_and_gaps: Vec::new(),
            stress_events: Vec::new(),
            gaps: Vec::new(),
        };
        let detected = visit(open_regular(path.as_ref())?, |line| {
            let index = timeline.lines.len();
            match line.event {
                RecordingEvent::Frame { .. } => {
                    timeline.frames_and_gaps.push(index);
                }
                RecordingEvent::GpuObservations { .. } => {
                    timeline.observations_and_gaps.push(index);
                }
                RecordingEvent::StressStatus { .. } => {
                    timeline.stress_events.push(index);
                }
                RecordingEvent::Gap { .. } => {
                    timeline.frames_and_gaps.push(index);
                    timeline.observations_and_gaps.push(index);
                    timeline.gaps.push(index);
                }
                RecordingEvent::Safeguard { .. } | RecordingEvent::Scanner { .. } => {}
            }
            timeline.lines.push(line);
        })?;
        timeline.version = detected.unwrap_or(RECORDING_VERSION_V1);
        Ok(timeline)
    }

    /// Format version of this recording (`1` for v1 or empty files, `2` for v2).
    pub fn version(&self) -> u32 {
        self.version
    }

    pub fn entries(&self) -> &[RecordingLine] {
        &self.lines
    }

    pub fn duration_ns(&self) -> u64 {
        self.lines
            .last()
            .zip(self.lines.first())
            .map_or(0, |(end, start)| end.at_mono_ns - start.at_mono_ns)
    }

    /// Source monotonic timestamp of the first entry, if the recording is non-empty.
    pub fn start_mono_ns(&self) -> Option<u64> {
        self.lines.first().map(|line| line.at_mono_ns)
    }

    fn timestamp(&self, position_ns: u64) -> Option<u64> {
        Some(self.lines.first()?.at_mono_ns + position_ns.min(self.duration_ns()))
    }

    /// Clamped source monotonic timestamp for a relative playhead `position_ns`.
    pub fn cursor_mono_ns(&self, position_ns: u64) -> Option<u64> {
        self.timestamp(position_ns)
    }

    /// Latest entry through the clamped playhead. Ties follow original file order.
    pub fn seek(&self, position_ns: u64) -> Option<&RecordingLine> {
        let at = self.timestamp(position_ns)?;
        let upper = self.lines.partition_point(|line| line.at_mono_ns <= at);
        self.lines.get(upper.checked_sub(1)?)
    }

    pub fn frame_at(&self, position_ns: u64) -> Option<TelemetryFrame> {
        let at = self.timestamp(position_ns)?;
        let upper = self
            .frames_and_gaps
            .partition_point(|index| self.lines[*index].at_mono_ns <= at);
        let line = self
            .lines
            .get(*self.frames_and_gaps.get(upper.checked_sub(1)?)?)?;
        let RecordingEvent::Frame {
            bus_epoch,
            frame_seq,
            samples,
        } = &line.event
        else {
            return None;
        };
        let samples = samples
            .iter()
            .map(|record| {
                let mut sample = record.sample.clone();
                // Older captures can round the explicit millisecond TTL up. The
                // original nanosecond TTL remains the stricter bound in that case.
                sample.ttl_ns = sample.ttl_ns.min(record.ttl_ms.saturating_mul(1_000_000));
                sample.stale = !sample_is_fresh(&sample, at);
                sample
            })
            .collect();
        Some(TelemetryFrame {
            bus_epoch: *bus_epoch,
            frame_seq: *frame_seq,
            published_at_mono_ns: line.at_mono_ns,
            samples,
        })
    }

    /// Latest GPU observations snapshot through `position_ns`, invalidated by any intervening `Gap`.
    pub fn observations_at(&self, position_ns: u64) -> Option<RecordedObservations> {
        let at = self.timestamp(position_ns)?;
        let upper = self
            .observations_and_gaps
            .partition_point(|&index| self.lines[index].at_mono_ns <= at);
        let line = self
            .lines
            .get(*self.observations_and_gaps.get(upper.checked_sub(1)?)?)?;
        let RecordingEvent::GpuObservations { observations } = &line.event else {
            return None;
        };
        Some(RecordedObservations {
            captured_at_mono_ns: line.at_mono_ns,
            observations: (**observations).clone(),
        })
    }

    /// Latest GPU observations snapshot through `position_ns` with cursor-evaluated freshness:
    /// `Ok` readings that have expired (or have a future/unknown collection timestamp) relative
    /// to the clamped cursor are downgraded from `Ok` to `Unavailable` / `UnknownTime` while
    /// preserving their last recorded value and collection timestamp.
    pub fn observations_freshness_at(&self, position_ns: u64) -> Option<RecordedObservations> {
        let at = self.timestamp(position_ns)?;
        let mut recorded = self.observations_at(position_ns)?;
        for device in &mut recorded.observations.devices {
            for reading in &mut device.readings {
                if reading.status == SampleStatus::Ok && !reading_is_fresh(reading, at) {
                    reading.status = if reading.time_basis == TimeBasis::Unknown
                        || reading
                            .collected_at_mono_ns
                            .is_none_or(|collected| collected > at)
                    {
                        SampleStatus::UnknownTime
                    } else {
                        SampleStatus::Unavailable
                    };
                }
            }
        }
        Some(recorded)
    }

    /// Latest state for every standalone stress run observed through `position_ns`.
    /// Non-terminal runs followed by an intervening `Gap` through `position_ns` set
    /// `gap_after = true`; terminal verdicts persist across later gaps.
    pub fn stress_runs_at(&self, position_ns: u64) -> Vec<ReplayedStressRun> {
        let (Some(start), Some(at)) = (self.start_mono_ns(), self.timestamp(position_ns)) else {
            return Vec::new();
        };
        let stress_upper = self
            .stress_events
            .partition_point(|&index| self.lines[index].at_mono_ns <= at);
        if stress_upper == 0 {
            return Vec::new();
        }
        let gap_upper = self
            .gaps
            .partition_point(|&index| self.lines[index].at_mono_ns <= at);
        let last_gap_index = gap_upper.checked_sub(1).map(|pos| self.gaps[pos]);

        let mut latest: BTreeMap<u64, (usize, usize)> = BTreeMap::new();
        for &line_index in &self.stress_events[..stress_upper] {
            if let RecordingEvent::StressStatus { status } = &self.lines[line_index].event {
                latest
                    .entry(status.run_id)
                    .and_modify(|(_, last)| *last = line_index)
                    .or_insert((line_index, line_index));
            }
        }
        let mut ordered: Vec<(usize, usize)> = latest.into_values().collect();
        ordered.sort_unstable_by_key(|&(first, _)| first);
        ordered
            .into_iter()
            .filter_map(|(_, line_index)| {
                let line = &self.lines[line_index];
                let RecordingEvent::StressStatus { status } = &line.event else {
                    return None;
                };
                let gap_after = status.termination_reason.is_none()
                    && last_gap_index.is_some_and(|gap_index| gap_index > line_index);
                Some(ReplayedStressRun {
                    at_mono_ns: line.at_mono_ns,
                    position_ns: line.at_mono_ns - start,
                    status: (**status).clone(),
                    gap_after,
                })
            })
            .collect()
    }

    /// Relative playhead positions (`position_ns` from `start_mono_ns`) of all
    /// `StressStatus` entries in file order, for timeline markers and click-to-seek.
    pub fn stress_event_positions(&self) -> Vec<u64> {
        let Some(start) = self.start_mono_ns() else {
            return Vec::new();
        };
        self.stress_events
            .iter()
            .map(|&index| self.lines[index].at_mono_ns - start)
            .collect()
    }

    /// Source monotonic timestamps (`at_mono_ns`) of all `StressStatus` entries in file order.
    pub fn stress_event_timestamps(&self) -> Vec<u64> {
        self.stress_events
            .iter()
            .map(|&index| self.lines[index].at_mono_ns)
            .collect()
    }

    /// Relative playhead positions (`position_ns` from `start_mono_ns`) of all
    /// `Gap` entries in file order, for timeline markers and gap jump navigation.
    pub fn gap_positions(&self) -> Vec<u64> {
        let Some(start) = self.start_mono_ns() else {
            return Vec::new();
        };
        self.gaps
            .iter()
            .map(|&index| self.lines[index].at_mono_ns - start)
            .collect()
    }

    /// Aggregate summary of recording version, entry counts, duration, and observed GPU bindings.
    pub fn summary(&self) -> ReplaySummary {
        let mut frame_count = 0usize;
        let mut observation_count = 0usize;
        let mut stress_event_count = 0usize;
        let mut gap_count = 0usize;
        let mut safeguard_count = 0usize;
        let mut scanner_count = 0usize;
        let mut devices = BTreeSet::new();
        for line in &self.lines {
            match &line.event {
                RecordingEvent::Frame { .. } => frame_count += 1,
                RecordingEvent::GpuObservations { observations } => {
                    observation_count += 1;
                    for device in &observations.devices {
                        devices.insert(device.binding.clone());
                    }
                }
                RecordingEvent::StressStatus { status } => {
                    stress_event_count += 1;
                    devices.insert(status.binding.clone());
                }
                RecordingEvent::Gap { .. } => gap_count += 1,
                RecordingEvent::Safeguard { .. } => safeguard_count += 1,
                RecordingEvent::Scanner { .. } => scanner_count += 1,
            }
        }
        ReplaySummary {
            version: self.version,
            entry_count: self.lines.len(),
            duration_ns: self.duration_ns(),
            frame_count,
            observation_count,
            stress_event_count,
            gap_count,
            safeguard_count,
            scanner_count,
            devices: devices.into_iter().collect(),
        }
    }
}
