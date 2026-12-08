//! Synthetic passive PSU input streams shared by the CLI and equipment injection.
use crate::sensors::{HidPacket, HidReport, Psu, PSU_ID};
use isg_plugin_sdk::{HidInput, HidRecord};
use isg_protocol::{ErrorKind, IsgError, IsgResult, SampleStatus};
use std::io::{self, Write};

#[derive(Debug, Clone, Copy, clap::ValueEnum)]
pub enum HidScenario {
    Normal,
    SinglePinOvercurrent,
    SixPinImbalance,
    Disconnect,
}

fn currents(connector: u8, pins: [u16; 6]) -> HidInput {
    HidInput::Currents {
        connector,
        milliamps: pins.map(Some),
    }
}

/// Connector 2 stays healthy while connector 1 changes; firmware alarm captures
/// are independent of currents. All times are in the synthetic source clock.
pub fn records(scenario: HidScenario) -> io::Result<Vec<HidRecord>> {
    let mut result = Vec::new();
    for (connector, pins) in [(1, [6200, 6250, 6100, 6200, 6300, 6150]), (2, [4000; 6])] {
        result.push(HidRecord::input(0, &currents(connector, pins))?);
        result.push(HidRecord::input(
            0,
            &HidInput::FirmwareAlarm {
                connector,
                active: false,
            },
        )?);
    }
    let pins = match scenario {
        HidScenario::Normal | HidScenario::Disconnect => [6500, 7000, 8000, 9500, 11000, 12000],
        HidScenario::SinglePinOvercurrent => [12_001, 10_000, 10_000, 10_000, 10_000, 10_000],
        HidScenario::SixPinImbalance => [4000, 5400, 6300, 7300, 8300, 9501],
    };
    result.push(HidRecord::input(100_000_000, &currents(1, pins))?);
    if matches!(scenario, HidScenario::Disconnect) {
        result.push(HidRecord::disconnect(125_000_000));
    }
    Ok(result)
}

pub fn write_capture(scenario: HidScenario, mut writer: impl Write) -> io::Result<()> {
    for record in records(scenario)? {
        serde_json::to_writer(&mut writer, &record)?;
        writer.write_all(b"\n")?;
    }
    writer.flush()
}

impl Psu {
    pub(crate) fn passive_input(&mut self, record: &HidRecord, now: u64) -> IsgResult<()> {
        let at = record.at_mono_ns();
        let input = record
            .decoded()
            .map_err(|e| IsgError::invalid(e.to_string()))?;
        if at > now || self.passive_at.is_some_and(|old| at < old) {
            return Err(IsgError::new(
                ErrorKind::Stale,
                "passive HID clock is out of order",
            ));
        }
        if self.serial != PSU_ID {
            return Err(IsgError::new(
                ErrorKind::Unavailable,
                "unexpected passive PSU identity",
            ));
        }
        let Some(input) = input else {
            self.online = false;
            self.passive_disconnected = true;
            self.passive_at = Some(at);
            for c in self.connectors.values_mut() {
                for source in &mut c.streams {
                    source.status = SampleStatus::Unavailable;
                }
            }
            return Ok(());
        };
        let connector = format!("c{}", input.connector() - 1);
        let (slot, report) = match input {
            HidInput::Currents { milliamps, .. } => (
                0,
                HidReport::Currents {
                    pins_ma: milliamps.map(|v| v.map(u32::from)).into(),
                },
            ),
            HidInput::FirmwareAlarm { active, .. } => (1, HidReport::FirmwareAlarm { active }),
        };
        let c = self
            .connectors
            .get(&connector)
            .ok_or_else(|| IsgError::invalid("unknown PSU connector"))?;
        if let Some(last) = &c.last_passive_input[slot] {
            if last.at_mono_ns() == at {
                return if last == record {
                    Ok(())
                } else {
                    Err(IsgError::new(
                        ErrorKind::Stale,
                        "passive HID contents changed at the same collection time",
                    ))
                };
            }
        }
        let reconnected = self.passive_disconnected;
        if reconnected && self.passive_at.is_some_and(|last| at <= last) {
            return Err(IsgError::new(
                ErrorKind::Stale,
                "reconnection needs a new passive acquisition",
            ));
        }
        if !self.online && !reconnected {
            return Err(IsgError::new(
                ErrorKind::Unavailable,
                "passive PSU disconnected",
            ));
        }
        let seq = c.report_sequences[slot]
            .checked_add(1)
            .ok_or_else(|| IsgError::invalid("HID sequence exhausted"))?;
        // Apply the existing equipment validations before publishing the new epoch.
        let mut next = self.clone();
        if reconnected {
            next.epoch = next
                .epoch
                .checked_add(1)
                .ok_or_else(|| IsgError::invalid("HID epoch exhausted"))?;
            next.online = true;
            next.passive_disconnected = false;
        }
        let packet = HidPacket {
            connector: connector.clone(),
            provider_epoch: next.epoch,
            serial: PSU_ID.into(),
            seq,
            collected_at_ms: at / 1_000_000,
            report,
        };
        next.report_at(&packet, at, now)?;
        next.passive_at = Some(at);
        next.connectors
            .get_mut(&connector)
            .unwrap()
            .last_passive_input[slot] = Some(record.clone());
        *self = next;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::machine::{Actor, Machine};
    use crate::Program;

    #[test]
    fn live_input_uses_the_decoder_and_only_bound_fresh_connector_reports_reach_the_gpu() {
        let mut m = Machine::new("modern-pair", 570).unwrap();
        let id = m.devices[0].identity.clone();
        let events = records(HidScenario::Disconnect).unwrap();
        let actor = Actor::default();
        for record in &events {
            m.now_ns = record.at_mono_ns();
            m.program(
                &id.bdf,
                &Program::PassiveHid {
                    record: record.clone(),
                },
                &actor,
            )
            .unwrap();
        }
        let frame = m.psu(&id.bdf, Some("c0")).unwrap().unwrap();
        assert_eq!(frame.pins_ma[5], Some(12_000));
        assert_eq!(frame.currents_at_ns, Some(100_000_000));
        assert_eq!(frame.alarm_at_ns, Some(0));
        assert!(frame.currents_stale && frame.alarm_stale);
        assert!(m.psu(&id.bdf, Some("c1")).unwrap().is_none());
        let read = |m: &mut Machine| {
            m.readings(&id.bdf, 1)
                .unwrap()
                .into_iter()
                .find(|r| r.key.channel_id == "c0.pin1")
                .unwrap()
        };
        let before = read(&mut m);
        let new_at = 201_000_007;
        let input = HidRecord::input(new_at, &currents(1, [7000; 6])).unwrap();
        m.now_ns = new_at;
        m.psu.passive_input(&input, new_at).unwrap();
        let after = read(&mut m);
        assert!(after.sample_seq > before.sample_seq);
        assert_eq!(after.collected_at_mono_ns, Some(new_at));
        m.psu.passive_input(&input, new_at).unwrap();
        assert_eq!(read(&mut m).sample_seq, after.sample_seq);
        let conflicting = HidRecord::input(new_at, &currents(1, [7100; 6])).unwrap();
        assert!(m.psu.passive_input(&conflicting, new_at).is_err());
        assert_eq!(read(&mut m).value, Some(7.0));
        let frame = m.psu(&id.bdf, Some("c0")).unwrap().unwrap();
        assert!(!frame.currents_stale && frame.alarm_stale);
    }
}
