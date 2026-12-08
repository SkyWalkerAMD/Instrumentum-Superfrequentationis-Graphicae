use crate::{sample_is_fresh, MAX_RECORD_BYTES};
use isg_protocol::{ErrorKind, IsgError, IsgResult, RecordingEvent, RecordingLine, TelemetryFrame};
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

pub(crate) fn visit(file: File, mut accept: impl FnMut(RecordingLine)) -> IsgResult<()> {
    let mut reader = BufReader::new(file);
    let mut row = Vec::new();
    let mut bytes = 0;
    let mut count = 0;
    let mut clock = 0;
    loop {
        row.clear();
        let n = (&mut reader)
            .take(MAX_LINE_BYTES as u64 + 1)
            .read_until(b'\n', &mut row)
            .map_err(io_error)?;
        if n == 0 {
            return Ok(());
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
        if line.version != 1 || line.at_mono_ns < clock {
            return Err(IsgError::invalid(
                "invalid recording version or regressing clock",
            ));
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

/// Local, read-only timeline. Its times are always in the recorded clock domain.
#[derive(Debug)]
pub struct Replay {
    lines: Vec<RecordingLine>,
    // A gap invalidates the preceding snapshot. Index both for cheap random access.
    frames_and_gaps: Vec<usize>,
}

impl Replay {
    pub fn open(path: impl AsRef<Path>) -> IsgResult<Self> {
        let mut timeline = Self {
            lines: Vec::new(),
            frames_and_gaps: Vec::new(),
        };
        visit(open_regular(path.as_ref())?, |line| {
            if matches!(
                line.event,
                RecordingEvent::Frame { .. } | RecordingEvent::Gap { .. }
            ) {
                timeline.frames_and_gaps.push(timeline.lines.len());
            }
            timeline.lines.push(line);
        })?;
        Ok(timeline)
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

    fn timestamp(&self, position_ns: u64) -> Option<u64> {
        Some(self.lines.first()?.at_mono_ns + position_ns.min(self.duration_ns()))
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
}
