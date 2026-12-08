use crate::{invalid, software_alarm, HidInput, HidInputKind};
use isg_protocol::parse_json;
use serde::{Deserialize, Serialize};
use std::io::{self, BufRead, Read};

pub(crate) const TTL_MS: u64 = 1000;
const TTL_NS: u64 = TTL_MS * 1_000_000;
const MAX_RECORDS: usize = 4096;
const MAX_LINE: usize = 1024;

/// One line of the synthetic passive HID capture format. These timestamps
/// belong to the capture's own clock and are preserved by offline replay.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum HidRecord {
    Input {
        version: u8,
        synthetic: bool,
        at_mono_ns: u64,
        connector: u8,
        input_kind: HidInputKind,
        report: Vec<u8>,
    },
    Disconnect {
        version: u8,
        synthetic: bool,
        at_mono_ns: u64,
    },
}

impl HidRecord {
    pub fn input(at_mono_ns: u64, input: &HidInput) -> io::Result<Self> {
        Ok(Self::Input {
            version: 1,
            synthetic: true,
            at_mono_ns,
            connector: input.connector(),
            input_kind: input.kind(),
            report: input.encode()?,
        })
    }

    pub fn disconnect(at_mono_ns: u64) -> Self {
        Self::Disconnect {
            version: 1,
            synthetic: true,
            at_mono_ns,
        }
    }

    pub fn at_mono_ns(&self) -> u64 {
        match self {
            Self::Input { at_mono_ns, .. } | Self::Disconnect { at_mono_ns, .. } => *at_mono_ns,
        }
    }

    /// Validate the capture header and decode its input. A disconnect has no report.
    pub fn decoded(&self) -> io::Result<Option<HidInput>> {
        match self {
            Self::Input {
                version: 1,
                synthetic: true,
                connector,
                input_kind,
                report,
                ..
            } => {
                let input = HidInput::decode(report)?;
                if input.connector() != *connector || input.kind() != *input_kind {
                    return Err(invalid("HID capture metadata disagrees with report"));
                }
                Ok(Some(input))
            }
            Self::Disconnect {
                version: 1,
                synthetic: true,
                ..
            } => Ok(None),
            _ => Err(invalid("unsupported HID capture version or origin")),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct HidConnectorState {
    pub connector: u8,
    pub currents_ma: [Option<u16>; 6],
    pub current_at_mono_ns: Option<u64>,
    pub current_seq: Option<u64>,
    pub currents_stale: bool,
    pub software_alarm: Option<bool>,
    pub firmware_alarm: Option<bool>,
    pub firmware_at_mono_ns: Option<u64>,
    pub firmware_seq: Option<u64>,
    pub firmware_stale: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct HidObservation {
    pub at_mono_ns: u64,
    pub connected: bool,
    pub connectors: [HidConnectorState; 2],
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct HidReplayReport {
    pub version: u8,
    pub synthetic: bool,
    pub events: Vec<HidObservation>,
}

#[derive(Debug, Default, Clone)]
struct Acquisition<T> {
    value: Option<(u64, u64, T)>,
    unavailable: bool,
}

impl<T: PartialEq> Acquisition<T> {
    fn record(&mut self, at: u64, seq: u64, value: T) -> io::Result<()> {
        if let Some((last_at, _, last_value)) = &self.value {
            if at < *last_at || (at == *last_at && &value != last_value) {
                return Err(invalid("HID collection time regressed or changed contents"));
            }
            if at == *last_at {
                return Ok(());
            }
        }
        self.value = Some((at, seq, value));
        self.unavailable = false;
        Ok(())
    }

    fn stale(&self, now: u64) -> bool {
        self.unavailable
            || self
                .value
                .as_ref()
                .is_none_or(|(at, _, _)| now.checked_sub(*at).is_none_or(|age| age >= TTL_NS))
    }
}

#[derive(Debug, Default, Clone)]
struct ConnectorCache {
    currents: Acquisition<[Option<u16>; 6]>,
    firmware: Acquisition<bool>,
}

#[derive(Debug, Default, Clone)]
pub(crate) struct HidState {
    connectors: [ConnectorCache; 2],
    sequence: u64,
    connected: bool,
}

impl HidState {
    pub(crate) fn input(&mut self, input: HidInput, at: u64) -> io::Result<()> {
        let connector = input.connector();
        let cache = self
            .connectors
            .get_mut(usize::from(connector.saturating_sub(1)))
            .filter(|_| connector > 0)
            .ok_or_else(|| invalid("invalid HID connector"))?;
        self.sequence = self
            .sequence
            .checked_add(1)
            .ok_or_else(|| invalid("HID sequence exhausted"))?;
        match input {
            HidInput::Currents { milliamps, .. } => {
                cache.currents.record(at, self.sequence, milliamps)?
            }
            HidInput::FirmwareAlarm { active, .. } => {
                cache.firmware.record(at, self.sequence, active)?
            }
        }
        self.connected = true;
        Ok(())
    }

    pub(crate) fn disconnect(&mut self) {
        self.connected = false;
        for c in &mut self.connectors {
            c.currents.unavailable = true;
            c.firmware.unavailable = true;
        }
    }

    pub(crate) fn snapshot(&self, now: u64) -> HidObservation {
        let connectors = std::array::from_fn(|i| {
            let c = &self.connectors[i];
            let current = &c.currents.value;
            let firmware = &c.firmware.value;
            let currents_ma = current.map_or([None; 6], |(_, _, value)| value);
            HidConnectorState {
                connector: (i + 1) as u8,
                currents_ma,
                current_at_mono_ns: current.map(|(at, _, _)| at),
                current_seq: current.map(|(_, seq, _)| seq),
                currents_stale: c.currents.stale(now),
                software_alarm: software_alarm(&currents_ma, 12_000, 5_500),
                firmware_alarm: firmware.map(|(_, _, alarm)| alarm),
                firmware_at_mono_ns: firmware.map(|(at, _, _)| at),
                firmware_seq: firmware.map(|(_, seq, _)| seq),
                firmware_stale: c.firmware.stale(now),
            }
        });
        HidObservation {
            at_mono_ns: now,
            connected: self.connected,
            connectors,
        }
    }
}

/// Validated bounded recording with forward playback in the source clock.
#[derive(Debug)]
pub struct HidReplay {
    events: Vec<(u64, Option<HidInput>)>,
    next: usize,
    state: HidState,
    cursor: Option<u64>,
}

impl HidReplay {
    pub fn from_reader(mut reader: impl BufRead) -> io::Result<Self> {
        let mut events = Vec::new();
        let mut line = Vec::new();
        let mut state = HidState::default();
        loop {
            line.clear();
            if (&mut reader)
                .take(MAX_LINE as u64 + 1)
                .read_until(b'\n', &mut line)?
                == 0
            {
                break;
            }
            if line.len() > MAX_LINE || events.len() == MAX_RECORDS {
                return Err(invalid("HID capture size limit exceeded"));
            }
            let row: HidRecord = serde_json::from_value(parse_json(&line, 8)?)?;
            let at = row.at_mono_ns();
            if events.last().is_some_and(|(last, _)| at < *last) {
                return Err(invalid("HID capture events are out of order"));
            }
            let input = row.decoded()?;
            apply(&mut state, at, &input)?;
            events.push((at, input));
        }
        if events.is_empty() {
            return Err(invalid("empty HID capture"));
        }
        Ok(Self {
            events,
            next: 0,
            state: HidState::default(),
            cursor: None,
        })
    }

    pub fn first_mono_ns(&self) -> u64 {
        self.events[0].0
    }

    /// A backward seek reconstructs state from the start. Moving the cursor
    /// without crossing an input never assigns a new collection timestamp.
    pub fn at(&mut self, at_mono_ns: u64) -> io::Result<HidObservation> {
        if self.cursor.is_some_and(|t| at_mono_ns < t) {
            self.next = 0;
            self.state = HidState::default();
        }
        while let Some((at, input)) = self.events.get(self.next) {
            if *at > at_mono_ns {
                break;
            }
            apply(&mut self.state, *at, input)?;
            self.next += 1;
        }
        self.cursor = Some(at_mono_ns);
        Ok(self.state.snapshot(at_mono_ns))
    }
}

fn apply(state: &mut HidState, at: u64, input: &Option<HidInput>) -> io::Result<()> {
    match input {
        Some(input) => state.input(input.clone(), at),
        None => {
            state.disconnect();
            Ok(())
        }
    }
}

pub fn verify_hid_replay(reader: impl BufRead) -> io::Result<HidReplayReport> {
    let replay = HidReplay::from_reader(reader)?;
    let mut state = HidState::default();
    let mut events = Vec::with_capacity(replay.events.len());
    for (at, input) in replay.events {
        apply(&mut state, at, &input)?;
        events.push(state.snapshot(at));
    }
    Ok(HidReplayReport {
        version: 1,
        synthetic: true,
        events,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    fn fixture() -> Vec<u8> {
        let mut data = Vec::new();
        for r in [
            HidRecord::input(
                10,
                &HidInput::Currents {
                    connector: 1,
                    milliamps: [Some(12_001); 6],
                },
            )
            .unwrap(),
            HidRecord::input(
                11,
                &HidInput::FirmwareAlarm {
                    connector: 2,
                    active: true,
                },
            )
            .unwrap(),
            HidRecord::disconnect(20),
            HidRecord::input(
                21,
                &HidInput::FirmwareAlarm {
                    connector: 2,
                    active: false,
                },
            )
            .unwrap(),
        ] {
            serde_json::to_writer(&mut data, &r).unwrap();
            data.push(b'\n');
        }
        data
    }

    #[test]
    fn disconnect_and_reconnection_age_each_group_independently() {
        let data = fixture();
        let report = verify_hid_replay(Cursor::new(&data)).unwrap();
        let first = &report.events[0].connectors[0];
        assert_eq!(
            (first.software_alarm, first.firmware_alarm),
            (Some(true), None)
        );
        let lost = &report.events[2];
        assert!(!lost.connected);
        assert_eq!(lost.connectors[0].current_at_mono_ns, Some(10));
        assert!(lost.connectors[0].currents_stale);
        assert_eq!(lost.connectors[1].firmware_alarm, Some(true));
        let mut replay = HidReplay::from_reader(Cursor::new(data)).unwrap();
        let fresh = replay.at(21).unwrap();
        assert!(fresh.connected && fresh.connectors[0].currents_stale);
        assert!(!fresh.connectors[1].firmware_stale);
        assert!(!replay.at(21 + TTL_NS - 1).unwrap().connectors[1].firmware_stale);
        assert!(replay.at(21 + TTL_NS).unwrap().connectors[1].firmware_stale);
        assert_eq!(replay.at(10).unwrap(), report.events[0]);
        assert!(!replay.at(9).unwrap().connected);
    }
    #[test]
    fn malformed_unbounded_or_mislabeled_captures_are_rejected() {
        let text = String::from_utf8(fixture()).unwrap();
        for bad in [
            text.replacen("\"connector\":1", "\"connector\":2", 1),
            text.replacen("\"synthetic\":true", "\"synthetic\":false", 1),
            text.replacen("\"version\":1", "\"version\":1,\"version\":1", 1),
            text.replacen("\"version\":1", "\"version\":1,\"unexpected\":1", 1),
            text.replacen("\"at_mono_ns\":10", "\"at_mono_ns\":12", 1),
            " ".repeat(MAX_LINE + 1),
            String::new(),
        ] {
            assert!(HidReplay::from_reader(Cursor::new(bad)).is_err());
        }
    }
}
