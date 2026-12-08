//! Synthetic Linux GPU/HID equipment. The device process owns the controls and the clock.
mod device;
mod machine;
pub mod passive_hid;
mod rule_file;
mod scan_device;
pub mod scanner;
mod scenarios;
mod sensors;
#[cfg(target_os = "linux")]
mod socket;
mod storage;

pub use machine::{Effect, Program, Rule};
pub use rule_file::parse_event;
pub use scan_device::{
    LoadFaultEffect, RestoreFault, ScanLoadFault, ScanModel, SimScanBackend, WeakNode,
};
pub use scenarios::{
    scenario_fan_policy, scenario_guard_policy, scenario_step_at, scenario_steps,
    SCENARIO_WATCHDOG_TIMEOUT_S,
};
pub use sensors::{HidPacket, HidReport};
#[cfg(target_os = "linux")]
pub use socket::{
    inspect_socket, program_named_socket, program_socket, serve, SimScanSession, VirtualClient,
};

use isg_nvml_hal::{GpuBackend, TransactionCache, VfCurrentCache, VfSample};
use isg_protocol::v04::{VfAdjustment, VfDomain, VfTable};
use isg_protocol::*;
use machine::{Actor, Machine};
use serde_json::Value;
use std::collections::BTreeMap;
use std::fs::File;
use std::io::BufReader;
use std::path::Path;
use std::sync::Arc;
use storage::Directory;

fn io_error(e: impl std::fmt::Display) -> IsgError {
    IsgError::new(ErrorKind::Io, e.to_string())
}

pub struct VirtualHardware {
    dir: Directory,
    state: Machine,
    producer: bool,
    actor: Actor,
    handles: BTreeMap<PciBdf, DeviceIdentity>,
    cache: TransactionCache,
    vf_caches: BTreeMap<PciBdf, Arc<VfCurrentCache>>,
}
impl VirtualHardware {
    pub fn open(dir: &Path, family: &str, driver: u32) -> IsgResult<Self> {
        let storage = Directory::open(dir, true).map_err(|e| match e.kind() {
            std::io::ErrorKind::Unsupported => IsgError::unsupported(e.to_string()),
            std::io::ErrorKind::PermissionDenied => {
                IsgError::new(ErrorKind::Permission, e.to_string())
            }
            _ => io_error(e),
        })?;
        Self::open_directory(storage, family, driver)
    }
    fn open_directory(dir: Directory, family: &str, driver: u32) -> IsgResult<Self> {
        dir.checked_entries().map_err(io_error)?;
        let guard = dir.lock_file("equipment.lock").map_err(io_error)?;
        guard.lock().map_err(io_error)?;
        let state = match dir.state().map_err(io_error)? {
            Some(file) => {
                serde_json::from_reader::<_, Machine>(BufReader::new(file)).map_err(io_error)?
            }
            None => {
                let s = Machine::new(family, driver)?;
                dir.save(&s).map_err(io_error)?;
                s
            }
        };
        if state.schema_version != 1 {
            return Err(IsgError::unsupported("unknown virtual equipment schema"));
        }
        let handles = state
            .devices
            .iter()
            .filter(|d| d.online)
            .map(|d| (d.identity.bdf.clone(), d.identity.clone()))
            .collect();
        Ok(Self {
            dir,
            state,
            producer: false,
            actor: Actor::default(),
            handles,
            cache: TransactionCache::default(),
            vf_caches: BTreeMap::new(),
        })
    }
    fn producer_guard(&self) -> IsgResult<File> {
        let producer_guard = self.dir.lock_file("producer.lock").map_err(io_error)?;
        if !self.producer {
            producer_guard.try_lock_shared().map_err(|_| {
                IsgError::new(ErrorKind::Conflict, "use the active simulator socket")
            })?;
        }
        Ok(producer_guard)
    }

    fn load_equipment(&self) -> IsgResult<Machine> {
        let file = self
            .dir
            .state()
            .map_err(io_error)?
            .ok_or_else(|| io_error("equipment snapshot disappeared"))?;
        serde_json::from_reader(BufReader::new(file)).map_err(io_error)
    }

    fn modify<T>(&mut self, action: impl FnOnce(&mut Machine) -> IsgResult<T>) -> IsgResult<T> {
        let _producer = self.producer_guard()?;
        let guard = self.dir.lock_file("equipment.lock").map_err(io_error)?;
        guard.lock().map_err(io_error)?;
        let mut next = if self.producer {
            self.state.clone()
        } else {
            self.load_equipment()?
        };
        let result = action(&mut next);
        self.dir.save(&next).map_err(io_error)?;
        self.state = next;
        result
    }
    // A cached sample can be polled repeatedly without rewriting the entire audit history.
    #[cfg(target_os = "linux")]
    fn poll<T>(&mut self, action: impl FnOnce(&mut Machine) -> IsgResult<T>) -> IsgResult<T> {
        let sensors = self.state.sensors.clone();
        let psu = self.state.psu.clone();
        let out = action(&mut self.state);
        if sensors != self.state.sensors || psu != self.state.psu {
            if let Err(e) = self.dir.save(&self.state) {
                self.state.sensors = sensors;
                self.state.psu = psu;
                return Err(io_error(e));
            }
        }
        out
    }
    pub fn inspect(&self) -> Value {
        self.state.inspect()
    }
    pub fn scanner(&mut self, identity: &DeviceIdentity) -> SimScanBackend<'_> {
        let identity = identity.clone();
        SimScanBackend::new(move |op| {
            let handle = self.handle(&identity.bdf)?;
            self.modify(|m| {
                m.identity(&handle)?;
                m.scan(&identity, op)
            })
        })
    }
    pub fn program(&mut self, bdf: &PciBdf, event: &Program) -> IsgResult<()> {
        let a = self.actor.clone();
        self.modify(|m| m.program(bdf, event, &a))
    }
    fn handle(&self, bdf: &PciBdf) -> IsgResult<DeviceIdentity> {
        self.handles
            .get(bdf)
            .cloned()
            .ok_or_else(|| IsgError::new(ErrorKind::DeviceLost, "enumerate a fresh GPU handle"))
    }

    fn check_session_binding(&self, identity: &DeviceIdentity) -> IsgResult<()> {
        let handle = self.handle(&identity.bdf)?;
        if handle.uuid != identity.uuid || handle.generation != identity.generation {
            return Err(IsgError::new(
                ErrorKind::Conflict,
                "GPU session binding changed",
            ));
        }
        Ok(())
    }

    fn vf_card_cache(&mut self, bdf: &PciBdf) -> Arc<VfCurrentCache> {
        if let Some(cache) = self.vf_caches.get(bdf) {
            return Arc::clone(cache);
        }
        let devices = &self.state.devices;
        self.vf_caches.retain(|address, _| {
            devices
                .iter()
                .any(|d| d.online && d.identity.bdf == *address)
        });
        Arc::clone(self.vf_caches.entry(bdf.clone()).or_default())
    }

    fn read_vf_table(
        &mut self,
        identity: &DeviceIdentity,
        domain: VfDomain,
        table: VfTable,
        ttl_ms: u64,
    ) -> IsgResult<VfSample> {
        let cache = self.vf_card_cache(&identity.bdf);
        let observe = |m: &Machine| {
            let revision = m.vf_revision(identity, domain)?;
            let source = match table {
                VfTable::Current => "sim.nvidia.graphics.current",
                VfTable::Base => "sim.nvidia.graphics.base",
            };
            let fetch = || {
                Ok(VfSample::fresh(
                    m.vf_snapshot(identity, domain, table)?,
                    m.now_ns,
                    source,
                ))
            };
            match table {
                VfTable::Base => fetch(),
                VfTable::Current => cache.read(identity, domain, revision, m.now_ns, ttl_ms, fetch),
            }
        };
        // The socket producer already owns this in-memory equipment. Direct
        // sessions take the file transaction to see writes from other processes.
        if self.producer {
            return observe(&self.state);
        }
        let _producer = self.producer_guard()?;
        let guard = self.dir.lock_file("equipment.lock").map_err(io_error)?;
        guard.lock_shared().map_err(io_error)?;
        self.state = self.load_equipment()?;
        observe(&self.state)
    }

    fn write_vf_table(
        &mut self,
        identity: &DeviceIdentity,
        domain: VfDomain,
        points: &[VfAdjustment],
    ) -> IsgResult<VfSample> {
        let cache = self.vf_card_cache(&identity.bdf);
        self.modify(|m| {
            cache.write(|| {
                let curve = m.vf_write_verified(identity, domain, points)?;
                Ok(VfSample::fresh(
                    curve,
                    m.now_ns,
                    "sim.nvidia.graphics.current",
                ))
            })
        })
    }
}
impl GpuBackend for VirtualHardware {
    fn devices(&mut self) -> IsgResult<Vec<DeviceCaps>> {
        let caps = self.state.caps()?;
        self.handles = caps
            .iter()
            .map(|d| (d.identity.bdf.clone(), d.identity.clone()))
            .collect();
        Ok(caps)
    }
    fn read(&mut self, bdf: &PciBdf, field: &Field) -> IsgResult<Setting> {
        let id = self.handle(bdf)?;
        let a = self.actor.clone();
        self.modify(|m| {
            m.identity(&id)?;
            m.access(bdf, field, None, &a)?
                .ok_or_else(|| IsgError::new(ErrorKind::Readback, "missing response"))
        })
    }
    fn write(&mut self, bdf: &PciBdf, setting: &Setting) -> IsgResult<()> {
        let id = self.handle(bdf)?;
        let a = self.actor.clone();
        self.modify(|m| {
            m.identity(&id)?;
            m.access(bdf, &setting.field(), Some(setting), &a).map(drop)
        })
    }
    fn readings(&mut self, bdf: &PciBdf, bus_epoch: u64, _now_ns: u64) -> IsgResult<Vec<Reading>> {
        let id = self.handle(bdf)?;
        self.modify(|m| {
            m.identity(&id)?;
            m.readings(bdf, bus_epoch)
        })
    }
    fn vf_read(
        &mut self,
        identity: &DeviceIdentity,
        domain: VfDomain,
        table: VfTable,
        cache_ttl_ms: u64,
    ) -> IsgResult<VfSample> {
        self.check_session_binding(identity)?;
        self.read_vf_table(identity, domain, table, cache_ttl_ms)
    }

    fn vf_write(
        &mut self,
        identity: &DeviceIdentity,
        domain: VfDomain,
        points: &[VfAdjustment],
    ) -> IsgResult<VfSample> {
        self.check_session_binding(identity)?;
        self.write_vf_table(identity, domain, points)
    }
    fn observe_gpu(
        &mut self,
        identity: &DeviceIdentity,
        bus_epoch: u64,
        _now_ns: u64,
    ) -> IsgResult<Vec<Reading>> {
        self.check_session_binding(identity)?;
        self.modify(|m| m.observe_gpu(identity, bus_epoch))
    }
    fn psu(&mut self, bdf: &PciBdf, _now_ns: u64) -> IsgResult<Option<PsuFrame>> {
        let id = self.handle(bdf)?;
        self.modify(|m| {
            m.identity(&id)?;
            m.psu(bdf, None)
        })
    }
    fn psu_for(
        &mut self,
        bdf: &PciBdf,
        connector: &str,
        _now_ns: u64,
    ) -> IsgResult<Option<PsuFrame>> {
        let id = self.handle(bdf)?;
        self.modify(|m| {
            m.identity(&id)?;
            m.psu(bdf, Some(connector))
        })
    }
    fn inject(&mut self, bdf: &PciBdf, fault: &SimFault) -> IsgResult<()> {
        let a = self.actor.clone();
        self.modify(|m| m.inject(bdf, fault, &a))
    }
    fn virtual_now_ns(&self) -> Option<u64> {
        Some(self.state.now_ns)
    }
    fn virtual_boot_id(&self) -> Option<String> {
        Some(self.state.boot_id.clone())
    }
    fn enforced_power_limit(&mut self, bdf: &PciBdf) -> IsgResult<Option<u32>> {
        self.state.identity(&self.handle(bdf)?)?;
        self.state.enforced(bdf)
    }
    fn set_context(&mut self, transaction: &str) {
        self.actor.tx_id = transaction.into();
    }
    fn transaction_cache(&mut self) -> Option<&mut TransactionCache> {
        Some(&mut self.cache)
    }
    fn verify_identity(&mut self, expected: &DeviceIdentity) -> IsgResult<()> {
        self.state.identity(expected)
    }
    fn invalidate_bindings(&mut self) {
        self.handles.clear();
        self.cache = TransactionCache::default();
        self.vf_caches.clear();
    }
}
