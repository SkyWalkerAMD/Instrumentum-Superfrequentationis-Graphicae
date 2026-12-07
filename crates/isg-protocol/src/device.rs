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
