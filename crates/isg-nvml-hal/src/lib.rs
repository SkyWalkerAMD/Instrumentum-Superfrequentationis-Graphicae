//! Physical device control and per-card transactions. All clock offsets use driver MHz.

mod abi;
mod gpu_observation;
pub mod observed;
mod real;
mod transaction;
mod vf_cache;
mod vf_validation;

pub use gpu_observation::pcie_observations;
use isg_protocol::v04::{VfAdjustment, VfDomain, VfTable};
use isg_protocol::*;
pub use real::RealGpu;
pub use transaction::*;
pub use vf_cache::{VfCurrentCache, VfSample, DEFAULT_VF_CACHE_MS};
pub use vf_validation::{apply_vf_offsets, validate_vf_observation, verify_vf_curve};

/// The old GPC and memory APIs cannot address a P-state.
pub const LEGACY_GLOBAL_PSTATE: u32 = u32::MAX;

pub trait GpuBackend: Send {
    fn devices(&mut self) -> IsgResult<Vec<DeviceCaps>>;
    fn read(&mut self, bdf: &PciBdf, field: &Field) -> IsgResult<Setting>;
    fn write(&mut self, bdf: &PciBdf, setting: &Setting) -> IsgResult<()>;
    fn readings(&mut self, bdf: &PciBdf, bus_epoch: u64, now_ns: u64) -> IsgResult<Vec<Reading>>;

    /// A client observation must leave any destructive event dequeue to the watchdog.
    fn observe_gpu(
        &mut self,
        identity: &DeviceIdentity,
        bus_epoch: u64,
        now_ns: u64,
    ) -> IsgResult<Vec<Reading>> {
        self.verify_identity(identity)?;
        let mut readings = self.readings(&identity.bdf, bus_epoch, now_ns)?;
        self.verify_identity(identity)?;
        pcie_observations(&mut readings);
        Ok(readings)
    }

    /// Read the exact table exposed by the selected adapter and clock domain.
    fn vf_read(
        &mut self,
        identity: &DeviceIdentity,
        domain: VfDomain,
        table: VfTable,
        _cache_ttl_ms: u64,
    ) -> IsgResult<VfSample> {
        self.verify_identity(identity)?;
        Err(IsgError::unsupported(format!(
            "{domain:?} {table:?} V/F points have no same-domain getter on this backend"
        )))
    }

    /// Apply a sparse update and independently read the full table inside the device transaction.
    fn vf_write(
        &mut self,
        identity: &DeviceIdentity,
        domain: VfDomain,
        _points: &[VfAdjustment],
    ) -> IsgResult<VfSample> {
        self.verify_identity(identity)?;
        Err(IsgError::unsupported(format!(
            "{domain:?} V/F points have no exact setter with same-domain readback on this backend"
        )))
    }

    fn psu(&mut self, _bdf: &PciBdf, _now_ns: u64) -> IsgResult<Option<PsuFrame>> {
        Ok(None)
    }
    fn psu_for(
        &mut self,
        bdf: &PciBdf,
        connector: &str,
        now_ns: u64,
    ) -> IsgResult<Option<PsuFrame>> {
        Ok(self.psu(bdf, now_ns)?.filter(|f| f.connector == connector))
    }
    fn inject(&mut self, _bdf: &PciBdf, _fault: &SimFault) -> IsgResult<()> {
        Err(IsgError::unsupported(
            "fault injection requires a virtual GPU",
        ))
    }
    fn virtual_now_ns(&self) -> Option<u64> {
        None
    }
    fn virtual_boot_id(&self) -> Option<String> {
        None
    }
    fn enforced_power_limit(&mut self, _bdf: &PciBdf) -> IsgResult<Option<u32>> {
        Ok(None)
    }
    fn transaction_cache(&mut self) -> Option<&mut TransactionCache> {
        None
    }
    fn set_context(&mut self, _transaction: &str) {}
    fn invalidate_bindings(&mut self) {}
    fn verify_identity(&mut self, expected: &DeviceIdentity) -> IsgResult<()> {
        let caps = find_device(self.devices()?, &expected.bdf)?;
        if same_binding(&caps.identity, expected) {
            Ok(())
        } else {
            Err(IsgError::new(
                ErrorKind::Conflict,
                "GPU identity or generation changed",
            ))
        }
    }
}

fn same_binding(a: &DeviceIdentity, b: &DeviceIdentity) -> bool {
    a.bdf == b.bdf && !a.uuid.is_empty() && a.uuid == b.uuid && a.generation == b.generation
}

fn find_device(devices: Vec<DeviceCaps>, bdf: &PciBdf) -> IsgResult<DeviceCaps> {
    let mut ids = std::collections::BTreeSet::new();
    let mut addresses = std::collections::BTreeSet::new();
    for device in &devices {
        if device.identity.uuid.is_empty()
            || !ids.insert(&device.identity.uuid)
            || !addresses.insert(&device.identity.bdf)
        {
            return Err(IsgError::new(
                ErrorKind::Conflict,
                "ambiguous physical GPU identity",
            ));
        }
    }
    devices
        .into_iter()
        .find(|d| &d.identity.bdf == bdf)
        .ok_or_else(|| IsgError::new(ErrorKind::DeviceLost, format!("GPU {bdf} is unavailable")))
}
