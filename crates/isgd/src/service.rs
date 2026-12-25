use crate::{os, Options};
use crate::{
    plugins::Registry,
    recording::Recording,
    scanner::{self, Task},
};
use isg_config::ConfigStore;
use isg_fan_engine::FanController;
use isg_nvml_hal::{GpuBackend, RealGpu};
use isg_protocol::*;
use isg_safeguard_engine::Safeguard;
use isg_sim::{SimScanSession, VirtualClient};
use isg_telemetry_bus::{boottime_ns, TelemetryBus};
use serde::Serialize;
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet, VecDeque};

pub(crate) fn conflict(message: impl Into<String>) -> IsgError {
    IsgError::new(ErrorKind::Conflict, message)
}

pub(crate) fn encode(value: impl Serialize) -> IsgResult<Value> {
    serde_json::to_value(value).map_err(|e| IsgError::new(ErrorKind::Internal, e.to_string()))
}

pub(crate) fn same_card(a: &DeviceIdentity, b: &DeviceIdentity) -> bool {
    a.bdf == b.bdf && !a.uuid.is_empty() && a.uuid == b.uuid
}

pub(crate) struct FanControl {
    pub(crate) policy: FanPolicy,
    pub(crate) controller: FanController,
}

pub(crate) struct GuardControl {
    pub(crate) policy: SafeguardPolicy,
    pub(crate) engine: Safeguard,
    pub(crate) last_action: Option<Value>,
}

/// The worker thread owns the hardware session and store. Each command, watchdog
/// transition and cleanup runs to completion before another actor can touch a card.
pub(crate) struct Service {
    pub(crate) opts: Options,
    pub(crate) store: ConfigStore,
    backend: Option<Box<dyn GpuBackend>>,
    backend_error: Option<IsgError>,
    hardware_lease: Option<std::fs::File>,
    pub(crate) last_discovery: std::time::Instant,
    pub(crate) boot: String,
    pub(crate) session: String,
    pub(crate) bus: TelemetryBus,
    pub(crate) caps: Vec<DeviceCaps>,
    pub(crate) blocked: BTreeMap<PciBdf, IsgError>,
    pub(crate) diagnostics: BTreeMap<PciBdf, VecDeque<IsgError>>,
    pub(crate) sleeping: bool,
    pub(crate) suspend_gate: std::sync::Arc<std::sync::atomic::AtomicBool>,
    pub(crate) fans: BTreeMap<(PciBdf, u32), FanControl>,
    pub(crate) guards: BTreeMap<(PciBdf, String), GuardControl>,
    pub(crate) psu_frames: BTreeMap<(PciBdf, String), PsuFrame>,
    pub(crate) guard_journals: BTreeMap<PciBdf, crate::desktop::GuardJournal>,
    pub(crate) last_xid: BTreeMap<PciBdf, (String, u64)>,
    pub(crate) prior_readings: BTreeMap<PciBdf, Vec<Reading>>,
    pub(crate) providers: BTreeMap<(String, String), (String, BTreeSet<String>)>,
    pub(crate) plugins: Registry,
    pub(crate) recording: Recording,
    pub(crate) scanner: Option<SimScanSession>,
    pub(crate) scan_tasks: BTreeMap<PciBdf, Task>,
    pub(crate) scan_reports: BTreeMap<PciBdf, scanner::Report>,
    pub(crate) scan_journals: BTreeMap<PciBdf, scanner::journal::Recovery>,
    pub(crate) scan_activity: tokio::sync::watch::Sender<bool>,
    pub(crate) gpu04: crate::gpu04::GpuState,
}

impl Service {
    pub(crate) fn new(opts: Options, store: ConfigStore) -> IsgResult<Self> {
        let epoch = os::instance_id().map_err(os::os_error)?;
        let boot = os::boot_id().map_err(os::os_error)?;
        let scan_journals = scanner::journal::read(&opts.state_dir)?;
        let gpu04 = crate::gpu04::GpuState::new(epoch, opts.sim);
        let recording = if opts.recover_fans {
            Recording::default()
        } else {
            Recording::new(opts.state_dir.join("recordings"))
        };
        Ok(Self {
            opts,
            store,
            backend: None,
            backend_error: None,
            hardware_lease: None,
            last_discovery: std::time::Instant::now(),
            boot,
            session: format!("isgd-{epoch:x}"),
            bus: TelemetryBus::new(epoch),
            caps: Vec::new(),
            blocked: BTreeMap::new(),
            diagnostics: BTreeMap::new(),
            sleeping: false,
            suspend_gate: Default::default(),
            fans: BTreeMap::new(),
            guards: BTreeMap::new(),
            psu_frames: BTreeMap::new(),
            guard_journals: BTreeMap::new(),
            last_xid: BTreeMap::new(),
            prior_readings: BTreeMap::new(),
            providers: BTreeMap::new(),
            plugins: Registry::default(),
            recording,
            scanner: None,
            scan_tasks: BTreeMap::new(),
            scan_reports: BTreeMap::new(),
            scan_journals,
            scan_activity: tokio::sync::watch::channel(false).0,
            gpu04,
        })
    }

    pub(crate) fn connect(&mut self) -> IsgResult<()> {
        self.gpu04.retire_nv();
        self.backend = None;
        self.scanner = None;
        let opened: IsgResult<Box<dyn GpuBackend>> = if self.opts.sim {
            VirtualClient::connect(&self.opts.sim_socket).map(|b| {
                self.scanner = Some(b.scanner_session());
                Box::new(b) as _
            })
        } else {
            RealGpu::open().and_then(|b| {
                self.claim_hardware_controller()?;
                Ok(Box::new(b) as _)
            })
        };
        match opened {
            Ok(backend) => {
                if self.opts.sim {
                    self.boot = backend.virtual_boot_id().ok_or_else(|| {
                        IsgError::new(ErrorKind::Unavailable, "virtual boot identity unavailable")
                    })?;
                }
                self.backend = Some(backend);
                self.backend_error = None;
                self.enumerate()
            }
            Err(e) => {
                self.backend_error = Some(e.clone());
                self.caps.clear();
                Err(e)
            }
        }
    }

    #[cfg(test)]
    pub(crate) fn with_test_backend(
        opts: Options,
        store: ConfigStore,
        backend: Box<dyn GpuBackend>,
        boot_override: Option<String>,
    ) -> IsgResult<Self> {
        let mut service = Self::new(opts, store)?;
        if let Some(boot) = boot_override {
            service.boot = boot;
        } else if service.opts.sim {
            service.boot = backend.virtual_boot_id().ok_or_else(|| {
                IsgError::new(ErrorKind::Unavailable, "virtual boot identity unavailable")
            })?;
        }
        service.backend = Some(backend);
        service.backend_error = None;
        service.enumerate()?;
        Ok(service)
    }

    pub(crate) fn claim_hardware_controller(&mut self) -> IsgResult<()> {
        let running = self
            .opts
            .socket
            .clone()
            .unwrap_or_else(|| self.opts.runtime_dir.join("isgd.sock"));
        if !self.opts.sim
            && running != std::path::Path::new(DEFAULT_SOCKET)
            && self.hardware_lease.is_none()
        {
            self.hardware_lease =
                Some(os::socket_lease(std::path::Path::new(DEFAULT_SOCKET)).map_err(os::os_error)?);
        }
        Ok(())
    }

    pub(crate) fn gpu(&mut self) -> IsgResult<&mut (dyn GpuBackend + 'static)> {
        self.backend.as_deref_mut().ok_or_else(|| {
            self.backend_error.clone().unwrap_or_else(|| {
                IsgError::new(ErrorKind::Unavailable, "GPU backend is not connected")
            })
        })
    }

    pub(crate) fn now(&self) -> IsgResult<u64> {
        if self.opts.sim {
            self.backend
                .as_ref()
                .and_then(|g| g.virtual_now_ns())
                .ok_or_else(|| {
                    IsgError::new(
                        ErrorKind::Unavailable,
                        "virtual device clock is unavailable",
                    )
                })
        } else {
            boottime_ns()
        }
    }

    // A simulated cold boot can race the discovery poll. A clock sample taken
    // before checking the boot ID belongs to this binding only if the ID still matches.
    pub(crate) fn bound_now(&self) -> IsgResult<u64> {
        let now = self.now()?;
        if self.opts.sim {
            let boot = self
                .backend
                .as_ref()
                .and_then(|gpu| gpu.virtual_boot_id())
                .ok_or_else(|| {
                    IsgError::new(ErrorKind::Unavailable, "virtual boot identity unavailable")
                })?;
            if boot != self.boot {
                return Err(IsgError::new(
                    ErrorKind::Stale,
                    "virtual clock belongs to a new boot, awaiting rediscovery",
                ));
            }
        }
        Ok(now)
    }

    pub(crate) fn enumerate(&mut self) -> IsgResult<()> {
        let mut devices = match self.gpu()?.devices() {
            Ok(devices) => devices,
            Err(e) => {
                self.gpu04.retire_nv();
                self.caps.clear();
                self.backend_error = Some(e.clone());
                return Err(e);
            }
        };
        self.scan_capabilities(&mut devices);
        let mut counts = BTreeMap::new();
        let mut positions = BTreeSet::new();
        let mut duplicates = BTreeSet::new();
        for cap in &devices {
            *counts.entry(cap.identity.uuid.as_str()).or_insert(0) += 1;
            if !positions.insert(&cap.identity.bdf) {
                duplicates.insert(&cap.identity.bdf);
            }
        }
        self.blocked.clear();
        for cap in &devices {
            let i = &cap.identity;
            let verified =
                if i.uuid.is_empty() || counts[i.uuid.as_str()] != 1 || duplicates.contains(&i.bdf)
                {
                    Err(conflict("GPU UUID or PCI address is missing or ambiguous"))
                } else {
                    self.store.verify_binding_on_boot(i, &self.boot)
                };
            if let Err(e) = verified {
                self.blocked.insert(i.bdf.clone(), e);
            }
        }
        self.gpu04.retain_nv(&devices);
        self.caps = devices;
        self.backend_error = None;
        Ok(())
    }

    pub(crate) fn cap(&self, bdf: &PciBdf) -> IsgResult<DeviceCaps> {
        if let Some(e) = self.blocked.get(bdf).or(self.backend_error.as_ref()) {
            return Err(e.clone());
        }
        self.caps
            .iter()
            .find(|d| &d.identity.bdf == bdf)
            .cloned()
            .ok_or_else(|| IsgError::new(ErrorKind::DeviceLost, format!("GPU {bdf} unavailable")))
    }

    pub(crate) fn writable(&mut self, bdf: &PciBdf) -> IsgResult<DeviceCaps> {
        if self.scan_journals.contains_key(bdf) {
            return Err(conflict(
                "scanner has reserved this GPU pending verified recovery",
            ));
        }
        self.safety_writable(bdf)
    }

    pub(crate) fn safety_writable(&mut self, bdf: &PciBdf) -> IsgResult<DeviceCaps> {
        if self.paused() {
            return Err(conflict("sleep preparation is active"));
        }
        self.device_write_access(bdf)
    }
    pub(crate) fn paused(&self) -> bool {
        self.sleeping || self.suspend_gate.load(std::sync::atomic::Ordering::Acquire)
    }

    pub(crate) fn device_write_access(&mut self, bdf: &PciBdf) -> IsgResult<DeviceCaps> {
        if self.opts.sim && self.gpu()?.virtual_boot_id().as_ref() != Some(&self.boot) {
            return Err(conflict(
                "virtual hardware boot changed; rebinding required",
            ));
        }
        if self.store.maintenance(bdf)? {
            return Err(IsgError::new(
                ErrorKind::Permission,
                "card is in read-only maintenance",
            ));
        }
        let cap = self.cap(bdf)?;
        self.gpu()?.verify_identity(&cap.identity)?;
        Ok(cap)
    }

    pub(crate) fn backend_connected(&self) -> bool {
        self.backend.is_some() && self.backend_error.is_none()
    }

    pub(crate) fn note(&mut self, bdf: &PciBdf, e: IsgError) {
        let list = self.diagnostics.entry(bdf.clone()).or_default();
        if list.back() != Some(&e) {
            tracing::warn!(device=%bdf, error=%e);
            if list.len() >= 16 {
                list.pop_front();
            }
            list.push_back(e);
        }
    }

    pub(crate) fn mode(&self) -> &'static str {
        if self.opts.sim {
            "sim"
        } else {
            "nvml"
        }
    }

    pub(crate) fn snapshot(&mut self) -> IsgResult<TelemetryFrame> {
        Ok(self.snapshot_at(self.now()?))
    }

    pub(crate) fn snapshot_at(&mut self, now: u64) -> TelemetryFrame {
        let mut frame = self.bus.snapshot(now);
        if self.paused() {
            for sample in &mut frame.samples {
                sample.stale = true;
            }
        }
        frame
    }

    pub(crate) fn selected(&self, device: Option<&PciBdf>) -> IsgResult<Vec<DeviceCaps>> {
        if let Some(e) = &self.backend_error {
            return Err(e.clone());
        }
        if let Some(bdf) = device {
            self.caps
                .iter()
                .find(|c| &c.identity.bdf == bdf)
                .cloned()
                .map(|c| vec![c])
                .ok_or_else(|| {
                    IsgError::new(ErrorKind::DeviceLost, format!("GPU {bdf} unavailable"))
                })
        } else {
            Ok(self.caps.clone())
        }
    }

    pub(crate) fn status(&mut self, device: Option<&PciBdf>) -> IsgResult<Value> {
        let caps = self.selected(device)?;
        let trials = self.store.trials()?;
        let mut devices = Vec::new();
        for c in &caps {
            let bdf = &c.identity.bdf;
            let mut diagnostics: Vec<_> = self
                .diagnostics
                .get(bdf)
                .into_iter()
                .flatten()
                .cloned()
                .collect();
            let mut settings = Vec::new();
            if let Some(e) = self.blocked.get(bdf) {
                diagnostics.push(e.clone());
            }
            if !self.paused() && !self.blocked.contains_key(bdf) {
                let mut fields = Vec::new();
                if c.power.is_some() {
                    fields.push(Field::PowerLimit);
                }
                if c.temperature_limit_c.is_some() {
                    fields.push(Field::TemperatureLimit);
                }
                if c.locked_clock_readback {
                    fields.push(Field::LockedClocks);
                }
                fields.extend(c.offsets.iter().map(|o| Field::ClockOffset {
                    domain: o.domain,
                    pstate: o.pstate,
                }));
                fields.extend(c.fans.iter().map(|f| Field::Fan { index: f.index }));
                for f in fields {
                    match self.gpu()?.read(bdf, &f) {
                        Ok(s) if s.field() == f => settings.push(s),
                        Ok(_) => diagnostics.push(IsgError::new(
                            ErrorKind::Readback,
                            "unexpected configuration field",
                        )),
                        Err(e) => diagnostics.push(e),
                    }
                }
            }
            devices.push(DeviceStatus {
                identity: c.identity.clone(),
                settings,
                pending_transaction: trials
                    .iter()
                    .find(|t| &t.identity.bdf == bdf)
                    .map(|t| t.transaction.clone()),
                maintenance: self.store.maintenance(bdf)?,
                diagnostics,
            });
        }
        let mut telemetry = self.snapshot()?;
        if let Some(c) = device.and_then(|_| caps.first()) {
            let inputs = self.source_keys(&c.identity.bdf);
            filter_telemetry(&mut telemetry, &c.identity, &inputs);
        }
        encode(StatusResult {
            mode: self.mode().into(),
            sleeping: self.paused(),
            devices,
            telemetry,
        })
    }
    pub(crate) fn source_keys(&self, bdf: &PciBdf) -> BTreeSet<StreamKey> {
        self.prior_readings
            .get(bdf)
            .into_iter()
            .flatten()
            .map(|r| r.key.clone())
            .collect()
    }
}

pub(crate) fn filter_telemetry(
    frame: &mut TelemetryFrame,
    identity: &DeviceIdentity,
    inputs: &BTreeSet<StreamKey>,
) {
    frame.samples.retain(|s| {
        s.key.device_id == identity.uuid
            || s.key.device_id == identity.bdf.as_str()
            || inputs.contains(&s.key)
    });
}
