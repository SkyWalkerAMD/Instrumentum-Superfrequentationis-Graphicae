//! Physical device control and per-card transactions. All clock offsets use driver MHz.

mod abi;
pub mod observed;
mod real;
mod transaction;

use isg_protocol::*;
pub use real::RealGpu;
pub use transaction::*;

/// The old GPC and memory APIs cannot address a P-state.
pub const LEGACY_GLOBAL_PSTATE: u32 = u32::MAX;

pub trait GpuBackend: Send {
    fn devices(&mut self) -> IsgResult<Vec<DeviceCaps>>;
    fn read(&mut self, bdf: &PciBdf, field: &Field) -> IsgResult<Setting>;
    fn write(&mut self, bdf: &PciBdf, setting: &Setting) -> IsgResult<()>;
    fn readings(&mut self, bdf: &PciBdf, bus_epoch: u64, now_ns: u64) -> IsgResult<Vec<Reading>>;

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
