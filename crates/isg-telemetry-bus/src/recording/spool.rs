use crate::replay::{io_error, MAX_LINES, MAX_LINE_BYTES};
use isg_protocol::{IsgError, IsgResult, RecordingEvent, RecordingLine};
use std::collections::VecDeque;
use std::fs::File;
use std::io::{Read, Seek, SeekFrom, Write};

// A serialized gap with two maximum-width u64 fields always fits this reserve.
pub(super) const GAP_RESERVE: u64 = 128;

struct Entry {
    bytes: u32,
    at: u64,
    gap: Option<u64>,
}

pub(super) struct Spool {
    file: File,
    max: u64,
    version: u32,
    entries: VecDeque<Entry>,
    pub(super) bytes: u64,
    pub(super) last_ns: u64,
}

fn encode(line: &RecordingLine) -> IsgResult<Vec<u8>> {
    let mut bytes = serde_json::to_vec(line).map_err(|e| IsgError::invalid(e.to_string()))?;
    bytes.push(b'\n');
    Ok(bytes)
}

pub(super) fn gap(version: u32, at: u64, dropped: u64) -> RecordingLine {
    RecordingLine {
        version,
        at_mono_ns: at,
        event: RecordingEvent::Gap { dropped },
    }
}

impl Spool {
    pub(super) fn new(file: File, max: u64, version: u32) -> Self {
        Self {
            file,
            max,
            version,
            entries: VecDeque::new(),
            bytes: 0,
            last_ns: 0,
        }
    }

    /// Shift a suffix toward the start. Reading into a separate block handles
    /// overlapping regions without a second file or a transient disk overshoot.
    fn shift(&mut self, mut src: u64, mut dst: u64) -> IsgResult<()> {
        let mut block = [0u8; 32 * 1024];
        while src < self.bytes {
            let len = (self.bytes - src).min(block.len() as u64) as usize;
            self.file.seek(SeekFrom::Start(src)).map_err(io_error)?;
            self.file.read_exact(&mut block[..len]).map_err(io_error)?;
            self.file.seek(SeekFrom::Start(dst)).map_err(io_error)?;
            self.file.write_all(&block[..len]).map_err(io_error)?;
            src += len as u64;
            dst += len as u64;
        }
        self.bytes = dst;
        self.file.set_len(dst).map_err(io_error)?;
        self.file.seek(SeekFrom::Start(dst)).map_err(io_error)?;
        Ok(())
    }

    /// Evict whole oldest entries in batches; a leading gap describes exactly
    /// the omitted history, including loss previously represented by older gaps.
    fn rotate(&mut self, incoming: u64, at: u64) -> IsgResult<u64> {
        if self.bytes + incoming <= self.max && self.entries.len() < MAX_LINES {
            return Ok(0);
        }
        let trim_bytes = if self.bytes + incoming > self.max {
            self.bytes / 2
        } else {
            0
        };
        let trim_count = if self.entries.len() >= MAX_LINES {
            MAX_LINES / 2
        } else {
            0
        };
        let (mut removed, mut omitted, mut evicted, mut count) = (0u64, 0u64, 0u64, 0usize);
        while removed < GAP_RESERVE
            || removed < trim_bytes
            || count < trim_count
            || self.bytes - removed + incoming + GAP_RESERVE > self.max
        {
            let Some(item) = self.entries.pop_front() else {
                break;
            };
            removed += u64::from(item.bytes);
            omitted = omitted.saturating_add(item.gap.unwrap_or(1));
            evicted += u64::from(item.gap.is_none());
            count += 1;
        }
        let first_at = self.entries.front().map_or(at, |entry| entry.at);
        let marker = encode(&gap(self.version, first_at, omitted))?;
        debug_assert!(self.entries.is_empty() || marker.len() as u64 <= removed);
        self.file.seek(SeekFrom::Start(0)).map_err(io_error)?;
        self.file.write_all(&marker).map_err(io_error)?;
        self.shift(removed, marker.len() as u64)?;
        self.entries.push_front(Entry {
            bytes: marker.len() as u32,
            at: first_at,
            gap: Some(omitted),
        });
        Ok(evicted)
    }

    /// None means the individual line cannot fit. The caller emits a gap.
    pub(super) fn append(&mut self, line: &RecordingLine) -> IsgResult<Option<u64>> {
        let bytes = encode(line)?;
        if bytes.len() > MAX_LINE_BYTES || bytes.len() as u64 + GAP_RESERVE > self.max {
            return Ok(None);
        }
        let evicted = self.rotate(bytes.len() as u64, line.at_mono_ns)?;
        self.file.write_all(&bytes).map_err(io_error)?;
        self.bytes += bytes.len() as u64;
        self.last_ns = line.at_mono_ns;
        self.entries.push_back(Entry {
            bytes: bytes.len() as u32,
            at: self.last_ns,
            gap: match line.event {
                RecordingEvent::Gap { dropped } => Some(dropped),
                _ => None,
            },
        });
        Ok(Some(evicted))
    }

    pub(super) fn finish(self) -> IsgResult<()> {
        self.file.sync_all().map_err(io_error)
    }
}
