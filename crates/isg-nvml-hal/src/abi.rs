//! Hand-written C ABI declarations checked against NVIDIA/nvidia-settings src/nvml.h
//! at [535.104.05](https://github.com/NVIDIA/nvidia-settings/blob/535.104.05/src/nvml.h),
//! [570.86.16](https://github.com/NVIDIA/nvidia-settings/blob/570.86.16/src/nvml.h) and
//! [620.85.02](https://github.com/NVIDIA/nvidia-settings/blob/620.85.02/src/nvml.h).
//! All buffers passed to device queries are caller-owned.
use isg_nvml_loader::{check_status, Nvml, NvmlReturn};
use isg_protocol::{ClockDomain, ErrorKind, IsgError, IsgResult, PciBdf};
use std::ffi::{c_char, c_ulong, c_void, CString};
use std::mem::size_of;
use std::ptr::NonNull;
use std::sync::Arc;

macro_rules! call {
    ($api:expr, $name:expr $(, $ty:ty => $arg:expr)* $(,)?) => {{
        let name: &'static str = $name;
        // Each use supplies the public signature for this exact export. The Symbol
        // borrow holds the loaded and initialized library alive for the call.
        let f = unsafe { $api.0.symbol::<unsafe extern "C" fn($($ty),*) -> NvmlReturn>(name.as_bytes()) }?;
        let status = unsafe { f($($arg),*) };
        check_status(name, status)
    }};
}

pub(crate) type Device = *mut c_void;
#[repr(C)]
#[derive(Default)]
struct EventData {
    device: Device,
    kind: u64,
    data: u64,
    gpu_instance: u32,
    compute_instance: u32,
}

pub(crate) struct XidEvents {
    library: Arc<Nvml>,
    handle: NonNull<c_void>,
}
// An NVML event set has no thread affinity. The single owner serializes registration,
// polling and destruction, and keeps the library initialized through destruction.
unsafe impl Send for XidEvents {}
impl XidEvents {
    pub fn open(library: &Arc<Nvml>, d: Device) -> IsgResult<Self> {
        let api = Api(library);
        if !api.has("nvmlEventSetFree") || !api.has("nvmlEventSetWait_v2") {
            return Err(IsgError::unsupported(
                "complete NVML event set interface unavailable",
            ));
        }
        if api.wide(d, "nvmlDeviceGetSupportedEventTypes")? & 8 == 0 {
            return Err(IsgError::unsupported(
                "critical Xid events unsupported on this device",
            ));
        }
        let mut h = std::ptr::null_mut();
        call!(api, "nvmlEventSetCreate", *mut Device => &mut h)?;
        let set = Self {
            library: Arc::clone(library),
            handle: NonNull::new(h).ok_or_else(|| bad("null NVML event set"))?,
        };
        call!(api, "nvmlDeviceRegisterEvents", Device => d, u64 => 8, Device => h)?;
        Ok(set)
    }
    pub fn poll(&mut self, device: Device) -> IsgResult<Option<u32>> {
        let api = Api(&self.library);
        let mut e = EventData::default();
        let status = call!(api, "nvmlEventSetWait_v2", Device => self.handle.as_ptr(), *mut EventData => &mut e, u32 => 0);
        match status {
            Err(e) if e.kind == ErrorKind::Timeout => Ok(None),
            Err(e) => Err(e),
            Ok(()) if e.device != device || e.kind != 8 => Err(bad("NVML event binding mismatch")),
            Ok(()) => u32::try_from(e.data)
                .map(Some)
                .map_err(|_| bad("invalid Xid event code")),
        }
    }
    fn close(&mut self) -> IsgResult<()> {
        let api = Api(&self.library);
        call!(api, "nvmlEventSetFree", Device => self.handle.as_ptr())
    }
}
impl Drop for XidEvents {
    fn drop(&mut self) {
        let _ = self.close();
    }
}
pub(crate) struct Api<'a>(pub &'a Nvml);
pub(crate) const PSTATES: usize = 16;
pub(crate) const MAX_FANS: u32 = 64;

#[cfg(all(test, target_pointer_width = "64"))]
#[test]
fn public_structure_layout() {
    use std::mem::offset_of;
    assert_eq!(
        (size_of::<PciInfo>(), offset_of!(PciInfo, bus_id)),
        (68, 36)
    );
    assert_eq!(
        (size_of::<ClockOffset>(), offset_of!(ClockOffset, offset)),
        (24, 12)
    );
    assert_eq!(
        (
            size_of::<FanSpeed>(),
            size_of::<Temperature>(),
            size_of::<Power>()
        ),
        (12, 12, 12)
    );
    assert_eq!((size_of::<Memory>(), offset_of!(Memory, used)), (24, 16));
    assert_eq!(
        (size_of::<Bar1Memory>(), offset_of!(Bar1Memory, used)),
        (24, 16)
    );
    assert_eq!(
        (size_of::<MemoryV2>(), offset_of!(MemoryV2, total)),
        (40, 8)
    );
    assert_eq!(
        (size_of::<FieldValue>(), offset_of!(FieldValue, data)),
        (40, 32)
    );
    assert_eq!(
        (size_of::<EventData>(), offset_of!(EventData, gpu_instance)),
        (32, 24)
    );
}

pub(crate) fn domain_id(domain: ClockDomain) -> u32 {
    match domain {
        ClockDomain::Graphics => 0,
        ClockDomain::Memory => 2,
    }
}
const fn version<T>(n: u32) -> u32 {
    (n << 24) | size_of::<T>() as u32
}
pub(crate) fn bad(reason: impl Into<String>) -> IsgError {
    IsgError::new(ErrorKind::Readback, reason)
}

#[repr(C)]
#[derive(Default)]
struct PciInfo {
    legacy: [u8; 16],
    domain: u32,
    bus: u32,
    device: u32,
    pci_device_id: u32,
    pci_subsystem_id: u32,
    bus_id: [u8; 32],
}
#[repr(C)]
#[derive(Default)]
pub(crate) struct ClockOffset {
    version: u32,
    clock: u32,
    state: u32,
    pub offset: i32,
    pub min: i32,
    pub max: i32,
}
#[repr(C)]
struct FanSpeed {
    version: u32,
    index: u32,
    speed: u32,
}
#[repr(C)]
struct Temperature {
    version: u32,
    sensor: u32,
    degrees: i32,
}
#[repr(C)]
struct Power {
    version: u32,
    scope: u8,
    padding: [u8; 3],
    mw: u32,
}
#[repr(C)]
#[derive(Default)]
struct Memory {
    total: u64,
    free: u64,
    used: u64,
}
#[repr(C)]
#[derive(Default, Clone, Copy)]
pub(crate) struct Bar1Memory {
    pub total: u64,
    pub free: u64,
    pub used: u64,
}
#[repr(C)]
#[derive(Default)]
struct MemoryV2 {
    version: u32,
    total: u64,
    reserved: u64,
    free: u64,
    used: u64,
}
#[repr(C)]
#[derive(Default)]
struct Utilization {
    gpu: u32,
    memory: u32,
}
#[repr(C)]
#[derive(Copy, Clone)]
union FieldData {
    fp: f64,
    ui: u32,
    ul: c_ulong,
    ull: u64,
    ll: i64,
    si: i32,
    us: u16,
}
#[repr(C)]
#[derive(Copy, Clone)]
pub(crate) struct FieldValue {
    pub id: u32,
    scope: u32,
    pub timestamp_us: i64,
    latency_us: i64,
    kind: u32,
    status: NvmlReturn,
    data: FieldData,
}
impl FieldValue {
    fn new(id: u32) -> Self {
        Self {
            id,
            scope: 0,
            timestamp_us: 0,
            latency_us: 0,
            kind: u32::MAX,
            status: 999,
            data: FieldData { ull: 0 },
        }
    }
    pub fn value(&self, expected_id: u32) -> IsgResult<f64> {
        if self.id != expected_id || self.scope != 0 {
            return Err(bad("NVML field identity changed"));
        }
        check_status(
            &format!("nvmlDeviceGetFieldValues[{}]", self.id),
            self.status,
        )?;
        // NVIDIA defines the active union member by valueType after per-field success.
        let value = unsafe {
            match self.kind {
                0 => self.data.fp,
                1 => self.data.ui as f64,
                2 => self.data.ul as f64,
                3 => self.data.ull as f64,
                4 => self.data.ll as f64,
                5 => self.data.si as f64,
                6 => self.data.us as f64,
                _ => return Err(bad("unknown NVML field value type")),
            }
        };
        if value.is_finite() {
            Ok(value)
        } else {
            Err(bad("non-finite NVML field value"))
        }
    }
}

fn string(bytes: &[u8]) -> IsgResult<String> {
    let end = bytes
        .iter()
        .position(|b| *b == 0)
        .ok_or_else(|| bad("unterminated NVML string"))?;
    if end == 0 {
        return Err(bad("empty NVML string"));
    }
    std::str::from_utf8(&bytes[..end])
        .map(str::to_owned)
        .map_err(|_| bad("invalid NVML string encoding"))
}
fn handle(d: Device) -> IsgResult<Device> {
    if d.is_null() {
        Err(bad("NVML returned a null physical device"))
    } else {
        Ok(d)
    }
}
impl Api<'_> {
    pub fn has(&self, name: &str) -> bool {
        self.0.has(name.as_bytes())
    }
    pub fn count(&self) -> IsgResult<u32> {
        let mut n = 0;
        call!(self, "nvmlDeviceGetCount_v2", *mut u32 => &mut n)?;
        Ok(n)
    }
    pub fn driver(&self) -> IsgResult<String> {
        let mut s = [0u8; 256];
        call!(self, "nvmlSystemGetDriverVersion", *mut c_char => s.as_mut_ptr().cast(), u32 => s.len() as u32)?;
        string(&s)
    }
    pub fn index(&self, index: u32) -> IsgResult<Device> {
        let mut d = std::ptr::null_mut();
        call!(self, "nvmlDeviceGetHandleByIndex_v2", u32 => index, *mut Device => &mut d)?;
        handle(d)
    }
    pub fn by_uuid(&self, uuid: &str) -> IsgResult<Device> {
        let id = CString::new(uuid).map_err(|_| bad("invalid UUID"))?;
        let mut d = std::ptr::null_mut();
        call!(self, "nvmlDeviceGetHandleByUUID", *const c_char => id.as_ptr(), *mut Device => &mut d)?;
        handle(d)
    }
    pub fn locate(&self, uuid: &str, bdf: &PciBdf) -> IsgResult<Device> {
        if self.has("nvmlDeviceGetHandleByUUID") {
            match self.by_uuid(uuid) {
                Ok(d) => return Ok(d),
                Err(e) if e.kind == ErrorKind::Unsupported => {}
                Err(e) => return Err(e),
            }
        }
        if self.has("nvmlDeviceGetHandleByPciBusId_v2") {
            let id = CString::new(bdf.as_str()).map_err(|_| bad("invalid PCI binding"))?;
            let mut d = std::ptr::null_mut();
            match call!(self, "nvmlDeviceGetHandleByPciBusId_v2", *const c_char => id.as_ptr(), *mut Device => &mut d)
                .and_then(|()| handle(d))
            {
                Ok(d) => return Ok(d),
                Err(e) if e.kind == ErrorKind::Unsupported => {}
                Err(e) => return Err(e),
            }
        }
        let count = self.count()?;
        if count > 256 {
            return Err(bad("physical device enumeration limit exceeded"));
        }
        let mut found = None;
        for index in 0..count {
            let d = self.index(index)?;
            if self.name(d, "nvmlDeviceGetUUID")? != uuid || self.pci(d)? != *bdf {
                continue;
            }
            if found.replace(d).is_some() {
                return Err(IsgError::new(
                    ErrorKind::Conflict,
                    "duplicate physical binding",
                ));
            }
        }
        found.ok_or_else(|| {
            IsgError::new(ErrorKind::DeviceLost, "physical GPU no longer enumerates")
        })
    }
    pub fn name(&self, d: Device, name: &'static str) -> IsgResult<String> {
        let mut s = [0u8; 256];
        call!(self, name, Device => d, *mut c_char => s.as_mut_ptr().cast(), u32 => s.len() as u32)?;
        string(&s)
    }
    pub fn pci(&self, d: Device) -> IsgResult<PciBdf> {
        let mut p = PciInfo::default();
        call!(self, "nvmlDeviceGetPciInfo_v3", Device => d, *mut PciInfo => &mut p)?;
        let bus_id = string(&p.bus_id)?;
        let bdf: PciBdf = bus_id.parse().map_err(bad)?;
        let function = bus_id
            .rsplit_once('.')
            .ok_or_else(|| bad("missing PCI function"))?
            .1;
        let numeric: PciBdf = format!("{:08x}:{:02x}:{:02x}.{function}", p.domain, p.bus, p.device)
            .parse()
            .map_err(bad)?;
        if numeric != bdf {
            return Err(bad("conflicting NVML PCI identifiers"));
        }
        Ok(bdf)
    }
    pub fn scalar(&self, d: Device, name: &'static str) -> IsgResult<u32> {
        let mut v = 0;
        call!(self, name, Device => d, *mut u32 => &mut v)?;
        Ok(v)
    }
    pub fn wide(&self, d: Device, name: &'static str) -> IsgResult<u64> {
        let mut v = 0;
        call!(self, name, Device => d, *mut u64 => &mut v)?;
        Ok(v)
    }
    pub fn indexed(&self, d: Device, name: &'static str, index: u32) -> IsgResult<u32> {
        let mut v = 0;
        call!(self, name, Device => d, u32 => index, *mut u32 => &mut v)?;
        Ok(v)
    }
    pub fn pair(&self, d: Device, name: &'static str) -> IsgResult<(u32, u32)> {
        let (mut a, mut b) = (0, 0);
        call!(self, name, Device => d, *mut u32 => &mut a, *mut u32 => &mut b)?;
        Ok((a, b))
    }
    pub fn states(&self, d: Device) -> IsgResult<Vec<u32>> {
        let mut states = [32u32; PSTATES];
        call!(self, "nvmlDeviceGetSupportedPerformanceStates", Device => d,
            *mut u32 => states.as_mut_ptr(), u32 => size_of::<[u32; PSTATES]>() as u32)?;
        let mut result = Vec::new();
        for s in states {
            if s == 32 {
                continue;
            }
            if s >= PSTATES as u32 || result.contains(&s) {
                return Err(bad("invalid NVML P-state enumeration"));
            }
            result.push(s);
        }
        Ok(result)
    }
    pub fn clock_range(&self, d: Device, state: u32) -> IsgResult<(u32, u32)> {
        let (mut min, mut max) = (0, 0);
        call!(self, "nvmlDeviceGetMinMaxClockOfPState", Device => d, u32 => 0, u32 => state, *mut u32 => &mut min, *mut u32 => &mut max)?;
        if min == 0 || min > max {
            Err(bad("invalid reported graphics clock range"))
        } else {
            Ok((min, max))
        }
    }
    pub fn modern_offset(
        &self,
        d: Device,
        domain: ClockDomain,
        state: u32,
        value: Option<i32>,
    ) -> IsgResult<ClockOffset> {
        if state >= PSTATES as u32 {
            return Err(IsgError::invalid("invalid scoped NVML P-state"));
        }
        let mut o = ClockOffset {
            version: version::<ClockOffset>(1),
            clock: domain_id(domain),
            state,
            offset: value.unwrap_or(0),
            ..Default::default()
        };
        let name = if value.is_some() {
            "nvmlDeviceSetClockOffsets"
        } else {
            "nvmlDeviceGetClockOffsets"
        };
        call!(self, name, Device => d, *mut ClockOffset => &mut o)?;
        if o.version != version::<ClockOffset>(1)
            || o.clock != domain_id(domain)
            || o.state != state
        {
            return Err(bad("NVML clock offset context mismatch"));
        }
        if value.is_none() && !(o.min..=o.max).contains(&o.offset) {
            return Err(bad("invalid NVML clock offset range"));
        }
        Ok(o)
    }
    pub fn legacy_current(&self, d: Device, domain: ClockDomain) -> IsgResult<i32> {
        let name = match domain {
            ClockDomain::Graphics => "nvmlDeviceGetGpcClkVfOffset",
            ClockDomain::Memory => "nvmlDeviceGetMemClkVfOffset",
        };
        let mut v = 0;
        call!(self, name, Device => d, *mut i32 => &mut v)?;
        Ok(v)
    }
    pub fn legacy_range(&self, d: Device, domain: ClockDomain) -> IsgResult<(i32, i32)> {
        let name = match domain {
            ClockDomain::Graphics => "nvmlDeviceGetGpcClkMinMaxVfOffset",
            ClockDomain::Memory => "nvmlDeviceGetMemClkMinMaxVfOffset",
        };
        let (mut min, mut max) = (0, 0);
        call!(self, name, Device => d, *mut i32 => &mut min, *mut i32 => &mut max)?;
        Ok((min, max))
    }
    pub fn legacy_setter(domain: ClockDomain) -> &'static str {
        match domain {
            ClockDomain::Graphics => "nvmlDeviceSetGpcClkVfOffset",
            ClockDomain::Memory => "nvmlDeviceSetMemClkVfOffset",
        }
    }
    pub fn set_legacy(&self, d: Device, domain: ClockDomain, mhz: i32) -> IsgResult<()> {
        call!(self, Self::legacy_setter(domain), Device => d, i32 => mhz)
    }
    pub fn set_power(&self, d: Device, mw: u32) -> IsgResult<()> {
        if self.has("nvmlDeviceSetPowerManagementLimit_v2") {
            let mut p = Power {
                version: version::<Power>(2),
                scope: 0,
                padding: [0; 3],
                mw,
            };
            call!(self, "nvmlDeviceSetPowerManagementLimit_v2", Device => d, *mut Power => &mut p)
        } else {
            call!(self, "nvmlDeviceSetPowerManagementLimit", Device => d, u32 => mw)
        }
    }
    pub fn set_lock(&self, d: Device, range: Option<&isg_protocol::ClockRange>) -> IsgResult<()> {
        if let Some(r) = range {
            call!(self, "nvmlDeviceSetGpuLockedClocks", Device => d, u32 => r.min_mhz, u32 => r.max_mhz)
        } else {
            call!(self, "nvmlDeviceResetGpuLockedClocks", Device => d)
        }
    }
    pub fn set_fan(&self, d: Device, fan: u32, percent: Option<u8>) -> IsgResult<()> {
        if let Some(v) = percent {
            call!(self, "nvmlDeviceSetFanSpeed_v2", Device => d, u32 => fan, u32 => u32::from(v))
        } else {
            call!(self, "nvmlDeviceSetDefaultFanSpeed_v2", Device => d, u32 => fan)
        }
    }
    pub fn fan_rpm(&self, d: Device, fan: u32) -> IsgResult<u32> {
        let mut f = FanSpeed {
            version: version::<FanSpeed>(1),
            index: fan,
            speed: 0,
        };
        call!(self, "nvmlDeviceGetFanSpeedRPM", Device => d, *mut FanSpeed => &mut f)?;
        if f.index != fan || f.version != version::<FanSpeed>(1) {
            return Err(bad("fan RPM context changed"));
        }
        Ok(f.speed)
    }
    pub fn temperature(&self, d: Device) -> IsgResult<i32> {
        let sensor = 0;
        if self.has("nvmlDeviceGetTemperatureV") {
            let mut t = Temperature {
                version: version::<Temperature>(1),
                sensor,
                degrees: 0,
            };
            call!(self, "nvmlDeviceGetTemperatureV", Device => d, *mut Temperature => &mut t)?;
            if t.sensor != sensor || t.version != version::<Temperature>(1) {
                return Err(bad("temperature context changed"));
            }
            Ok(t.degrees)
        } else {
            self.indexed(d, "nvmlDeviceGetTemperature", 0)?
                .try_into()
                .map_err(|_| bad("invalid GPU temperature"))
        }
    }
    pub fn total_ecc_errors(&self, d: Device, kind: u32, lifetime: u32) -> IsgResult<f64> {
        let mut count = 0_u64;
        call!(self, "nvmlDeviceGetTotalEccErrors", Device => d, u32 => kind, u32 => lifetime, *mut u64 => &mut count)?;
        if count > (1_u64 << 53) {
            return Err(bad(
                "ECC count exceeds the exact integer range of a telemetry reading",
            ));
        }
        Ok(count as f64)
    }
    pub fn total_energy_mj(&self, d: Device) -> IsgResult<f64> {
        let energy = self.wide(d, "nvmlDeviceGetTotalEnergyConsumption")?;
        if energy > (1_u64 << 53) {
            return Err(bad(
                "energy consumption exceeds the exact integer range of a telemetry reading",
            ));
        }
        Ok(energy as f64)
    }
    pub fn bar1_memory(&self, d: Device) -> IsgResult<Bar1Memory> {
        let mut v = Bar1Memory::default();
        call!(self, "nvmlDeviceGetBAR1MemoryInfo", Device => d, *mut Bar1Memory => &mut v)?;
        if v.used > v.total || v.free > v.total {
            return Err(bad("invalid NVML BAR1 memory readback"));
        }
        Ok(v)
    }
    pub fn memory(&self, d: Device) -> IsgResult<(u64, u64, Option<u64>)> {
        if self.has("nvmlDeviceGetMemoryInfo_v2") {
            let mut v = MemoryV2 {
                version: version::<MemoryV2>(2),
                ..Default::default()
            };
            call!(self, "nvmlDeviceGetMemoryInfo_v2", Device => d, *mut MemoryV2 => &mut v)?;
            if v.version != version::<MemoryV2>(2) || v.used > v.total || v.reserved > v.total {
                return Err(bad("invalid NVML memory v2 readback"));
            }
            Ok((v.total, v.used, Some(v.reserved)))
        } else {
            let mut v = Memory::default();
            call!(self, "nvmlDeviceGetMemoryInfo", Device => d, *mut Memory => &mut v)?;
            if v.used > v.total {
                return Err(bad("invalid NVML memory readback"));
            }
            Ok((v.total, v.used, None))
        }
    }
    pub fn utilization(&self, d: Device) -> IsgResult<(u32, u32)> {
        let mut u = Utilization::default();
        call!(self, "nvmlDeviceGetUtilizationRates", Device => d, *mut Utilization => &mut u)?;
        Ok((u.gpu, u.memory))
    }
    pub fn fields(&self, d: Device, ids: &[u32]) -> IsgResult<Vec<FieldValue>> {
        let mut values: Vec<_> = ids.iter().map(|id| FieldValue::new(*id)).collect();
        call!(self, "nvmlDeviceGetFieldValues", Device => d, i32 => values.len() as i32, *mut FieldValue => values.as_mut_ptr())?;
        Ok(values)
    }
}

#[cfg(test)]
mod field_value_tests {
    use super::*;

    fn mk(id: u32, scope: u32, kind: u32, status: NvmlReturn, data: FieldData) -> FieldValue {
        FieldValue {
            id,
            scope,
            timestamp_us: 1_000,
            latency_us: 0,
            kind,
            status,
            data,
        }
    }

    #[test]
    fn field_value_decodes_all_public_union_types_and_rejects_invalid_variants() {
        assert_eq!(
            mk(186, 0, 0, 0, FieldData { fp: 12.5 }).value(186).unwrap(),
            12.5
        );
        assert_eq!(
            mk(186, 0, 1, 0, FieldData { ui: 42 }).value(186).unwrap(),
            42.0
        );
        assert_eq!(
            mk(186, 0, 2, 0, FieldData { ul: 99 as c_ulong })
                .value(186)
                .unwrap(),
            99.0
        );
        assert_eq!(
            mk(186, 0, 3, 0, FieldData { ull: 123_456 })
                .value(186)
                .unwrap(),
            123_456.0
        );
        assert_eq!(
            mk(186, 0, 4, 0, FieldData { ll: -77 }).value(186).unwrap(),
            -77.0
        );
        assert_eq!(
            mk(186, 0, 5, 0, FieldData { si: -19 }).value(186).unwrap(),
            -19.0
        );
        assert_eq!(
            mk(186, 0, 6, 0, FieldData { us: 512 }).value(186).unwrap(),
            512.0
        );

        for bad_fp in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
            assert_eq!(
                mk(186, 0, 0, 0, FieldData { fp: bad_fp })
                    .value(186)
                    .unwrap_err()
                    .kind,
                ErrorKind::Readback
            );
        }
        assert_eq!(
            mk(186, 0, 7, 0, FieldData { ui: 0 })
                .value(186)
                .unwrap_err()
                .kind,
            ErrorKind::Readback
        );
        assert_eq!(
            mk(185, 0, 1, 0, FieldData { ui: 0 })
                .value(186)
                .unwrap_err()
                .kind,
            ErrorKind::Readback
        );
        assert_eq!(
            mk(186, 1, 1, 0, FieldData { ui: 0 })
                .value(186)
                .unwrap_err()
                .kind,
            ErrorKind::Readback
        );
        assert_eq!(
            mk(186, 0, 1, 3, FieldData { ui: 0 })
                .value(186)
                .unwrap_err()
                .kind,
            ErrorKind::Unsupported
        );
    }
}
