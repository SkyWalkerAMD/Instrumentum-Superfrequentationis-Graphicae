use crate::service::{conflict, Service};
use isg_nvml_hal::VfSample;
use isg_protocol::v04::{
    GpuBinding, GpuObservation, GpuVendor, VfDomain, VfRead, VfResult, VfTable, VfWrite,
};
use isg_protocol::{DeviceCaps, DeviceIdentity, ErrorKind, IsgError, IsgResult};

fn check_binding(binding: &GpuBinding, native: &DeviceIdentity) -> IsgResult<()> {
    if binding.vendor != GpuVendor::Nvidia
        || binding.bdf != native.bdf
        || binding.uuid.as_deref() != Some(native.uuid.as_str())
        || native.uuid.is_empty()
    {
        return Err(conflict("NVIDIA PCI address or UUID changed"));
    }
    Ok(())
}

fn vf_result(
    binding: GpuBinding,
    simulated: bool,
    domain: VfDomain,
    table: VfTable,
    sample: VfSample,
) -> VfResult {
    VfResult {
        binding,
        simulated,
        domain,
        table,
        curve: sample.curve,
        sampled_at_ns: sample.sampled_at_ns,
        cache_age_ms: sample.cache_age_ms,
        cached: sample.cached,
        source: sample.source,
    }
}

impl Service {
    pub(crate) fn nv04_observe(
        &mut self,
        cap: &DeviceCaps,
        public: GpuBinding,
    ) -> IsgResult<GpuObservation> {
        check_binding(&public, &cap.identity)?;
        if self.paused() {
            return Err(IsgError::new(
                ErrorKind::Unavailable,
                "GPU observation is suspended",
            ));
        }
        let now = self.bound_now()?;
        let epoch = self.bus.epoch();
        let mut readings = self.gpu()?.observe_gpu(&cap.identity, epoch, now)?;
        // The legacy simulator also returns the attached PSU. Its connector
        // samples belong to the PSU identity, which has its own telemetry API.
        readings.retain(|reading| {
            reading.key.device_id == cap.identity.uuid
                || reading.key.device_id == cap.identity.bdf.as_str()
        });
        Ok(GpuObservation {
            binding: public,
            provider: if self.opts.sim { "sim.nvml" } else { "nvml" }.into(),
            readings,
        })
    }

    fn nv04_access(
        &self,
        binding: &GpuBinding,
        native: &DeviceIdentity,
        require_sim: bool,
    ) -> IsgResult<()> {
        check_binding(binding, native)?;
        if require_sim && !self.opts.sim {
            return Err(conflict("V/F request requires a simulated GPU"));
        }
        if self.paused() {
            return Err(IsgError::new(
                ErrorKind::Unavailable,
                "V/F access is suspended",
            ));
        }
        self.bound_now()?;
        Ok(())
    }

    pub(crate) fn nv04_read(
        &mut self,
        request: VfRead,
        native: &DeviceIdentity,
    ) -> IsgResult<VfResult> {
        self.nv04_access(&request.binding, native, request.require_sim)?;
        let ttl_ms = self.opts.vf_cache_ms;
        let sample = self
            .gpu()?
            .vf_read(native, request.domain, request.table, ttl_ms)?;
        Ok(vf_result(
            request.binding,
            self.opts.sim,
            request.domain,
            request.table,
            sample,
        ))
    }

    pub(crate) fn nv04_write(
        &mut self,
        request: VfWrite,
        native: &DeviceIdentity,
    ) -> IsgResult<VfResult> {
        self.nv04_access(&request.binding, native, request.require_sim)?;
        self.writable(&native.bdf)?;
        if self.scan_tasks.contains_key(&native.bdf) || self.trial_for(&native.bdf)?.is_some() {
            return Err(conflict("a scan or trial has reserved this GPU"));
        }
        let sample = self
            .gpu()?
            .vf_write(native, request.domain, &request.points)?;
        Ok(vf_result(
            request.binding,
            self.opts.sim,
            request.domain,
            VfTable::Current,
            sample,
        ))
    }
}
