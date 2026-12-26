use isg_protocol::*;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

pub const LEGACY: u32 = u32::MAX;

pub fn driver_version(driver: u32) -> IsgResult<&'static str> {
    match driver {
        535 => Ok("535.104.05"),
        570 => Ok("570.86.16"),
        590 => Ok("590.48.01"),
        620 => Ok("620.85.02"),
        _ => Err(IsgError::invalid("expected driver 535, 570, 590 or 620")),
    }
}

pub fn exports(driver: u32) -> BTreeSet<String> {
    let mut names: BTreeSet<String> = [
        "nvmlInit_v2",
        "nvmlShutdown",
        "nvmlSystemGetDriverVersion",
        "nvmlDeviceGetCount_v2",
        "nvmlDeviceGetHandleByIndex_v2",
        "nvmlDeviceGetUUID",
        "nvmlDeviceGetPciInfo_v3",
        "nvmlDeviceGetName",
        "nvmlDeviceGetClockInfo",
        "nvmlDeviceGetPerformanceState",
        "nvmlDeviceGetTemperature",
        "nvmlDeviceGetTemperatureThreshold",
        "nvmlDeviceSetTemperatureThreshold",
        "nvmlDeviceGetMemoryInfo",
        "nvmlDeviceGetMemoryInfo_v2",
        "nvmlDeviceGetUtilizationRates",
        "nvmlDeviceGetEncoderUtilization",
        "nvmlDeviceGetDecoderUtilization",
        "nvmlDeviceGetEccMode",
        "nvmlDeviceGetTotalEccErrors",
        "nvmlDeviceGetCurrPcieLinkGeneration",
        "nvmlDeviceGetMaxPcieLinkGeneration",
        "nvmlDeviceGetCurrPcieLinkWidth",
        "nvmlDeviceGetMaxPcieLinkWidth",
        "nvmlDeviceGetPowerManagementLimitConstraints",
        "nvmlDeviceGetPowerManagementDefaultLimit",
        "nvmlDeviceGetPowerManagementLimit",
        "nvmlDeviceSetPowerManagementLimit",
        "nvmlDeviceGetEnforcedPowerLimit",
        "nvmlDeviceGetPowerUsage",
        "nvmlDeviceGetNumFans",
        "nvmlDeviceGetMinMaxFanSpeed",
        "nvmlDeviceGetFanControlPolicy_v2",
        "nvmlDeviceGetTargetFanSpeed",
        "nvmlDeviceGetFanSpeed_v2",
        "nvmlDeviceSetFanSpeed_v2",
        "nvmlDeviceSetDefaultFanSpeed_v2",
        "nvmlDeviceGetFieldValues",
        "nvmlDeviceSetGpuLockedClocks",
        "nvmlDeviceResetGpuLockedClocks",
        "nvmlDeviceSetMemoryLockedClocks",
        "nvmlDeviceResetMemoryLockedClocks",
    ]
    .into_iter()
    .map(str::to_owned)
    .collect();
    if driver != 620 {
        names.extend(
            [
                "nvmlDeviceGetGpcClkVfOffset",
                "nvmlDeviceGetGpcClkMinMaxVfOffset",
                "nvmlDeviceSetGpcClkVfOffset",
                "nvmlDeviceGetMemClkVfOffset",
                "nvmlDeviceGetMemClkMinMaxVfOffset",
                "nvmlDeviceSetMemClkVfOffset",
            ]
            .map(str::to_owned),
        );
    }
    if driver == 535 {
        names.extend(
            [
                "nvmlDeviceGetCurrentClocksThrottleReasons",
                "nvmlDeviceGetSupportedClocksThrottleReasons",
            ]
            .map(str::to_owned),
        );
    } else {
        names.extend(
            [
                "nvmlDeviceGetClockOffsets",
                "nvmlDeviceSetClockOffsets",
                "nvmlDeviceGetFanSpeedRPM",
                "nvmlDeviceGetCurrentClocksEventReasons",
                "nvmlDeviceGetSupportedClocksEventReasons",
            ]
            .map(str::to_owned),
        );
    }
    names
}

/// Complete union of public NVML symbols across all supported simulated driver branches.
pub fn known_symbols() -> BTreeSet<String> {
    let mut names = exports(535);
    names.extend(exports(570));
    names.extend(exports(620));
    names
}

pub fn symbol(field: &Field, write: bool, reset: bool) -> &'static str {
    match (field, write) {
        (Field::PowerLimit, false) => "nvmlDeviceGetPowerManagementLimit",
        (Field::PowerLimit, true) => "nvmlDeviceSetPowerManagementLimit",
        (Field::TemperatureLimit, false) => "nvmlDeviceGetTemperatureThreshold",
        (Field::TemperatureLimit, true) => "nvmlDeviceSetTemperatureThreshold",
        (Field::LockedClocks, false) => "simExactLockPolicy",
        (Field::LockedClocks, true) if reset => "nvmlDeviceResetGpuLockedClocks",
        (Field::LockedClocks, true) => "nvmlDeviceSetGpuLockedClocks",
        (Field::Fan { .. }, false) => "nvmlDeviceGetFanControlPolicy_v2",
        (Field::Fan { .. }, true) if reset => "nvmlDeviceSetDefaultFanSpeed_v2",
        (Field::Fan { .. }, true) => "nvmlDeviceSetFanSpeed_v2",
        (Field::ClockOffset { pstate, .. }, w) if *pstate != LEGACY => {
            if w {
                "nvmlDeviceSetClockOffsets"
            } else {
                "nvmlDeviceGetClockOffsets"
            }
        }
        (
            Field::ClockOffset {
                domain: ClockDomain::Graphics,
                ..
            },
            false,
        ) => "nvmlDeviceGetGpcClkVfOffset",
        (
            Field::ClockOffset {
                domain: ClockDomain::Graphics,
                ..
            },
            true,
        ) => "nvmlDeviceSetGpcClkVfOffset",
        (
            Field::ClockOffset {
                domain: ClockDomain::Memory,
                ..
            },
            false,
        ) => "nvmlDeviceGetMemClkVfOffset",
        (
            Field::ClockOffset {
                domain: ClockDomain::Memory,
                ..
            },
            true,
        ) => "nvmlDeviceSetMemClkVfOffset",
    }
}

pub fn unsupported() -> IsgError {
    IsgError::unsupported("NOT_SUPPORTED")
}
pub fn lost() -> IsgError {
    IsgError::new(ErrorKind::DeviceLost, "GPU_IS_LOST")
}
#[derive(Clone, Serialize, Deserialize)]
pub struct ScopeReturn {
    pub field: Field,
    pub write: bool,
    pub status: Option<ErrorKind>,
}

#[derive(Clone, Serialize, Deserialize)]
pub struct Gpu {
    pub label: String,
    pub identity: DeviceIdentity,
    pub online: bool,
    pub vram: String,
    pub power: PowerCaps,
    pub settings: Vec<Setting>,
    pub external_limit_mw: Option<u32>,
    pub offset_steps: [u32; 2],
    pub lock_step: u32,
    pub exact_lock: bool,
    pub mem_lock: Option<ClockRange>,
    pub expected_rpm: bool,
    pub verified: Vec<Field>,
    pub denied: Vec<Field>,
    #[serde(default)]
    pub unsupported_writes: Vec<Field>,
    #[serde(default)]
    pub scoped_returns: Vec<ScopeReturn>,
    #[serde(default)]
    pub(crate) vf_revision: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) scanner: Option<crate::scan_device::ScanDevice>,
}

impl Gpu {
    pub fn new(b: bool, driver: u32) -> Self {
        let id = if b { "b" } else { "a" };
        let bdf = if b { "0000:42:00.0" } else { "0000:21:00.0" };
        let def = if b { 280_000 } else { 240_000 };
        let mut settings = vec![
            Setting::PowerLimit { mw: def },
            Setting::TemperatureLimit {
                c: if b { 82 } else { 80 },
            },
            Setting::LockedClocks { range: None },
        ];
        for domain in [ClockDomain::Graphics, ClockDomain::Memory] {
            for pstate in [0, LEGACY] {
                settings.push(Setting::ClockOffset {
                    domain,
                    pstate,
                    mhz: 0,
                });
            }
        }
        for index in 0..if b { 1 } else { 2 } {
            settings.push(Setting::Fan {
                index,
                percent: None,
            });
        }
        Self {
            label: format!("gpu-{id}"),
            identity: DeviceIdentity {
                bdf: bdf.parse().unwrap(),
                uuid: format!("GPU-00000000-0000-4000-8000-00000000000{id}"),
                name: if b {
                    "Synthetic RTX 50 (Blackwell)"
                } else {
                    "Synthetic RTX 40 (Ada)"
                }
                .into(),
                generation: 1,
            },
            online: true,
            vram: if b { "GDDR7" } else { "GDDR6X" }.into(),
            power: PowerCaps {
                min_mw: if b { 140_000 } else { 120_000 },
                max_mw: if b { 350_000 } else { 300_000 },
                default_mw: def,
                step_mw: Some(1000),
            },
            settings,
            external_limit_mw: None,
            offset_steps: [5, 25],
            lock_step: if b { 25 } else { 15 },
            exact_lock: false,
            mem_lock: None,
            expected_rpm: driver != 535,
            verified: vec![],
            denied: vec![],
            unsupported_writes: vec![],
            scoped_returns: vec![],
            vf_revision: 0,
            scanner: None,
        }
    }

    pub fn b(&self) -> bool {
        self.label == "gpu-b"
    }
    pub fn offset_bounds(&self, domain: ClockDomain) -> (i32, i32, u32) {
        let (lo, hi, slot) = match (self.b(), domain) {
            (false, ClockDomain::Graphics) => (-180, 240, 0),
            (true, ClockDomain::Graphics) => (-210, 300, 0),
            (false, ClockDomain::Memory) => (-500, 800, 1),
            (true, ClockDomain::Memory) => (-600, 1250, 1),
        };
        (lo, hi, self.offset_steps[slot])
    }
    pub fn lock_bounds(&self) -> ClockRange {
        if self.b() {
            ClockRange {
                min_mhz: 1000,
                max_mhz: 2800,
            }
        } else {
            ClockRange {
                min_mhz: 900,
                max_mhz: 2400,
            }
        }
    }
    pub fn stored(&self, field: &Field) -> IsgResult<Setting> {
        self.settings
            .iter()
            .find(|s| &s.field() == field)
            .cloned()
            .ok_or_else(unsupported)
    }
    pub fn power_mw(&self) -> u32 {
        self.settings
            .iter()
            .find_map(|s| match s {
                Setting::PowerLimit { mw } => Some(*mw),
                _ => None,
            })
            .unwrap_or(self.power.default_mw)
    }
    pub fn fan_target(&self, index: u32) -> Option<u8> {
        match self.stored(&Field::Fan { index }).ok()? {
            Setting::Fan { percent, .. } => Some(percent.unwrap_or(if self.b() {
                38
            } else if index == 0 {
                32
            } else {
                36
            })),
            _ => None,
        }
    }
    pub fn call_status(&self, field: &Field, write: bool) -> Option<ErrorKind> {
        if let Some(entry) = self
            .scoped_returns
            .iter()
            .find(|r| &r.field == field && r.write == write)
        {
            return entry.status;
        }
        (write
            && self.b()
            && matches!(
                field,
                Field::ClockOffset {
                    domain: ClockDomain::Memory,
                    pstate: 0
                }
            ))
        .then_some(ErrorKind::Unsupported)
    }
    pub fn caps(&self, driver: &str, names: &BTreeSet<String>) -> DeviceCaps {
        let mut offsets = vec![];
        for setting in &self.settings {
            let Setting::ClockOffset {
                domain,
                pstate,
                mhz,
            } = *setting
            else {
                continue;
            };
            let f = Field::ClockOffset { domain, pstate };
            if !names.contains(symbol(&f, false, false)) || self.call_status(&f, false).is_some() {
                continue;
            }
            if pstate == LEGACY
                && !names.contains(if domain == ClockDomain::Graphics {
                    "nvmlDeviceGetGpcClkMinMaxVfOffset"
                } else {
                    "nvmlDeviceGetMemClkMinMaxVfOffset"
                })
            {
                continue;
            }
            let (min_mhz, max_mhz, step) = self.offset_bounds(domain);
            let support = if !names.contains(symbol(&f, true, false)) {
                WriteSupport::ReadOnly
            } else if self.denied.contains(&f) {
                WriteSupport::Denied
            } else if self.unsupported_writes.contains(&f) {
                WriteSupport::Unsupported
            } else if self.verified.contains(&f) {
                WriteSupport::Verified
            } else {
                WriteSupport::Untested
            };
            offsets.push(OffsetCaps {
                domain,
                pstate,
                api: if pstate == LEGACY {
                    OffsetApi::LegacyVfOffset
                } else {
                    OffsetApi::ClockOffsets
                },
                min_mhz,
                max_mhz,
                current_mhz: mhz,
                step_mhz: Some(step),
                write_support: support,
            });
        }
        let fans = if names.contains("nvmlDeviceGetNumFans") {
            (0..if self.b() { 1 } else { 2 })
                .map(|index| FanCaps {
                    index,
                    min_percent: if self.b() { 25 } else { 20 },
                    max_percent: 100,
                    manual: names.contains("nvmlDeviceSetFanSpeed_v2"),
                    restore_auto: names.contains("nvmlDeviceSetDefaultFanSpeed_v2"),
                })
                .collect()
        } else {
            vec![]
        };
        let can_lock = names.contains("nvmlDeviceSetGpuLockedClocks")
            && names.contains("nvmlDeviceResetGpuLockedClocks");
        let capabilities = BTreeMap::from([
            ("memory_type".into(), self.vram.clone()),
            (
                "nvml.clock_offsets.getter".into(),
                if names.contains("nvmlDeviceGetClockOffsets") {
                    "available"
                } else {
                    "symbol_missing"
                }
                .into(),
            ),
            (
                "memory_temperature".into(),
                if self.b() || !names.contains("nvmlDeviceGetFieldValues") {
                    "unsupported"
                } else {
                    "nvml_aggregate"
                }
                .into(),
            ),
            (
                "fan_expected_rpm".into(),
                if self.expected_rpm && names.contains("nvmlDeviceGetFanSpeedRPM") {
                    "available"
                } else {
                    "unsupported"
                }
                .into(),
            ),
            ("scanner".into(), "simulated".into()),
            ("voltage_addressed_vf".into(), "simulated_graphics".into()),
            ("vf.graphics.current".into(), "available".into()),
            ("vf.graphics.base".into(), "available".into()),
            ("vf.graphics.write".into(), "available".into()),
            ("core_voltage_write".into(), "unsupported".into()),
            ("firmware_fan_curve".into(), "unsupported".into()),
            ("hot_spot".into(), "unsupported".into()),
            ("memory_junction".into(), "unsupported".into()),
            (
                "gpu_max_temperature".into(),
                "unavailable: maximum-die sensor is not identified by the verified core-temperature ABI"
                    .into(),
            ),
            (
                "clock_reason.cumulative_counters".into(),
                "unavailable: no verified cumulative count or duration source".into(),
            ),
            (
                "power_usage.window".into(),
                "driver-defined for this SKU; separate fields report 1 s average and instantaneous power when available"
                    .into(),
            ),
            (
                "ecc.total_counters".into(),
                if self.b() {
                    "unsupported"
                } else if names.contains("nvmlDeviceGetTotalEccErrors") {
                    "available"
                } else {
                    "symbol_missing"
                }
                .into(),
            ),
            (
                "memory.accounting".into(),
                if names.contains("nvmlDeviceGetMemoryInfo_v2") {
                    "nvmlDeviceGetMemoryInfo_v2; driver-reported used bytes and separate reserved bytes"
                } else if names.contains("nvmlDeviceGetMemoryInfo") {
                    "nvmlDeviceGetMemoryInfo v1; used includes driver reservation"
                } else {
                    "symbol_missing"
                }
                .into(),
            ),
            (
                "power.write".into(),
                if names.contains("nvmlDeviceSetPowerManagementLimit") {
                    "untested"
                } else {
                    "symbol_missing"
                }
                .into(),
            ),
            (
                "locked_clock_readback".into(),
                if self.exact_lock {
                    "sim_exact_policy"
                } else {
                    "unavailable"
                }
                .into(),
            ),
        ]);
        DeviceCaps {
            identity: self.identity.clone(),
            driver: driver.into(),
            offsets,
            power: [
                "nvmlDeviceGetPowerManagementLimitConstraints",
                "nvmlDeviceGetPowerManagementDefaultLimit",
                "nvmlDeviceGetPowerManagementLimit",
            ]
            .iter()
            .all(|s| names.contains(*s))
            .then(|| self.power.clone()),
            locked_clocks: can_lock.then(|| self.lock_bounds()),
            locked_clock_step_mhz: can_lock.then_some(self.lock_step),
            locked_clock_readback: self.exact_lock,
            fans,
            temperature_limit_c: names
                .contains("nvmlDeviceGetTemperatureThreshold")
                .then_some([if self.b() { 72 } else { 70 }, 90]),
            capabilities,
        }
    }
    pub fn accepted(&self, s: &Setting) -> IsgResult<Setting> {
        let invalid = || {
            IsgError::invalid(
                "INVALID_ARGUMENT: outside this control's legal range or discrete settings",
            )
        };
        self.stored(&s.field())?;
        let b = self.b();
        Ok(match *s {
            Setting::PowerLimit { mw } => {
                if !(self.power.min_mw..=self.power.max_mw).contains(&mw) {
                    return Err(invalid());
                }
                let step = self.power.step_mw.unwrap_or(1);
                let value = nearest(
                    i64::from(mw),
                    i64::from(self.power.min_mw),
                    i64::from(self.power.max_mw),
                    i64::from(self.power.min_mw),
                    step,
                );
                Setting::PowerLimit { mw: value as u32 }
            }
            Setting::TemperatureLimit { c } => {
                if !(if b { 72 } else { 70 }..=90).contains(&c) {
                    return Err(invalid());
                }
                s.clone()
            }
            Setting::ClockOffset {
                domain,
                pstate,
                mhz,
            } => {
                let (lo, hi, step) = self.offset_bounds(domain);
                if !(lo..=hi).contains(&mhz) {
                    return Err(invalid());
                }
                Setting::ClockOffset {
                    domain,
                    pstate,
                    mhz: nearest(i64::from(mhz), i64::from(lo), i64::from(hi), 0, step) as i32,
                }
            }
            Setting::LockedClocks { ref range } => {
                if let Some(r) = range {
                    validate_lock(r, &self.lock_bounds(), self.lock_step)?
                }
                s.clone()
            }
            Setting::Fan { percent, .. } => {
                if percent.is_some_and(|p| !(if b { 25 } else { 20 }..=100).contains(&p)) {
                    return Err(invalid());
                }
                s.clone()
            }
        })
    }
    pub fn put(&mut self, s: Setting) -> IsgResult<bool> {
        let slot = self
            .settings
            .iter_mut()
            .find(|v| v.field() == s.field())
            .ok_or_else(unsupported)?;
        let changed = *slot != s;
        *slot = s.clone();
        self.track_graphics_setting(&s);
        Ok(changed)
    }

    pub(crate) fn bump_vf_revision(&mut self) {
        self.vf_revision = self.vf_revision.wrapping_add(1);
    }
}

pub fn validate_lock(r: &ClockRange, bounds: &ClockRange, step: u32) -> IsgResult<()> {
    if r.min_mhz > r.max_mhz
        || [r.min_mhz, r.max_mhz].iter().any(|v| {
            !(bounds.min_mhz..=bounds.max_mhz).contains(v)
                || !(v - bounds.min_mhz).is_multiple_of(step)
        })
    {
        return Err(IsgError::invalid(
            "INVALID_ARGUMENT: locked clocks must use supported bins",
        ));
    }
    Ok(())
}

fn nearest(value: i64, lo: i64, hi: i64, origin: i64, step: u32) -> i64 {
    let step = i64::from(step);
    let floor = origin + (value - origin).div_euclid(step) * step;
    [floor, floor + step]
        .into_iter()
        .filter(|v| (lo..=hi).contains(v))
        .min_by_key(|v| ((value - *v).abs(), v.abs()))
        .unwrap_or(origin)
}
