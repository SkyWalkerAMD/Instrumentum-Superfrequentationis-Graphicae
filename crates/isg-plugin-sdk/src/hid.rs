use crate::invalid;
use serde::{Deserialize, Serialize};
use std::io;

/// Independent, vendor-defined HID application with two input reports.
/// Report 1 carries 14 payload bytes, report 2 carries two. The descriptor
/// is matched byte for byte before enabling the live decoder.
pub const PASSIVE_DESCRIPTOR: &[u8] = &[
    0x06, 0x00, 0xff, // Usage Page (vendor-defined)
    0x09, 0x01, 0xa1, 0x01, // Usage, Collection (Application)
    0x15, 0x00, 0x26, 0xff, 0x00, // Logical Minimum and Maximum
    0x75, 0x08, // Report Size (8)
    0x85, 0x01, 0x95, 0x0e, 0x09, 0x02, 0x81, 0x02, // Report 1 Input
    0x85, 0x02, 0x95, 0x02, 0x09, 0x03, 0x81, 0x02, // Report 2 Input
    0xc0, // End Collection
];

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HidInputKind {
    Currents,
    FirmwareAlarm,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HidInput {
    Currents {
        connector: u8,
        milliamps: [Option<u16>; 6],
    },
    FirmwareAlarm {
        connector: u8,
        active: bool,
    },
}

/// A passive decoder receives bytes already delivered by a bound input node.
pub trait InputDecoder {
    fn accepts_descriptor(&self, descriptor: &[u8]) -> bool;
    fn decode(&self, report: &[u8]) -> io::Result<HidInput>;
}

#[derive(Debug, Default)]
pub struct PassiveV1;

impl InputDecoder for PassiveV1 {
    fn accepts_descriptor(&self, descriptor: &[u8]) -> bool {
        descriptor == PASSIVE_DESCRIPTOR
    }

    fn decode(&self, report: &[u8]) -> io::Result<HidInput> {
        let (&report_id, rest) = report
            .split_first()
            .ok_or_else(|| invalid("empty HID input"))?;
        let (&connector, data) = rest
            .split_first()
            .ok_or_else(|| invalid("missing connector"))?;
        check_connector(connector)?;
        match (report_id, data) {
            (1, [mask, values @ ..]) if *mask < 64 && values.len() == 12 => {
                let mut milliamps = [None; 6];
                for (i, (slot, bytes)) in milliamps
                    .iter_mut()
                    .zip(values.as_chunks::<2>().0)
                    .enumerate()
                {
                    let current = u16::from_le_bytes(*bytes);
                    if mask & (1 << i) != 0 {
                        *slot = Some(current);
                    } else if current != 0 {
                        return Err(invalid("unused current must have zero payload"));
                    }
                }
                Ok(HidInput::Currents {
                    connector,
                    milliamps,
                })
            }
            (2, [flag @ (0 | 1)]) => Ok(HidInput::FirmwareAlarm {
                connector,
                active: *flag == 1,
            }),
            _ => Err(invalid("unsupported or malformed passive input report")),
        }
    }
}

fn check_connector(connector: u8) -> io::Result<()> {
    if !(1..=2).contains(&connector) {
        return Err(invalid("connector must be 1 or 2"));
    }
    Ok(())
}

impl HidInput {
    pub fn connector(&self) -> u8 {
        match self {
            Self::Currents { connector, .. } | Self::FirmwareAlarm { connector, .. } => *connector,
        }
    }

    pub fn kind(&self) -> HidInputKind {
        match self {
            Self::Currents { .. } => HidInputKind::Currents,
            Self::FirmwareAlarm { .. } => HidInputKind::FirmwareAlarm,
        }
    }

    /// Encode a synthetic capture record. The live adapter only reads reports.
    pub fn encode(&self) -> io::Result<Vec<u8>> {
        let connector = self.connector();
        check_connector(connector)?;
        match self {
            Self::Currents { milliamps, .. } => {
                let mut report = vec![1, connector, 0];
                for (i, value) in milliamps.iter().enumerate() {
                    if value.is_some() {
                        report[2] |= 1 << i;
                    }
                    report.extend_from_slice(&value.unwrap_or(0).to_le_bytes());
                }
                Ok(report)
            }
            Self::FirmwareAlarm { active, .. } => Ok(vec![2, connector, u8::from(*active)]),
        }
    }

    pub fn decode(report: &[u8]) -> io::Result<Self> {
        PassiveV1.decode(report)
    }
}

/// Display predicate for one acquisition on one connector. An entirely
/// missing acquisition is unknown. Values equal to a limit are normal.
pub fn software_alarm(
    pins: &[Option<u16>; 6],
    pin_limit_ma: u16,
    spread_limit_ma: u16,
) -> Option<bool> {
    let mut valid = pins.iter().flatten().copied();
    let first = valid.next()?;
    let (min, max) = valid.fold((first, first), |(min, max), v| (min.min(v), max.max(v)));
    Some(max > pin_limit_ma || max - min > spread_limit_ma)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn reports_validate_length_flags_connector_and_absent_slots() {
        let input = HidInput::Currents {
            connector: 2,
            milliamps: [Some(0), None, Some(0x1234), Some(u16::MAX), None, Some(9)],
        };
        let bytes = input.encode().unwrap();
        assert_eq!(&bytes[..9], &[1, 2, 45, 0, 0, 0, 0, 0x34, 0x12]);
        assert_eq!(HidInput::decode(&bytes).unwrap(), input);
        for (index, change) in [(0, 0), (1, 3), (2, 64), (5, 1)] {
            let mut bad = bytes.clone();
            bad[index] = change;
            assert!(HidInput::decode(&bad).is_err());
        }
        assert!(HidInput::decode(&bytes[..14]).is_err());
        assert!(HidInput::decode(&[2, 1, 2]).is_err());
        assert!(HidInput::decode(&[2, 1, 1, 0]).is_err());
        assert!(!PassiveV1.accepts_descriptor(&PASSIVE_DESCRIPTOR[..20]));
        assert!(PassiveV1.accepts_descriptor(PASSIVE_DESCRIPTOR));
        for active in [false, true] {
            let fw = HidInput::FirmwareAlarm {
                connector: 1,
                active,
            };
            assert_eq!(HidInput::decode(&fw.encode().unwrap()).unwrap(), fw);
        }
    }
    #[test]
    fn software_alarm_is_strict_and_distinguishes_missing_from_zero() {
        let alarm = |pins| software_alarm(&pins, 12_000, 5_500);
        assert_eq!(alarm([None; 6]), None);
        assert_eq!(alarm([Some(0); 6]), Some(false));
        assert_eq!(alarm([Some(12_000); 6]), Some(false));
        assert_eq!(alarm([Some(12_001); 6]), Some(true));
        assert_eq!(
            alarm([Some(5000), Some(10_500), None, None, None, None]),
            Some(false)
        );
        assert_eq!(
            alarm([Some(5000), Some(10_501), None, None, None, None]),
            Some(true)
        );
    }
}
