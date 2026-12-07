use crate::service::{filter_telemetry, Service};
use isg_protocol::*;
use std::collections::{BTreeMap, VecDeque};

// A client may retry a recently issued cursor. Both limits apply even if it
// stops polling while the bus continues publishing.
const RETAINED_CURSORS: usize = 8;
const MAX_FRAME_AGE: u64 = 128;

pub(crate) struct DeltaSnapshot {
    device: Option<PciBdf>,
    identities: Vec<DeviceIdentity>,
    frame: TelemetryFrame,
}

impl Service {
    pub(crate) fn delta_snapshot(&mut self, device: Option<PciBdf>) -> IsgResult<DeltaSnapshot> {
        let devices = match &device {
            Some(bdf) => vec![self.cap(bdf)?],
            None => self.selected(None)?,
        };
        let mut identities: Vec<_> = devices.into_iter().map(|c| c.identity).collect();
        identities.sort_by(|a, b| a.bdf.cmp(&b.bdf));
        let mut frame = self.snapshot_at(self.bound_now()?);
        if let Some(bdf) = &device {
            filter_telemetry(&mut frame, &identities[0], &self.source_keys(bdf));
        }
        Ok(DeltaSnapshot {
            device,
            identities,
            frame,
        })
    }
}

impl DeltaSnapshot {
    fn cursor(&self) -> TelemetryCursor {
        TelemetryCursor {
            bus_epoch: self.frame.bus_epoch,
            frame_seq: self.frame.frame_seq,
        }
    }
}

/// Owned by one accepted socket and dropped when that connection ends.
#[derive(Default)]
pub(crate) struct DeltaWindow {
    history: VecDeque<DeltaSnapshot>,
}

impl DeltaWindow {
    pub(crate) fn select(&mut self, device: &Option<PciBdf>) {
        if self.history.back().is_some_and(|old| &old.device != device) {
            self.history.clear();
        }
    }

    pub(crate) fn respond(
        &mut self,
        requested: Option<TelemetryCursor>,
        current: &DeltaSnapshot,
    ) -> TelemetryDelta {
        if self.history.back().is_some_and(|old| {
            old.device != current.device
                || old.identities != current.identities
                || old.frame.bus_epoch != current.frame.bus_epoch
        }) {
            self.history.clear();
        }
        let cursor = current.cursor();
        let previous = requested.and_then(|c| {
            self.history.iter().find(|old| {
                old.cursor() == c
                    && cursor
                        .frame_seq
                        .checked_sub(c.frame_seq)
                        .is_some_and(|age| age <= MAX_FRAME_AGE)
            })
        });
        let (samples, removed) = if let Some(previous) = previous {
            let mut old: BTreeMap<_, _> =
                previous.frame.samples.iter().map(|s| (&s.key, s)).collect();
            let changed = current
                .frame
                .samples
                .iter()
                .filter(|s| old.remove(&s.key) != Some(*s))
                .cloned()
                .collect();
            (changed, old.into_keys().cloned().collect())
        } else {
            (current.frame.samples.clone(), Vec::new())
        };
        TelemetryDelta {
            cursor,
            reset: previous.is_none(),
            published_at_mono_ns: current.frame.published_at_mono_ns,
            samples,
            removed,
        }
    }

    pub(crate) fn issued(&mut self, current: DeltaSnapshot) {
        if self.history.len() == RETAINED_CURSORS {
            self.history.pop_front();
        }
        self.history.push_back(current);
    }
}
