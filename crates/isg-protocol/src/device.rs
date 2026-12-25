use serde::{Deserialize, Serialize};
use std::{fmt, str::FromStr};

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct PciBdf(String);

impl FromStr for PciBdf {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let invalid = || "expected PCI domain:bus:device.function".to_owned();
        let (domain, rest) = s.split_once(':').ok_or_else(invalid)?;
        let (bus, rest) = rest.split_once(':').ok_or_else(invalid)?;
        let (slot, function) = rest.split_once('.').ok_or_else(invalid)?;
        if !matches!(domain.len(), 4 | 8)
            || bus.len() != 2
            || slot.len() != 2
            || function.len() != 1
            || ![domain, bus, slot, function]
                .iter()
                .all(|v| v.bytes().all(|b| b.is_ascii_hexdigit()))
        {
            return Err(invalid());
        }
        let domain = u32::from_str_radix(domain, 16).map_err(|_| invalid())?;
        let bus = u8::from_str_radix(bus, 16).map_err(|_| invalid())?;
        let slot = u8::from_str_radix(slot, 16).map_err(|_| invalid())?;
        let function = u8::from_str_radix(function, 16).map_err(|_| invalid())?;
        if slot > 31 || function > 7 {
            return Err(invalid());
        }
        let width = if domain <= u32::from(u16::MAX) { 4 } else { 8 };
        Ok(Self(format!(
            "{domain:0width$x}:{bus:02x}:{slot:02x}.{function:x}"
        )))
    }
}

impl TryFrom<String> for PciBdf {
    type Error = String;
    fn try_from(input: String) -> Result<Self, Self::Error> {
        input.parse()
    }
}
impl From<PciBdf> for String {
    fn from(bdf: PciBdf) -> Self {
        bdf.0
    }
}
impl fmt::Display for PciBdf {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}
impl PciBdf {
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DeviceIdentity {
    pub bdf: PciBdf,
    pub uuid: String,
    pub name: String,
    pub generation: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ClockDomain {
    Graphics,
    Memory,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OffsetApi {
    ClockOffsets,
    LegacyVfOffset,
}

/// Request-time selection. Device capabilities and stored writes use a concrete scope.
pub const AUTO_CLOCK_PSTATE: u32 = u32::MAX - 1;

pub const fn automatic_clock_pstate() -> u32 {
    AUTO_CLOCK_PSTATE
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OffsetCaps {
    pub domain: ClockDomain,
    pub pstate: u32,
    pub api: OffsetApi,
    pub min_mhz: i32,
    pub max_mhz: i32,
    pub current_mhz: i32,
    pub step_mhz: Option<u32>,
    pub write_support: WriteSupport,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WriteSupport {
    ReadOnly,
    Untested,
    Verified,
    Denied,
    Unsupported,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PowerCaps {
    pub min_mw: u32,
    pub max_mw: u32,
    pub default_mw: u32,
    pub step_mw: Option<u32>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClockRange {
    pub min_mhz: u32,
    pub max_mhz: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FanCaps {
    pub index: u32,
    pub min_percent: u8,
    pub max_percent: u8,
    pub manual: bool,
    pub restore_auto: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeviceCaps {
    pub identity: DeviceIdentity,
    pub driver: String,
    pub offsets: Vec<OffsetCaps>,
    pub power: Option<PowerCaps>,
    pub locked_clocks: Option<ClockRange>,
    pub fans: Vec<FanCaps>,
    pub temperature_limit_c: Option<[i32; 2]>,
    pub locked_clock_step_mhz: Option<u32>,
    pub locked_clock_readback: bool,
    pub capabilities: std::collections::BTreeMap<String, String>,
}

impl DeviceCaps {
    pub fn resolve_offset_pstate(&self, domain: ClockDomain, requested: u32) -> IsgResult<u32> {
        if requested != AUTO_CLOCK_PSTATE {
            return Ok(requested);
        }
        let getter = self
            .capabilities
            .get("nvml.clock_offsets.getter")
            .map(String::as_str);
        let has_scope = |api, pstate| {
            self.offsets
                .iter()
                .any(|item| item.domain == domain && item.api == api && item.pstate == pstate)
        };
        if getter == Some("available") || has_scope(OffsetApi::ClockOffsets, 0) {
            return Ok(0);
        }
        if getter == Some("symbol_missing") && has_scope(OffsetApi::LegacyVfOffset, u32::MAX) {
            return Ok(u32::MAX);
        }
        Err(IsgError::unsupported(
            "cannot establish an automatic clock-offset scope for this domain",
        ))
    }

    pub fn resolve_clock_setting(&self, setting: &Setting) -> IsgResult<Setting> {
        match *setting {
            Setting::ClockOffset {
                domain,
                pstate,
                mhz,
            } => Ok(Setting::ClockOffset {
                domain,
                pstate: self.resolve_offset_pstate(domain, pstate)?,
                mhz,
            }),
            _ => Ok(setting.clone()),
        }
    }

    pub fn matches_readback(&self, requested: &Setting, actual: &Setting) -> bool {
        if requested.field() != actual.field() {
            return false;
        }
        let (difference, quantum) = match (requested, actual) {
            (Setting::PowerLimit { mw }, Setting::PowerLimit { mw: got }) => {
                let Some(power) = &self.power else {
                    return false;
                };
                if !(power.min_mw..=power.max_mw).contains(got) {
                    return false;
                }
                (mw.abs_diff(*got), power.step_mw)
            }
            (
                Setting::ClockOffset {
                    domain,
                    pstate,
                    mhz,
                },
                Setting::ClockOffset { mhz: got, .. },
            ) => {
                let api = if *pstate == u32::MAX {
                    OffsetApi::LegacyVfOffset
                } else {
                    OffsetApi::ClockOffsets
                };
                let Some(offset) = self
                    .offsets
                    .iter()
                    .find(|o| o.domain == *domain && o.pstate == *pstate && o.api == api)
                else {
                    return false;
                };
                if !(offset.min_mhz..=offset.max_mhz).contains(got) {
                    return false;
                }
                (mhz.abs_diff(*got), offset.step_mhz)
            }
            _ => return requested == actual,
        };
        u64::from(difference) * 2 <= u64::from(quantum.unwrap_or(0))
    }
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum Field {
    PowerLimit,
    TemperatureLimit,
    ClockOffset { domain: ClockDomain, pstate: u32 },
    LockedClocks,
    Fan { index: u32 },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum Setting {
    PowerLimit {
        mw: u32,
    },
    TemperatureLimit {
        c: i32,
    },
    ClockOffset {
        domain: ClockDomain,
        #[serde(default = "automatic_clock_pstate")]
        pstate: u32,
        mhz: i32,
    },
    LockedClocks {
        range: Option<ClockRange>,
    },
    Fan {
        index: u32,
        percent: Option<u8>,
    },
}
impl Setting {
    pub fn field(&self) -> Field {
        match *self {
            Self::PowerLimit { .. } => Field::PowerLimit,
            Self::TemperatureLimit { .. } => Field::TemperatureLimit,
            Self::ClockOffset { domain, pstate, .. } => Field::ClockOffset { domain, pstate },
            Self::LockedClocks { .. } => Field::LockedClocks,
            Self::Fan { index, .. } => Field::Fan { index },
        }
    }
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ErrorKind {
    Invalid,
    Unsupported,
    Permission,
    Unavailable,
    DeviceLost,
    Conflict,
    Timeout,
    Stale,
    Readback,
    Io,
    Internal,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, thiserror::Error)]
#[error("{kind:?}: {message}")]
pub struct IsgError {
    pub kind: ErrorKind,
    pub message: String,
}
impl IsgError {
    pub fn new(kind: ErrorKind, msg: impl Into<String>) -> Self {
        Self {
            kind,
            message: msg.into(),
        }
    }
    pub fn invalid(msg: impl Into<String>) -> Self {
        Self::new(ErrorKind::Invalid, msg)
    }
    pub fn unsupported(msg: impl Into<String>) -> Self {
        Self::new(ErrorKind::Unsupported, msg)
    }
}
pub type IsgResult<T> = Result<T, IsgError>;

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;

    fn sample_caps(
        power_step: Option<u32>,
        offset_step: Option<u32>,
        legacy_step: Option<u32>,
    ) -> DeviceCaps {
        DeviceCaps {
            identity: DeviceIdentity {
                bdf: "0000:21:00.0".parse().unwrap(),
                uuid: "GPU-00000000-0000-4000-8000-00000000000a".into(),
                name: "Fixture GPU".into(),
                generation: 1,
            },
            driver: "570.00".into(),
            offsets: vec![
                OffsetCaps {
                    domain: ClockDomain::Graphics,
                    pstate: 0,
                    api: OffsetApi::ClockOffsets,
                    min_mhz: -200,
                    max_mhz: 200,
                    current_mhz: 0,
                    step_mhz: offset_step,
                    write_support: WriteSupport::Untested,
                },
                OffsetCaps {
                    domain: ClockDomain::Memory,
                    pstate: u32::MAX,
                    api: OffsetApi::LegacyVfOffset,
                    min_mhz: -500,
                    max_mhz: 500,
                    current_mhz: 0,
                    step_mhz: legacy_step,
                    write_support: WriteSupport::Untested,
                },
            ],
            power: Some(PowerCaps {
                min_mw: 100_000,
                max_mw: 300_000,
                default_mw: 240_000,
                step_mw: power_step,
            }),
            locked_clocks: Some(ClockRange {
                min_mhz: 300,
                max_mhz: 2100,
            }),
            fans: vec![FanCaps {
                index: 0,
                min_percent: 30,
                max_percent: 100,
                manual: true,
                restore_auto: true,
            }],
            temperature_limit_c: Some([65, 90]),
            locked_clock_step_mhz: Some(15),
            locked_clock_readback: true,
            capabilities: BTreeMap::new(),
        }
    }

    #[test]
    fn matches_readback_power_strict_and_quantized_bounds() {
        let strict = sample_caps(None, None, None);
        let req = Setting::PowerLimit { mw: 200_000 };
        assert!(strict.matches_readback(&req, &Setting::PowerLimit { mw: 200_000 }));
        assert!(!strict.matches_readback(&req, &Setting::PowerLimit { mw: 199_999 }));
        assert!(!strict.matches_readback(&req, &Setting::PowerLimit { mw: 200_001 }));
        assert!(!strict.matches_readback(
            &Setting::PowerLimit { mw: 300_001 },
            &Setting::PowerLimit { mw: 300_001 },
        ));

        let mut no_power = strict.clone();
        no_power.power = None;
        assert!(!no_power.matches_readback(&req, &req));

        let quantized = sample_caps(Some(5_000), None, None);
        assert!(quantized.matches_readback(&req, &Setting::PowerLimit { mw: 197_500 }));
        assert!(quantized.matches_readback(&req, &Setting::PowerLimit { mw: 202_500 }));
        assert!(!quantized.matches_readback(&req, &Setting::PowerLimit { mw: 197_499 }));
        assert!(!quantized.matches_readback(&req, &Setting::PowerLimit { mw: 202_501 }));
        assert!(!quantized.matches_readback(
            &Setting::PowerLimit { mw: 100_000 },
            &Setting::PowerLimit { mw: 99_000 },
        ));

        let zero_step = sample_caps(Some(0), None, None);
        assert!(zero_step.matches_readback(&req, &req));
        assert!(!zero_step.matches_readback(&req, &Setting::PowerLimit { mw: 199_999 }));
    }

    #[test]
    fn matches_readback_clock_offsets_modern_and_legacy_scopes() {
        let strict = sample_caps(None, None, None);
        let modern_req = Setting::ClockOffset {
            domain: ClockDomain::Graphics,
            pstate: 0,
            mhz: -15,
        };
        assert!(strict.matches_readback(&modern_req, &modern_req));
        assert!(!strict.matches_readback(
            &modern_req,
            &Setting::ClockOffset {
                domain: ClockDomain::Graphics,
                pstate: 0,
                mhz: -14,
            },
        ));

        let quantized = sample_caps(None, Some(15), Some(15));
        assert!(quantized.matches_readback(
            &modern_req,
            &Setting::ClockOffset {
                domain: ClockDomain::Graphics,
                pstate: 0,
                mhz: -22,
            },
        ));
        assert!(quantized.matches_readback(
            &modern_req,
            &Setting::ClockOffset {
                domain: ClockDomain::Graphics,
                pstate: 0,
                mhz: -8,
            },
        ));
        assert!(!quantized.matches_readback(
            &modern_req,
            &Setting::ClockOffset {
                domain: ClockDomain::Graphics,
                pstate: 0,
                mhz: -23,
            },
        ));
        assert!(!quantized.matches_readback(
            &modern_req,
            &Setting::ClockOffset {
                domain: ClockDomain::Graphics,
                pstate: 0,
                mhz: -7,
            },
        ));
        assert!(!quantized.matches_readback(
            &Setting::ClockOffset {
                domain: ClockDomain::Graphics,
                pstate: 0,
                mhz: -200,
            },
            &Setting::ClockOffset {
                domain: ClockDomain::Graphics,
                pstate: 0,
                mhz: -201,
            },
        ));

        let legacy_req = Setting::ClockOffset {
            domain: ClockDomain::Memory,
            pstate: u32::MAX,
            mhz: 100,
        };
        assert!(quantized.matches_readback(
            &legacy_req,
            &Setting::ClockOffset {
                domain: ClockDomain::Memory,
                pstate: u32::MAX,
                mhz: 93,
            },
        ));
        assert!(!quantized.matches_readback(
            &legacy_req,
            &Setting::ClockOffset {
                domain: ClockDomain::Memory,
                pstate: u32::MAX,
                mhz: 92,
            },
        ));

        let mut wrong_api = quantized.clone();
        wrong_api.offsets[0].api = OffsetApi::LegacyVfOffset;
        wrong_api.offsets[1].api = OffsetApi::ClockOffsets;
        assert!(!wrong_api.matches_readback(&modern_req, &modern_req));
        assert!(!wrong_api.matches_readback(&legacy_req, &legacy_req));

        let unresolved = Setting::ClockOffset {
            domain: ClockDomain::Graphics,
            pstate: AUTO_CLOCK_PSTATE,
            mhz: 0,
        };
        assert!(!quantized.matches_readback(&unresolved, &unresolved));
    }

    #[test]
    fn matches_readback_exact_fields_and_field_mismatches() {
        let caps = sample_caps(Some(5_000), Some(15), Some(15));
        let temp = Setting::TemperatureLimit { c: 78 };
        assert!(caps.matches_readback(&temp, &Setting::TemperatureLimit { c: 78 }));
        assert!(!caps.matches_readback(&temp, &Setting::TemperatureLimit { c: 79 }));

        let lock = Setting::LockedClocks {
            range: Some(ClockRange {
                min_mhz: 600,
                max_mhz: 1800,
            }),
        };
        assert!(caps.matches_readback(&lock, &lock));
        assert!(!caps.matches_readback(&lock, &Setting::LockedClocks { range: None }));

        let fan0 = Setting::Fan {
            index: 0,
            percent: Some(60),
        };
        assert!(caps.matches_readback(&fan0, &fan0));
        assert!(!caps.matches_readback(
            &fan0,
            &Setting::Fan {
                index: 0,
                percent: Some(61),
            },
        ));
        assert!(!caps.matches_readback(
            &fan0,
            &Setting::Fan {
                index: 1,
                percent: Some(60),
            },
        ));

        assert!(!caps.matches_readback(&Setting::PowerLimit { mw: 200_000 }, &temp));
        assert!(!caps.matches_readback(
            &Setting::ClockOffset {
                domain: ClockDomain::Graphics,
                pstate: 0,
                mhz: 0,
            },
            &Setting::ClockOffset {
                domain: ClockDomain::Memory,
                pstate: 0,
                mhz: 0,
            },
        ));
    }
}
