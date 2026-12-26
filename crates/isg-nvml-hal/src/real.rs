use crate::abi::{bad, Api, Device, XidEvents, MAX_FANS, PSTATES};
use crate::{
    matches_readback, same_binding, validate_setting, GpuBackend, TransactionCache,
    LEGACY_GLOBAL_PSTATE,
};
use isg_nvml_loader::Nvml;
use isg_protocol::*;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

#[path = "sensors.rs"]
mod sensors;

type Properties = BTreeMap<String, String>;

/// No physical NVML handle survives a public operation. Each use rebinds the UUID and
/// verifies its complete PCI address; a replacement cannot inherit the previous card's controls.
pub struct RealGpu {
    nvml: Arc<Nvml>,
    devices: BTreeMap<PciBdf, DeviceCaps>,
    generations: BTreeMap<PciBdf, u64>,
    events: BTreeMap<PciBdf, IsgResult<XidEvents>>,
    writes: BTreeMap<(PciBdf, Field, bool), WriteObservation>,
    cache: TransactionCache,
    sensors: sensors::SampleClock,
}

struct WriteObservation {
    support: WriteSupport,
    pending: Option<Setting>,
    detail: String,
}
fn direction(s: &Setting) -> bool {
    matches!(
        s,
        Setting::Fan { percent: None, .. } | Setting::LockedClocks { range: None }
    )
}
fn write_key(field: &Field, reset: bool) -> String {
    match field {
        Field::PowerLimit => "power.write".into(),
        Field::TemperatureLimit => "temperature_limit.write".into(),
        Field::Fan { index } => format!(
            "fan.{index}.{}.write",
            if reset { "automatic" } else { "manual" }
        ),
        Field::LockedClocks => format!(
            "locked_clocks.{}.write",
            if reset { "reset" } else { "range" }
        ),
        Field::ClockOffset { domain, pstate } => {
            let domain = if *domain == ClockDomain::Graphics {
                "graphics"
            } else {
                "memory"
            };
            let scope = if *pstate == LEGACY_GLOBAL_PSTATE {
                "global".into()
            } else {
                format!("p{pstate}")
            };
            format!("offset.{domain}.{scope}.write")
        }
    }
}
#[cfg(target_os = "linux")]
fn boottime_ns() -> IsgResult<u64> {
    let mut ts = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    // CLOCK_BOOTTIME provides a common monotonic origin for isgd and its independent recovery process.
    if unsafe { libc::clock_gettime(libc::CLOCK_BOOTTIME, &mut ts) } != 0 {
        return Err(IsgError::new(
            ErrorKind::Io,
            std::io::Error::last_os_error().to_string(),
        ));
    }
    u64::try_from(ts.tv_sec)
        .ok()
        .and_then(|s| s.checked_mul(1_000_000_000))
        .and_then(|s| s.checked_add(u64::try_from(ts.tv_nsec).ok()?))
        .ok_or_else(|| bad("invalid CLOCK_BOOTTIME"))
}
#[cfg(not(target_os = "linux"))]
fn boottime_ns() -> IsgResult<u64> {
    Err(IsgError::unsupported("CLOCK_BOOTTIME requires Linux"))
}
fn generation_after(previous: u64) -> IsgResult<u64> {
    Ok(boottime_ns()?.max(
        previous
            .checked_add(1)
            .ok_or_else(|| bad("GPU generation exhausted"))?,
    ))
}

fn record<T>(props: &mut Properties, key: impl Into<String>, result: IsgResult<T>) -> Option<T> {
    props.insert(
        key.into(),
        match &result {
            Ok(_) => "available".into(),
            Err(e) if e.message.starts_with("dlsym ") => format!("symbol_missing: {}", e.message),
            Err(e) => e.to_string(),
        },
    );
    result.ok()
}
fn setter(api: &Api, name: &str) -> WriteSupport {
    if api.has(name) {
        WriteSupport::Untested
    } else {
        WriteSupport::ReadOnly
    }
}

fn probe(api: &Api, d: Device, identity: DeviceIdentity, driver: &str) -> DeviceCaps {
    let mut props = Properties::new();
    props.insert(
        "nvml.clock_offsets.getter".into(),
        if api.has("nvmlDeviceGetClockOffsets") {
            "available"
        } else {
            "symbol_missing"
        }
        .into(),
    );
    let states = record(&mut props, "pstates.read", api.states(d))
        .unwrap_or_else(|| (0..PSTATES as u32).collect());
    let mut offsets = Vec::new();
    for domain in [ClockDomain::Graphics, ClockDomain::Memory] {
        let name = match domain {
            ClockDomain::Graphics => "graphics",
            ClockDomain::Memory => "memory",
        };
        if api.has("nvmlDeviceGetClockOffsets") {
            for &pstate in &states {
                if let Some(o) = record(
                    &mut props,
                    format!("offset.{name}.p{pstate}.read"),
                    api.modern_offset(d, domain, pstate, None),
                ) {
                    offsets.push(OffsetCaps {
                        domain,
                        pstate,
                        api: OffsetApi::ClockOffsets,
                        min_mhz: o.min,
                        max_mhz: o.max,
                        current_mhz: o.offset,
                        step_mhz: None,
                        write_support: setter(api, "nvmlDeviceSetClockOffsets"),
                    });
                }
            }
        } else {
            props.insert(
                format!("offset.{name}.pstate.read"),
                "symbol_missing".into(),
            );
        }
        let current = record(
            &mut props,
            format!("offset.{name}.global.read"),
            api.legacy_current(d, domain),
        );
        let bounds = record(
            &mut props,
            format!("offset.{name}.global.range"),
            api.legacy_range(d, domain),
        );
        if let (Some(current_mhz), Some((min_mhz, max_mhz))) = (current, bounds) {
            if (min_mhz..=max_mhz).contains(&current_mhz) {
                offsets.push(OffsetCaps {
                    domain,
                    pstate: LEGACY_GLOBAL_PSTATE,
                    api: OffsetApi::LegacyVfOffset,
                    min_mhz,
                    max_mhz,
                    current_mhz,
                    step_mhz: None,
                    write_support: setter(api, Api::legacy_setter(domain)),
                });
            }
        }
    }
    let power_range = record(
        &mut props,
        "power.range",
        api.pair(d, "nvmlDeviceGetPowerManagementLimitConstraints"),
    );
    let default = record(
        &mut props,
        "power.default",
        api.scalar(d, "nvmlDeviceGetPowerManagementDefaultLimit"),
    );
    record(
        &mut props,
        "power.read",
        api.scalar(d, "nvmlDeviceGetPowerManagementLimit"),
    );
    let power = power_range
        .zip(default)
        .and_then(|((min_mw, max_mw), default_mw)| {
            (min_mw > 0 && (min_mw..=max_mw).contains(&default_mw)).then_some(PowerCaps {
                min_mw,
                max_mw,
                default_mw,
                step_mw: None,
            })
        });
    props.insert(
        "power.write".into(),
        if api.has("nvmlDeviceSetPowerManagementLimit_v2")
            || api.has("nvmlDeviceSetPowerManagementLimit")
        {
            "untested"
        } else {
            "symbol_missing"
        }
        .into(),
    );
    let mut locked_clocks: Option<ClockRange> = None;
    if api.has("nvmlDeviceSetGpuLockedClocks") && api.has("nvmlDeviceResetGpuLockedClocks") {
        for &pstate in &states {
            if let Some((min, max)) = record(
                &mut props,
                format!("graphics.p{pstate}.clock_range"),
                api.clock_range(d, pstate),
            ) {
                let range = locked_clocks.get_or_insert(ClockRange {
                    min_mhz: min,
                    max_mhz: max,
                });
                range.min_mhz = range.min_mhz.min(min);
                range.max_mhz = range.max_mhz.max(max);
            }
        }
    }
    props.insert(
        "locked_clocks.bounds_source".into(),
        "reported graphics P-state ranges; driver selects accepted clocks".into(),
    );
    let mut fans = Vec::new();
    let count = record(
        &mut props,
        "fans.count",
        api.scalar(d, "nvmlDeviceGetNumFans").and_then(|n| {
            if n <= MAX_FANS {
                Ok(n)
            } else {
                Err(bad("fan enumeration limit exceeded"))
            }
        }),
    )
    .unwrap_or(0);
    let bounds = record(
        &mut props,
        "fans.range",
        api.pair(d, "nvmlDeviceGetMinMaxFanSpeed")
            .and_then(|(min, max)| {
                if min <= max && max <= 100 {
                    Ok((min as u8, max as u8))
                } else {
                    Err(bad("invalid reported fan range"))
                }
            }),
    );
    for index in 0..count {
        let mode = record(
            &mut props,
            format!("fan.{index}.policy"),
            fan_mode(api, d, index),
        );
        let target = record(
            &mut props,
            format!("fan.{index}.target"),
            fan_target(api, d, index),
        );
        // Unknown manual bounds disable the setter, while a default-policy reset can still be used.
        let (min_percent, max_percent) = bounds.unwrap_or((0, 0));
        let restore_auto = api.has("nvmlDeviceSetDefaultFanSpeed_v2");
        let manual = bounds.is_some()
            && restore_auto
            && mode.is_some()
            && target.is_some()
            && api.has("nvmlDeviceSetFanSpeed_v2");
        fans.push(FanCaps {
            index,
            min_percent,
            max_percent,
            restore_auto,
            manual,
        });
    }
    props.insert(
        "locked_clocks.readback".into(),
        "unsupported: NVML exposes actual clocks, not the configured lock range".into(),
    );
    props.insert(
        "temperature_limit".into(),
        "unsupported: no generic GPU target range and setter".into(),
    );
    props.insert("power_usage.window".into(), "driver-defined for this SKU; separate fields report 1 s average and instantaneous power when available".into());
    props.insert(
        "pcie.throughput.source_unit".into(),
        "nvmlDeviceGetPcieThroughput reports KB/s without a verified byte multiplier".into(),
    );
    props.insert(
        "clock_reason.cumulative_counters".into(),
        "unavailable: no verified cumulative count or duration source".into(),
    );
    props.insert(
        "gpu_max_temperature".into(),
        "unavailable: maximum-die sensor is not identified by the verified core-temperature ABI"
            .into(),
    );
    props.insert(
        "ecc.total_counters".into(),
        if api.has("nvmlDeviceGetTotalEccErrors") {
            "query each error kind and counter lifetime on this device"
        } else {
            "symbol_missing"
        }
        .into(),
    );
    let vbios = api.name(d, "nvmlDeviceGetVbiosVersion");
    if let Ok(version) = &vbios {
        props.insert("vbios.version".into(), version.clone());
    }
    record(&mut props, "vbios.read", vbios);
    props.insert(
        "memory.accounting".into(),
        if api.has("nvmlDeviceGetMemoryInfo_v2") {
            "nvmlDeviceGetMemoryInfo_v2; driver-reported used bytes and separate reserved bytes"
        } else if api.has("nvmlDeviceGetMemoryInfo") {
            "nvmlDeviceGetMemoryInfo v1; used includes driver reservation"
        } else {
            "symbol_missing"
        }
        .into(),
    );
    for key in [
        "vf.voltage_nodes",
        "voltage.control",
        "oem.power_thermal_priority",
        "fan.firmware_curve",
        "oc_scanner",
    ] {
        props.insert(key.into(), "unsupported".into());
    }
    for key in [
        "vf.graphics.current",
        "vf.graphics.base",
        "vf.graphics.write",
    ] {
        props.insert(
            key.into(),
            "unsupported: this NVML backend has no graphics-domain V/F point table".into(),
        );
    }
    DeviceCaps {
        identity,
        driver: driver.into(),
        offsets,
        power,
        locked_clocks,
        fans,
        temperature_limit_c: None,
        locked_clock_step_mhz: None,
        locked_clock_readback: false,
        capabilities: props,
    }
}

fn fan_mode(api: &Api, d: Device, index: u32) -> IsgResult<bool> {
    match api.indexed(d, "nvmlDeviceGetFanControlPolicy_v2", index)? {
        0 => Ok(false),
        1 => Ok(true),
        _ => Err(bad("unrecognized fan control policy")),
    }
}
fn fan_target(api: &Api, d: Device, index: u32) -> IsgResult<u8> {
    let v = api.indexed(d, "nvmlDeviceGetTargetFanSpeed", index)?;
    if v <= 100 {
        Ok(v as u8)
    } else {
        Err(bad("invalid target fan percentage"))
    }
}

impl RealGpu {
    pub fn open() -> IsgResult<Self> {
        let mut gpu = Self {
            nvml: Arc::new(Nvml::open()?),
            devices: BTreeMap::new(),
            generations: BTreeMap::new(),
            events: BTreeMap::new(),
            writes: BTreeMap::new(),
            cache: TransactionCache::default(),
            sensors: Default::default(),
        };
        gpu.devices()?;
        Ok(gpu)
    }
    fn bound(&mut self, bdf: &PciBdf) -> IsgResult<Device> {
        let id = &self
            .devices
            .get(bdf)
            .ok_or_else(|| IsgError::new(ErrorKind::DeviceLost, "GPU binding unavailable"))?
            .identity;
        let api = Api(&self.nvml);
        let binding = api.locate(&id.uuid, bdf).and_then(|d| {
            if api.pci(d)? != *bdf || api.name(d, "nvmlDeviceGetUUID")? != id.uuid {
                return Err(IsgError::new(
                    ErrorKind::Conflict,
                    "GPU UUID or PCI location changed",
                ));
            }
            Ok(d)
        });
        if binding.as_ref().is_err_and(|e| {
            e.kind == ErrorKind::DeviceLost
                || e.kind == ErrorKind::Conflict
                || e.message.contains("NVML_ERROR_NOT_FOUND")
                || e.message.contains("NVML_ERROR_GPU_NOT_FOUND")
        }) {
            self.forget(bdf);
        }
        binding.map_err(|e| {
            if e.message.contains("NVML_ERROR_NOT_FOUND")
                || e.message.contains("NVML_ERROR_GPU_NOT_FOUND")
            {
                IsgError::new(ErrorKind::DeviceLost, e.message)
            } else {
                e
            }
        })
    }
    fn forget(&mut self, bdf: &PciBdf) {
        self.devices.remove(bdf);
        self.events.remove(bdf);
        self.writes.retain(|(b, _, _), _| b != bdf);
    }

    fn collect_readings(
        &mut self,
        bdf: &PciBdf,
        bus_epoch: u64,
        dequeue_xid: bool,
    ) -> IsgResult<Vec<Reading>> {
        let d = self.bound(bdf)?;
        let xid = if dequeue_xid {
            self.events.get_mut(bdf).and_then(|event| match event {
                Ok(set) => set.poll(d).transpose(),
                Err(_) => None,
            })
        } else {
            None
        };
        let (samples, lost) = self.sensors.collect(
            &Api(&self.nvml),
            d,
            &self.devices[bdf],
            bus_epoch,
            xid,
            !dequeue_xid,
        );
        if let Some(error) = lost {
            self.forget(bdf);
            return Err(error);
        }
        Ok(samples)
    }
    fn observe_error<T>(&mut self, bdf: &PciBdf, result: IsgResult<T>) -> IsgResult<T> {
        if result
            .as_ref()
            .is_err_and(|e| e.kind == ErrorKind::DeviceLost)
        {
            self.forget(bdf);
        }
        result
    }
    fn actual(&mut self, bdf: &PciBdf, field: &Field) -> IsgResult<Setting> {
        let d = self.bound(bdf)?;
        let api = Api(&self.nvml);
        Ok(match *field {
            Field::PowerLimit => Setting::PowerLimit {
                mw: api.scalar(d, "nvmlDeviceGetPowerManagementLimit")?,
            },
            Field::TemperatureLimit => {
                return Err(IsgError::unsupported(
                    "generic GPU temperature target unavailable",
                ))
            }
            Field::LockedClocks => {
                return Err(IsgError::unsupported(
                    "exact configured GPU clock lock range unavailable",
                ))
            }
            Field::ClockOffset { domain, pstate } => {
                let mhz = if pstate == LEGACY_GLOBAL_PSTATE {
                    api.legacy_current(d, domain)?
                } else {
                    api.modern_offset(d, domain, pstate, None)?.offset
                };
                Setting::ClockOffset {
                    domain,
                    pstate,
                    mhz,
                }
            }
            Field::Fan { index } => {
                if !self.devices[bdf].fans.iter().any(|f| f.index == index) {
                    return Err(IsgError::unsupported("unknown fan index"));
                }
                let percent = if fan_mode(&api, d, index)? {
                    Some(fan_target(&api, d, index)?)
                } else {
                    None
                };
                Setting::Fan { index, percent }
            }
        })
    }
}

impl GpuBackend for RealGpu {
    fn devices(&mut self) -> IsgResult<Vec<DeviceCaps>> {
        let api = Api(&self.nvml);
        let n = api.count()?;
        if n > 256 {
            return Err(bad("physical device enumeration limit exceeded"));
        }
        let driver = api.driver();
        let mut discovered = BTreeMap::new();
        let mut unique = BTreeSet::new();
        let mut inaccessible = Vec::new();
        for index in 0..n {
            let binding = api
                .index(index)
                .and_then(|d| Ok((d, api.name(d, "nvmlDeviceGetUUID")?, api.pci(d)?)));
            let (d, uuid, bdf) = match binding {
                Ok(binding) => binding,
                Err(err) => {
                    inaccessible.push((index, err));
                    continue;
                }
            };
            if discovered.contains_key(&bdf) || !unique.insert(uuid.clone()) {
                self.invalidate_bindings();
                return Err(IsgError::new(
                    ErrorKind::Conflict,
                    "duplicate physical PCI location or UUID",
                ));
            }
            let gen = match self.devices.get(&bdf).filter(|v| v.identity.uuid == uuid) {
                Some(old) => old.identity.generation,
                None => {
                    self.writes.retain(|(b, _, _), _| b != &bdf);
                    let g = self.generations.entry(bdf.clone()).or_default();
                    *g = generation_after(*g)?;
                    self.events
                        .insert(bdf.clone(), XidEvents::open(&self.nvml, d));
                    *g
                }
            };
            let name = api.name(d, "nvmlDeviceGetName");
            let identity = DeviceIdentity {
                bdf: bdf.clone(),
                uuid,
                name: name.clone().unwrap_or_default(),
                generation: gen,
            };
            let mut caps = probe(&api, d, identity, driver.as_deref().unwrap_or("unknown"));
            self.sensors.diagnostics(&mut caps);
            record(&mut caps.capabilities, "name.read", name);
            record(&mut caps.capabilities, "driver.read", driver.clone());
            if let Some(e) = self.events.get(&bdf) {
                record(
                    &mut caps.capabilities,
                    "xid.events",
                    e.as_ref().map(|_| ()).map_err(Clone::clone),
                );
            }
            for o in &mut caps.offsets {
                let f = Field::ClockOffset {
                    domain: o.domain,
                    pstate: o.pstate,
                };
                if let Some(observed) = self.writes.get(&(bdf.clone(), f, false)) {
                    if o.write_support != WriteSupport::ReadOnly {
                        o.write_support = observed.support;
                    }
                }
            }
            for ((device, field, reset), obs) in &self.writes {
                if device == &bdf {
                    caps.capabilities
                        .insert(write_key(field, *reset), obs.detail.clone());
                }
            }
            discovered.insert(bdf, caps);
        }
        self.writes
            .retain(|(b, _, _), _| discovered.contains_key(b));
        self.events.retain(|b, _| discovered.contains_key(b));
        for d in discovered.values_mut() {
            for (i, e) in &inaccessible {
                d.capabilities
                    .insert(format!("enumeration.index.{i}"), e.to_string());
            }
        }
        self.devices = discovered;
        if self.devices.is_empty() {
            if let Some((_, e)) = inaccessible.into_iter().next() {
                return Err(e);
            }
        }
        Ok(self.devices.values().cloned().collect())
    }
    fn verify_identity(&mut self, id: &DeviceIdentity) -> IsgResult<()> {
        self.bound(&id.bdf)?;
        if same_binding(id, &self.devices[&id.bdf].identity) {
            Ok(())
        } else {
            Err(IsgError::new(
                ErrorKind::Conflict,
                "physical GPU generation changed",
            ))
        }
    }
    fn invalidate_bindings(&mut self) {
        self.devices.clear();
        self.events.clear();
        self.writes.clear();
        self.sensors = Default::default();
    }
    fn enforced_power_limit(&mut self, bdf: &PciBdf) -> IsgResult<Option<u32>> {
        let d = self.bound(bdf)?;
        let result = Api(&self.nvml).scalar(d, "nvmlDeviceGetEnforcedPowerLimit");
        match self.observe_error(bdf, result) {
            Ok(v) => Ok(Some(v)),
            Err(e) if e.kind == ErrorKind::Unsupported => Ok(None),
            Err(e) => Err(e),
        }
    }
    fn read(&mut self, bdf: &PciBdf, field: &Field) -> IsgResult<Setting> {
        let result = self.actual(bdf, field);
        let current = self.observe_error(bdf, result)?;
        for reset in [false, true] {
            let Some(obs) = self.writes.get_mut(&(bdf.clone(), field.clone(), reset)) else {
                continue;
            };
            let Some(expected) = obs.pending.take() else {
                continue;
            };
            if matches_readback(&self.devices[bdf], &expected, &current) {
                obs.support = WriteSupport::Verified;
                obs.detail = format!("verified: {current:?}");
            } else {
                obs.detail =
                    format!("readback_mismatch: requested {expected:?}, observed {current:?}");
            }
        }
        Ok(current)
    }
    fn write(&mut self, bdf: &PciBdf, setting: &Setting) -> IsgResult<()> {
        let d = self.bound(bdf)?;
        validate_setting(&self.devices[bdf], setting)?;
        let api = Api(&self.nvml);
        let result = match setting {
            Setting::PowerLimit { mw } => api.set_power(d, *mw),
            Setting::TemperatureLimit { .. } => Err(IsgError::unsupported(
                "generic GPU temperature target unavailable",
            )),
            Setting::LockedClocks { range } => api.set_lock(d, range.as_ref()),
            Setting::Fan { index, percent } => api.set_fan(d, *index, *percent),
            Setting::ClockOffset {
                domain,
                pstate,
                mhz,
            } if *pstate == LEGACY_GLOBAL_PSTATE => api.set_legacy(d, *domain, *mhz),
            Setting::ClockOffset {
                domain,
                pstate,
                mhz,
            } => api
                .modern_offset(d, *domain, *pstate, Some(*mhz))
                .map(|_| ()),
        };
        let observation = match &result {
            Ok(()) => WriteObservation {
                support: WriteSupport::Untested,
                pending: Some(setting.clone()),
                detail: "driver_ack".into(),
            },
            Err(e) => WriteObservation {
                support: match e.kind {
                    ErrorKind::Permission => WriteSupport::Denied,
                    ErrorKind::Unsupported => WriteSupport::Unsupported,
                    _ => WriteSupport::Untested,
                },
                pending: None,
                detail: e.to_string(),
            },
        };
        if let Some(prior) =
            self.writes
                .get_mut(&(bdf.clone(), setting.field(), !direction(setting)))
        {
            prior.pending = None;
        }
        self.writes.insert(
            (bdf.clone(), setting.field(), direction(setting)),
            observation,
        );
        self.observe_error(bdf, result)
    }
    fn readings(&mut self, bdf: &PciBdf, bus_epoch: u64, _now_ns: u64) -> IsgResult<Vec<Reading>> {
        self.collect_readings(bdf, bus_epoch, true)
    }
    fn observe_gpu(
        &mut self,
        identity: &DeviceIdentity,
        bus_epoch: u64,
        _now_ns: u64,
    ) -> IsgResult<Vec<Reading>> {
        self.verify_identity(identity)?;
        let mut samples = self.collect_readings(&identity.bdf, bus_epoch, false)?;
        self.verify_identity(identity)?;
        crate::pcie_observations(&mut samples);
        Ok(samples)
    }
    fn transaction_cache(&mut self) -> Option<&mut TransactionCache> {
        Some(&mut self.cache)
    }
}
