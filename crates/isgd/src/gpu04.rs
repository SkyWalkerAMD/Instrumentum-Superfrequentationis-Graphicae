use crate::service::{conflict, encode, Service};
use crate::stress04::StressRuns;
use isg_amdgpu::{AmdObserver, SimAmd};
use isg_protocol::*;
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};

pub(crate) struct GpuState {
    amd: AmdObserver,
    #[cfg(test)]
    drm_sys_root: Option<std::path::PathBuf>,
    sim_amd: Option<SimAmd>,
    // Some NV backends start local generations at one after reconnecting.
    // Public tokens are additionally scoped to the broker's own incarnation.
    nv: BTreeMap<PciBdf, (DeviceIdentity, GpuBinding)>,
    seen_nv: BTreeSet<PciBdf>,
    seen_amd: BTreeSet<PciBdf>,
    next_generation: u64,
    pub(crate) stress: StressRuns,
}

impl GpuState {
    pub(crate) fn new(epoch: u64, simulated: bool) -> Self {
        Self {
            amd: AmdObserver::new(),
            #[cfg(test)]
            drm_sys_root: None,
            sim_amd: simulated.then(|| SimAmd::new(epoch)),
            nv: BTreeMap::new(),
            seen_nv: BTreeSet::new(),
            seen_amd: BTreeSet::new(),
            next_generation: epoch,
            stress: StressRuns::default(),
        }
    }

    #[cfg(test)]
    pub(crate) fn set_amd_observer(&mut self, amd: isg_amdgpu::AmdObserver) {
        self.amd = amd;
    }

    #[cfg(test)]
    pub(crate) fn set_drm_sys_root(&mut self, root: std::path::PathBuf) {
        self.drm_sys_root = Some(root);
    }

    pub(crate) fn new_epoch(&mut self, epoch: u64) {
        for binding in self.stress.active_bindings() {
            self.stress.invalidate(&binding);
        }
        self.nv.clear();
        self.next_generation = epoch;
        self.amd = AmdObserver::new();
        if let Some(amd) = &mut self.sim_amd {
            amd.rebind(epoch);
        }
    }

    pub(crate) fn retire_nv(&mut self) {
        for (_, (_, binding)) in std::mem::take(&mut self.nv) {
            self.stress.invalidate(&binding);
        }
    }

    pub(crate) fn retain_nv(&mut self, caps: &[DeviceCaps]) {
        for cap in caps {
            self.seen_nv.insert(cap.identity.bdf.clone());
        }
        self.nv.retain(|bdf, (native, binding)| {
            let present = caps.iter().any(|c| {
                c.identity.bdf == *bdf
                    && c.identity.generation == native.generation
                    && c.identity.uuid == native.uuid
            });
            if !present {
                self.stress.invalidate(binding);
            }
            present
        });
    }

    pub(crate) fn saw_nv(&self, bdf: &PciBdf) -> bool {
        self.seen_nv.contains(bdf)
    }

    pub(crate) fn saw_amd(&self, bdf: &PciBdf) -> bool {
        self.seen_amd.contains(bdf)
    }

    pub(crate) fn targets_sim_amd(&self, bdf: &PciBdf) -> bool {
        self.sim_amd
            .as_ref()
            .is_some_and(|amd| amd.binding().bdf == *bdf)
    }

    pub(crate) fn sim_amd_mut(&mut self) -> Option<&mut SimAmd> {
        self.sim_amd.as_mut()
    }

    pub(crate) fn alloc_generation(&mut self) -> IsgResult<u64> {
        let floor = match &self.sim_amd {
            Some(amd) => amd.binding().generation.checked_add(1).ok_or_else(|| {
                IsgError::new(ErrorKind::Internal, "GPU binding generations exhausted")
            })?,
            None => 1,
        };
        let generation = self.next_generation.max(floor);
        self.next_generation = generation.checked_add(1).ok_or_else(|| {
            IsgError::new(ErrorKind::Internal, "GPU binding generations exhausted")
        })?;
        Ok(generation)
    }

    fn nv_binding(&mut self, identity: &DeviceIdentity) -> IsgResult<GpuBinding> {
        if let Some((old, binding)) = self.nv.get(&identity.bdf) {
            if old.uuid == identity.uuid && old.generation == identity.generation {
                return Ok(binding.clone());
            }
        }
        let generation = self.next_generation;
        self.next_generation = generation.checked_add(1).ok_or_else(|| {
            IsgError::new(ErrorKind::Internal, "GPU binding generations exhausted")
        })?;
        let binding = GpuBinding {
            bdf: identity.bdf.clone(),
            uuid: Some(identity.uuid.clone()),
            generation,
            vendor: GpuVendor::Nvidia,
        };
        binding.validate()?;
        self.nv
            .insert(identity.bdf.clone(), (identity.clone(), binding.clone()));
        Ok(binding)
    }
}

fn missing(bdf: &PciBdf) -> IsgError {
    IsgError::new(ErrorKind::DeviceLost, format!("GPU {bdf} is absent"))
}

impl Service {
    fn require_gpu_mode(&self, require_sim: bool) -> IsgResult<()> {
        if require_sim && !self.opts.sim {
            return Err(IsgError::new(
                ErrorKind::Permission,
                "this request requires a simulated daemon",
            ));
        }
        Ok(())
    }

    pub(crate) fn amd_bindings(&mut self) -> IsgResult<Vec<GpuBinding>> {
        let bindings = match &self.gpu04.sim_amd {
            Some(amd) if amd.is_online() => vec![amd.binding().clone()],
            Some(_) => Vec::new(),
            None => self.gpu04.amd.enumerate()?,
        };
        for binding in &bindings {
            self.gpu04.seen_amd.insert(binding.bdf.clone());
        }
        Ok(bindings)
    }

    fn verified_nv(&mut self, cap: &DeviceCaps) -> IsgResult<GpuBinding> {
        let id = &cap.identity;
        // A cold virtual boot may arrive between the regular inventory polls.
        if self.opts.sim && self.gpu()?.virtual_boot_id().as_ref() != Some(&self.boot) {
            return Err(IsgError::new(ErrorKind::Stale, "virtual GPU boot changed"));
        }
        if self
            .caps
            .iter()
            .filter(|c| c.identity.bdf == id.bdf)
            .count()
            != 1
            || self
                .caps
                .iter()
                .filter(|c| c.identity.uuid == id.uuid)
                .count()
                != 1
            || self
                .gpu04
                .sim_amd
                .as_ref()
                .is_some_and(|a| a.binding().bdf == id.bdf)
        {
            return Err(conflict("ambiguous GPU identity"));
        }
        if let Err(e) = self.gpu()?.verify_identity(id) {
            self.gpu04.nv.remove(&id.bdf);
            return Err(e);
        }
        self.gpu04.nv_binding(id)
    }

    pub(crate) fn check_gpu_binding(
        &mut self,
        binding: &GpuBinding,
        require_sim: bool,
    ) -> IsgResult<()> {
        self.require_gpu_mode(require_sim)?;
        binding.validate()?;
        let actual = match binding.vendor {
            GpuVendor::Nvidia => {
                let cap = self
                    .caps
                    .iter()
                    .find(|c| c.identity.bdf == binding.bdf)
                    .cloned()
                    .ok_or_else(|| missing(&binding.bdf))?;
                self.verified_nv(&cap)?
            }
            GpuVendor::Amd => {
                if self.opts.sim && self.caps.iter().any(|c| c.identity.bdf == binding.bdf) {
                    return Err(conflict("ambiguous simulated GPU address"));
                }
                match &self.gpu04.sim_amd {
                    Some(amd) if amd.is_online() && amd.binding().bdf == binding.bdf => {
                        amd.binding().clone()
                    }
                    Some(_) => return Err(missing(&binding.bdf)),
                    None => return self.gpu04.amd.verify_binding(binding),
                }
            }
        };
        if actual != *binding {
            return Err(IsgError::new(ErrorKind::Stale, "GPU binding changed"));
        }
        Ok(())
    }

    pub(crate) fn check_stress_bindings(&mut self) {
        let mut invalidated = false;
        for binding in self.gpu04.stress.active_bindings() {
            if let Err(e) = self.check_gpu_binding(&binding, false) {
                if matches!(
                    e.kind,
                    ErrorKind::DeviceLost | ErrorKind::Conflict | ErrorKind::Stale
                ) {
                    self.gpu04.stress.invalidate(&binding);
                    invalidated = true;
                }
            }
        }
        if invalidated {
            self.record_v2_stress();
        }
    }

    fn with_display_state(
        &mut self,
        mut observation: GpuObservation,
        sim_now_ns: u64,
    ) -> IsgResult<GpuObservation> {
        if self.opts.sim {
            crate::drm_display04::append_simulated(&mut observation, self.bus.epoch(), sim_now_ns);
        } else {
            self.check_gpu_binding(&observation.binding, false)?;
            let now_ns = isg_telemetry_bus::boottime_ns()?;
            #[cfg(test)]
            if let Some(root) = self.gpu04.drm_sys_root.clone() {
                crate::drm_display04::append_at(&mut observation, &root, self.bus.epoch(), now_ns);
            } else {
                crate::drm_display04::append(&mut observation, self.bus.epoch(), now_ns);
            }
            #[cfg(not(test))]
            crate::drm_display04::append(&mut observation, self.bus.epoch(), now_ns);
            self.check_gpu_binding(&observation.binding, false)?;
        }
        Ok(observation)
    }

    pub(crate) fn gpu_observations(
        &mut self,
        query: GpuQuery,
        read_sensors: bool,
    ) -> IsgResult<GpuObservations> {
        self.require_gpu_mode(query.require_sim)?;
        if self.paused() {
            return Err(IsgError::new(
                ErrorKind::Unavailable,
                "GPU observation is suspended",
            ));
        }
        let matches = |bdf: &PciBdf| query.device.as_ref().is_none_or(|q| bdf == q);
        let mut devices = Vec::new();
        let mut errors = Vec::new();
        let caps: Vec<_> = self
            .caps
            .iter()
            .filter(|c| matches(&c.identity.bdf))
            .cloned()
            .collect();
        for cap in caps {
            let observation = self.verified_nv(&cap).and_then(|binding| {
                if read_sensors {
                    self.nv04_observe(&cap, binding).and_then(|gpu| {
                        let sim_now = if self.opts.sim {
                            self.recording_now_ns()?
                        } else {
                            0
                        };
                        self.with_display_state(gpu, sim_now)
                    })
                } else {
                    Ok(GpuObservation {
                        binding,
                        provider: if self.opts.sim { "sim.nvml" } else { "nvml" }.into(),
                        readings: Vec::new(),
                    })
                }
            });
            match observation {
                Ok(observation) => devices.push(observation),
                Err(e) => errors.push(e),
            }
        }
        match self.amd_bindings() {
            Ok(bindings) => {
                for binding in bindings.into_iter().filter(|b| matches(&b.bdf)) {
                    if self.opts.sim && self.caps.iter().any(|c| c.identity.bdf == binding.bdf) {
                        return Err(conflict("ambiguous simulated GPU address"));
                    }
                    if !read_sensors {
                        devices.push(GpuObservation {
                            binding,
                            provider: if self.opts.sim {
                                "sim-amdgpu"
                            } else {
                                "amdgpu-sysfs"
                            }
                            .into(),
                            readings: Vec::new(),
                        });
                        continue;
                    }
                    let epoch = self.bus.epoch();
                    if self.gpu04.sim_amd.is_some() {
                        // Stamp simulated AMD observations on the same monotonic session clock
                        // domain as simulated NVML and v2 recording lines (falling back to
                        // CLOCK_BOOTTIME only when virtual NVML is offline).
                        let now = self.recording_now_ns()?;
                        let obs = self
                            .gpu04
                            .sim_amd
                            .as_ref()
                            .expect("checked above")
                            .observe(epoch, now);
                        match self.with_display_state(obs, now) {
                            Ok(observation) => devices.push(observation),
                            Err(e) => errors.push(e),
                        }
                    } else {
                        let now = isg_telemetry_bus::boottime_ns()?;
                        match self
                            .gpu04
                            .amd
                            .observe(&binding, epoch, now)
                            .and_then(|gpu| self.with_display_state(gpu, 0))
                        {
                            Ok(observation) => devices.push(observation),
                            Err(e) => errors.push(e),
                        }
                    }
                }
            }
            Err(e) => errors.push(e),
        }
        if devices.is_empty() {
            if let Some(e) = errors.into_iter().next() {
                return Err(e);
            }
            if let Some(bdf) = &query.device {
                return Err(missing(bdf));
            }
        } else {
            for e in errors {
                tracing::debug!(error=%e, "GPU observation temporarily unavailable");
            }
        }
        devices.sort_by(|a, b| a.binding.bdf.cmp(&b.binding.bdf));
        let result = GpuObservations {
            simulated: self.opts.sim,
            devices,
        };
        if read_sensors {
            query.validate_response(&result)?;
        } else {
            query.validate_inventory_response(&result)?;
        }
        Ok(result)
    }

    fn nv_identity(
        &mut self,
        binding: &GpuBinding,
        require_sim: bool,
    ) -> IsgResult<DeviceIdentity> {
        self.check_gpu_binding(binding, require_sim)?;
        self.gpu04
            .nv
            .get(&binding.bdf)
            .map(|(id, _)| id.clone())
            .ok_or_else(|| missing(&binding.bdf))
    }

    fn check_new_gpu_work(&self, bdf: &PciBdf) -> IsgResult<()> {
        if self.paused() {
            return Err(conflict("sleep preparation is active"));
        }
        if self.store.maintenance(bdf)? {
            return Err(IsgError::new(
                ErrorKind::Permission,
                "card is in read-only maintenance",
            ));
        }
        Ok(())
    }

    pub(crate) fn dispatch_v04(&mut self, cmd: V04Command) -> IsgResult<Value> {
        match cmd {
            V04Command::GpuObservations(q) => self.gpu_observations(q, true).and_then(encode),
            V04Command::GpuInventory(q) => self.gpu_observations(q, false).and_then(encode),
            V04Command::StressStart(plan) => {
                plan.validate()?;
                self.check_gpu_binding(&plan.binding, plan.require_sim)?;
                self.check_new_gpu_work(&plan.binding.bdf)?;
                self.claim_hardware_controller()?;
                self.sync_v2_recording_session();
                let status = self.gpu04.stress.start(plan, self.opts.sim)?;
                self.track_stress_start(&status);
                encode(status)
            }
            V04Command::StressStatus(q) => {
                self.require_gpu_mode(q.require_sim)?;
                let status = self.gpu04.stress.status(&q)?;
                self.record_v2_stress_snapshot(&status);
                encode(status)
            }
            V04Command::StressCancel(q) => {
                self.require_gpu_mode(q.require_sim)?;
                let status = self.gpu04.stress.cancel(&q)?;
                self.record_v2_stress_snapshot(&status);
                encode(status)
            }
            V04Command::VfRead(q) => {
                let id = self.nv_identity(&q.binding, q.require_sim)?;
                self.nv04_read(q, &id).and_then(encode)
            }
            V04Command::VfWrite(q) => {
                let id = self.nv_identity(&q.binding, q.require_sim)?;
                let result = self.nv04_write(q, &id)?;
                self.record_v2_observations(true);
                encode(result)
            }
            V04Command::AmdTuningRead(q) => {
                self.check_gpu_binding(&q.binding, q.require_sim)?;
                match &self.gpu04.sim_amd {
                    Some(amd) => amd.read(&q),
                    None => self.gpu04.amd.read_tuning(&q),
                }
                .and_then(encode)
            }
            V04Command::AmdTuningWrite(q) => {
                self.check_gpu_binding(&q.binding, q.require_sim)?;
                self.check_new_gpu_work(&q.binding.bdf)?;
                let state = self
                    .gpu04
                    .sim_amd
                    .as_mut()
                    .ok_or_else(|| {
                        IsgError::unsupported("physical AMD tuning writes are unavailable")
                    })?
                    .write(&q)?;
                self.record_v2_observations(true);
                encode(state)
            }
        }
    }
}
