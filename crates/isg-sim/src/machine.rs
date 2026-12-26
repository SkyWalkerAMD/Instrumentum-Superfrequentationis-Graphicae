use crate::{device::*, sensors::*};
use isg_protocol::*;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Actor {
    pub role: String,
    #[serde(default)]
    pub peer_role: String,
    pub pid: u32,
    pub session: u64,
    pub tx_id: String,
}
impl Default for Actor {
    fn default() -> Self {
        Self {
            role: "direct".into(),
            peer_role: "direct".into(),
            pid: std::process::id(),
            session: 0,
            tx_id: String::new(),
        }
    }
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Operation {
    pub seq: u64,
    pub boot_id: String,
    pub device_epoch: u64,
    pub device: String,
    pub bdf: PciBdf,
    pub uuid: String,
    #[serde(flatten)]
    pub actor: Actor,
    pub operation: String,
    pub symbol: String,
    pub called: bool,
    pub direction: String,
    pub field: Field,
    pub setting: Option<Setting>,
    pub unit: String,
    pub at_ns: u64,
    pub reply_ns: Option<u64>,
    pub status: String,
    pub accepted: bool,
    pub changed: bool,
    pub readback: Option<Setting>,
}
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "effect", rename_all = "snake_case", deny_unknown_fields)]
pub enum Effect {
    Reject { status: ErrorKind },
    WrongRead { value: Setting, unit: String },
    CommitDropAck,
    DelayReply { delay_ms: u64 },
}
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Rule {
    pub device_epoch: u64,
    pub operation: String,
    pub field: Field,
    pub nth: u64,
    pub effect: Effect,
    #[serde(default)]
    pub role: Option<String>,
    #[serde(default = "required")]
    pub required: bool,
}
fn required() -> bool {
    true
}
#[derive(Clone, Serialize, Deserialize)]
pub struct FaultEntry {
    pub target: String,
    pub rule: Rule,
    after_write: bool,
    restore_only: bool,
    #[serde(default)]
    restore_value: Option<Setting>,
}
#[derive(Clone, Serialize, Deserialize)]
pub struct LateReply {
    pub request_seq: u64,
    pub boot_id: String,
    pub bdf: PciBdf,
    pub device_epoch: u64,
    pub session: u64,
    pub due_ns: u64,
    pub discarded_at_ns: Option<u64>,
    pub reason: Option<String>,
    #[serde(default)]
    pub awaited: bool,
    #[serde(default)]
    pub requested: Option<Setting>,
    #[serde(default)]
    pub read_at_request: Option<Setting>,
    #[serde(default)]
    pub status: Option<ErrorKind>,
    #[serde(default)]
    pub completed_at_ns: Option<u64>,
    #[serde(default)]
    pub changed: bool,
}
#[derive(Clone, Serialize, Deserialize)]
pub struct Machine {
    pub schema_version: u32,
    pub family: String,
    pub driver: u32,
    pub version: String,
    pub boot_id: String,
    pub now_ns: u64,
    pub sleeping: bool,
    pub symbols: BTreeSet<String>,
    pub init_error: Option<ErrorKind>,
    #[serde(default = "required")]
    pub library_present: bool,
    pub devices: Vec<Gpu>,
    pub sensors: BTreeMap<String, Vec<Source>>,
    pub psu: Psu,
    rules: Vec<FaultEntry>,
    counts: BTreeMap<String, u64>,
    pub operations: Vec<Operation>,
    #[serde(default)]
    pub late_replies: Vec<LateReply>,
}
#[derive(Clone, Serialize, Deserialize)]
#[serde(tag = "event", rename_all = "snake_case", deny_unknown_fields)]
pub enum Program {
    At {
        at_ms: u64,
    },
    ColdBoot {
        boot_id: String,
    },
    DriverVersion {
        version: String,
    },
    Initialization {
        error: Option<ErrorKind>,
    },
    Library {
        available: bool,
    },
    Capture {
        stream: String,
        value: f64,
    },
    GpuReset,
    ScannerConfig {
        model: crate::ScanModel,
    },
    ScannerBaseline {
        offsets_mhz: Vec<i32>,
        lock: VfLock,
    },
    PassiveHid {
        record: isg_plugin_sdk::HidRecord,
    },
    MoveGpu {
        bdf: PciBdf,
    },
    RpmSupport {
        available: bool,
    },
    Scope {
        field: Field,
        write: bool,
        status: Option<ErrorKind>,
    },
    PsuOnline {
        online: bool,
    },
    PsuIdentity {
        serial: String,
    },
    HidCapture {
        connector: String,
        currents_ma: Option<[Option<u32>; 6]>,
        alarm: Option<bool>,
    },
    HidReport(HidPacket),
    HidFail {
        connector: String,
        stream: String,
        status: SampleStatus,
    },
    Rule {
        rule: Rule,
    },
    AssertRulesConsumed,
    MemoryLock {
        range: Option<ClockRange>,
    },
    Inject {
        fault: SimFault,
    },
}
pub fn unit(f: &Field) -> &'static str {
    match f {
        Field::PowerLimit => "mW",
        Field::TemperatureLimit => "C",
        Field::ClockOffset { .. } | Field::LockedClocks => "MHz",
        Field::Fan { .. } => "%",
    }
}
fn operation(f: &Field, write: bool) -> String {
    let action = if write { "set" } else { "get" };
    let field = match f {
        Field::PowerLimit => "power_limit",
        Field::TemperatureLimit => "temperature_limit",
        Field::ClockOffset { .. } => "clock_offset",
        Field::LockedClocks => "locked_clocks",
        Field::Fan { .. } => "fan",
    };
    format!("{action}_{field}")
}
fn error(kind: ErrorKind) -> IsgError {
    let msg = match kind {
        ErrorKind::Permission => "NO_PERMISSION",
        ErrorKind::Timeout => "TIMEOUT",
        ErrorKind::Unsupported => "NOT_SUPPORTED",
        ErrorKind::Invalid => "INVALID_ARGUMENT",
        ErrorKind::DeviceLost => "GPU_IS_LOST",
        _ => "injected simulator error",
    };
    IsgError::new(kind, msg)
}
impl Machine {
    pub fn new(family: &str, driver: u32) -> IsgResult<Self> {
        if family != "modern-pair" {
            return Err(IsgError::invalid("unknown simulator family"));
        }
        let version = driver_version(driver)?.into();
        let mut devices = vec![Gpu::new(false, driver)];
        let psu = Psu::new(&devices[0]);
        if driver != 535 {
            devices.push(Gpu::new(true, driver))
        }
        let sensors = devices
            .iter()
            .map(|d| (d.label.clone(), gpu_sources(d)))
            .collect();
        Ok(Self {
            schema_version: 1,
            family: family.into(),
            driver,
            version,
            boot_id: "boot-1".into(),
            now_ns: 0,
            sleeping: false,
            symbols: exports(driver),
            init_error: None,
            library_present: true,
            devices,
            sensors,
            psu,
            rules: vec![],
            counts: BTreeMap::new(),
            operations: vec![],
            late_replies: vec![],
        })
    }
    pub fn caps(&self) -> IsgResult<Vec<DeviceCaps>> {
        self.available()?;
        for s in [
            "nvmlInit_v2",
            "nvmlSystemGetDriverVersion",
            "nvmlDeviceGetCount_v2",
            "nvmlDeviceGetHandleByIndex_v2",
            "nvmlDeviceGetUUID",
            "nvmlDeviceGetPciInfo_v3",
        ] {
            if !self.symbols.contains(s) {
                return Err(IsgError::unsupported(format!("symbol_missing: {s}")));
            }
        }
        Ok(self
            .devices
            .iter()
            .filter(|d| d.online)
            .map(|d| d.caps(&self.version, &self.symbols))
            .collect())
    }
    fn raw_index(&self, bdf: &PciBdf) -> IsgResult<usize> {
        self.devices
            .iter()
            .position(|d| &d.identity.bdf == bdf)
            .ok_or_else(lost)
    }
    pub fn active(&self, bdf: &PciBdf) -> IsgResult<usize> {
        self.available()?;
        let i = self.raw_index(bdf)?;
        let d = &self.devices[i];
        if !d.online {
            return Err(lost());
        }
        if d.identity.uuid.is_empty()
            || self
                .devices
                .iter()
                .filter(|other| {
                    other.online
                        && (other.identity.uuid == d.identity.uuid
                            || other.identity.bdf == d.identity.bdf)
                })
                .count()
                != 1
        {
            return Err(IsgError::new(
                ErrorKind::Conflict,
                "ambiguous GPU UUID or PCI location",
            ));
        }
        Ok(i)
    }
    fn available(&self) -> IsgResult<()> {
        if !self.library_present {
            return Err(IsgError::new(
                ErrorKind::Unavailable,
                "simulated NVML library absent",
            ));
        }
        if let Some(e) = self.init_error {
            return Err(IsgError::new(
                e,
                format!("simulated nvmlInit_v2 failed: {}", error(e).message),
            ));
        }
        Ok(())
    }
    pub fn identity(&self, expected: &DeviceIdentity) -> IsgResult<()> {
        self.identity_index(expected).map(|_| ())
    }
    pub(crate) fn identity_index(&self, expected: &DeviceIdentity) -> IsgResult<usize> {
        let i = self.active(&expected.bdf)?;
        let d = &self.devices[i];
        if d.identity.uuid != expected.uuid || d.identity.generation != expected.generation {
            return Err(IsgError::new(
                ErrorKind::Conflict,
                "GPU identity or handle epoch changed",
            ));
        }
        Ok(i)
    }
    fn counter_key(&self, i: usize, f: &Field, op: &str) -> String {
        format!(
            "{}/{}/{}/{}/{f:?}",
            self.boot_id, self.devices[i].label, self.devices[i].identity.generation, op
        )
    }
    fn rule(
        &mut self,
        i: usize,
        f: &Field,
        op: &str,
        effect: Effect,
        after_write: bool,
        restore_only: bool,
    ) -> IsgResult<()> {
        let key = self.counter_key(i, f, op);
        let nth = self.counts.get(&key).copied().unwrap_or(0) + 1;
        self.add_rule(
            i,
            Rule {
                device_epoch: self.devices[i].identity.generation,
                operation: op.into(),
                field: f.clone(),
                nth,
                effect,
                role: None,
                required: true,
            },
            after_write,
            restore_only,
        )
    }
    fn add_rule(
        &mut self,
        i: usize,
        r: Rule,
        after_write: bool,
        restore_only: bool,
    ) -> IsgResult<()> {
        let d = &self.devices[i];
        let write = r.operation == operation(&r.field, true);
        if r.nth == 0
            || r.device_epoch < d.identity.generation
            || (!write && r.operation != operation(&r.field, false))
            || (write && matches!(r.effect, Effect::WrongRead { .. }))
            || (!write && matches!(r.effect, Effect::CommitDropAck))
        {
            return Err(IsgError::invalid(
                "invalid call number, epoch, direction or operation",
            ));
        }
        if let Effect::WrongRead { value, .. } = &r.effect {
            if value.field() != r.field {
                return Err(IsgError::invalid("wrong-read field mismatch"));
            }
        }
        if r.device_epoch == d.identity.generation
            && self
                .counts
                .get(&self.counter_key(i, &r.field, &r.operation))
                .is_some_and(|n| r.nth <= *n)
        {
            return Err(IsgError::invalid("fault call already passed"));
        }
        if self.rules.iter().any(|e| {
            e.target == d.label
                && e.rule.device_epoch == r.device_epoch
                && e.rule.operation == r.operation
                && e.rule.field == r.field
                && e.rule.nth == r.nth
                && (e.rule.role.is_none() || r.role.is_none() || e.rule.role == r.role)
        }) {
            return Err(IsgError::new(
                ErrorKind::Conflict,
                "overlapping call faults",
            ));
        }
        let restore_value = if restore_only {
            d.stored(&r.field).ok()
        } else {
            None
        };
        self.rules.push(FaultEntry {
            target: d.label.clone(),
            rule: r,
            after_write,
            restore_only,
            restore_value,
        });
        Ok(())
    }
    pub fn access(
        &mut self,
        bdf: &PciBdf,
        f: &Field,
        request: Option<&Setting>,
        actor: &Actor,
    ) -> IsgResult<Option<Setting>> {
        let i = self.raw_index(bdf)?;
        let online = self.active(bdf);
        let d = &self.devices[i];
        let write = request.is_some();
        let op = operation(f, write);
        let reset = matches!(
            request,
            Some(Setting::LockedClocks { range: None } | Setting::Fan { percent: None, .. })
        );
        let sym = symbol(f, write, reset);
        let has = if !write && *f == Field::LockedClocks {
            d.exact_lock
        } else {
            self.symbols.contains(sym)
        };
        let target_read_missing = !write
            && matches!(f, Field::Fan { .. })
            && matches!(
                d.stored(f),
                Ok(Setting::Fan {
                    percent: Some(_),
                    ..
                })
            )
            && !self.symbols.contains("nvmlDeviceGetTargetFanSpeed");
        let mut log = Operation {
            seq: self.operations.len() as u64 + 1,
            boot_id: self.boot_id.clone(),
            device_epoch: d.identity.generation,
            device: d.label.clone(),
            bdf: bdf.clone(),
            uuid: d.identity.uuid.clone(),
            actor: actor.clone(),
            operation: op.clone(),
            symbol: sym.into(),
            called: false,
            direction: if write { "write" } else { "read" }.into(),
            field: f.clone(),
            setting: request.cloned(),
            unit: unit(f).into(),
            at_ns: self.now_ns,
            reply_ns: Some(self.now_ns),
            status: "ok".into(),
            accepted: false,
            changed: false,
            readback: None,
        };
        let outcome = (|| {
            online?;
            if !has || target_read_missing {
                if sym == "simExactLockPolicy" {
                    return Err(IsgError::unsupported(
                        "exact locked-clock policy readback unavailable",
                    ));
                }
                return Err(IsgError::unsupported(format!(
                    "symbol_missing: {}",
                    if target_read_missing {
                        "nvmlDeviceGetTargetFanSpeed"
                    } else {
                        sym
                    }
                )));
            }
            log.called = true;
            let key = self.counter_key(i, f, &op);
            let nth = self.counts.entry(key).or_default();
            *nth += 1;
            let nth = *nth;
            let label = &self.devices[i].label;
            let epoch = self.devices[i].identity.generation;
            let mut matches = None;
            for (index, e) in self.rules.iter_mut().enumerate().filter(|(_, e)| {
                e.target == *label
                    && e.rule.device_epoch == epoch
                    && &e.rule.field == f
                    && e.rule.operation == op
                    && e.rule.nth == nth
                    && e.rule.role.as_ref().is_none_or(|r| r == &actor.role)
            }) {
                let default_power = matches!(request,Some(Setting::PowerLimit{mw}) if *mw == self.devices[i].power.default_mw);
                let restore = reset
                    || actor.role == "recover-fans"
                    || request == e.restore_value.as_ref()
                    || default_power;
                if e.after_write || (e.restore_only && !restore) {
                    e.rule.nth += 1
                } else {
                    matches = Some(index)
                }
            }
            let fault = matches.map(|idx| self.rules.remove(idx).rule.effect);
            match &fault {
                Some(Effect::Reject { status }) => return Err(error(*status)),
                Some(Effect::DelayReply { delay_ms }) if *delay_ms > 0 => {
                    let due_ns = self
                        .now_ns
                        .checked_add(
                            delay_ms
                                .checked_mul(1_000_000)
                                .ok_or_else(|| IsgError::invalid("delay overflow"))?,
                        )
                        .ok_or_else(|| IsgError::invalid("delay overflow"))?;
                    log.reply_ns = Some(due_ns);
                    self.late_replies.push(LateReply {
                        request_seq: log.seq,
                        boot_id: log.boot_id.clone(),
                        bdf: bdf.clone(),
                        device_epoch: epoch,
                        session: actor.session,
                        due_ns,
                        discarded_at_ns: None,
                        reason: None,
                        awaited: actor.session != 0 && actor.role != "external",
                        requested: request.cloned(),
                        read_at_request: if write {
                            None
                        } else {
                            self.devices[i].stored(f).ok()
                        },
                        status: self.devices[i].call_status(f, write),
                        completed_at_ns: None,
                        changed: false,
                    });
                    return Err(error(ErrorKind::Timeout));
                }
                Some(Effect::WrongRead { value, unit: given }) => {
                    if given != unit(f) {
                        return Err(IsgError::new(ErrorKind::Readback, "readback unit mismatch"));
                    }
                    log.readback = Some(value.clone());
                    return Ok(log.readback.clone());
                }
                _ => {}
            }
            if let Some(status) = self.devices[i].call_status(f, write) {
                return Err(error(status));
            }
            if let Some(req) = request {
                let accepted = self.devices[i].accepted(req)?;
                log.changed = self.devices[i].put(accepted)?;
                log.accepted = true;
                let d = &self.devices[i];
                let sources = self.sensors.get_mut(&d.label).unwrap();
                refresh_settings(sources, d, f, self.now_ns)?;
                for r in &mut self.rules {
                    if r.target == d.label
                        && r.rule.device_epoch == d.identity.generation
                        && r.rule.field == *f
                    {
                        r.after_write = false
                    }
                }
                if matches!(fault, Some(Effect::CommitDropAck)) {
                    log.reply_ns = None;
                    return Err(IsgError::new(
                        ErrorKind::Timeout,
                        "TIMEOUT: device accepted request; acknowledgement lost",
                    ));
                }
                Ok(None)
            } else {
                let v = self.devices[i].stored(f)?;
                log.readback = Some(v.clone());
                Ok(Some(v))
            }
        })();
        if let Err(e) = &outcome {
            log.status = e.message.clone()
        }
        // An attempted scalar setter can time out before completion. Readers
        // refresh on dispatch, and put() advances the revision again if a late
        // acknowledgement actually commits the setting.
        if write
            && log.called
            && !log.accepted
            && matches!(
                f,
                Field::LockedClocks
                    | Field::ClockOffset {
                        domain: ClockDomain::Graphics,
                        pstate: 0 | LEGACY
                    }
            )
        {
            self.devices[i].bump_vf_revision();
        }
        if write && matches!(f, Field::ClockOffset { .. }) {
            let d = &mut self.devices[i];
            if matches!(&outcome,Err(e) if e.kind==ErrorKind::Permission) && !d.denied.contains(f) {
                d.denied.push(f.clone())
            }
            if log.called
                && matches!(&outcome,Err(e) if e.kind==ErrorKind::Unsupported)
                && !d.unsupported_writes.contains(f)
            {
                d.unsupported_writes.push(f.clone());
            }
            if outcome.is_ok() {
                d.denied.retain(|v| v != f);
                d.unsupported_writes.retain(|v| v != f);
            }
        }
        if !write && outcome.is_ok() {
            if let Some(prev) = self
                .operations
                .iter()
                .rev()
                .find(|o| o.bdf == *bdf && o.field == *f && o.direction == "write")
            {
                if prev.accepted
                    && prev.actor.tx_id == actor.tx_id
                    && prev.actor.session == actor.session
                    && prev.actor.pid == actor.pid
                    && prev.boot_id == self.boot_id
                    && prev.device_epoch == self.devices[i].identity.generation
                    && prev
                        .setting
                        .as_ref()
                        .and_then(|request| self.devices[i].accepted(request).ok())
                        == log.readback
                    && !self.devices[i].verified.contains(f)
                {
                    self.devices[i].verified.push(f.clone())
                }
            }
        }
        self.operations.push(log);
        outcome
    }
    pub fn readings(&mut self, bdf: &PciBdf, bus: u64) -> IsgResult<Vec<Reading>> {
        let i = self.active(bdf)?;
        let d = &self.devices[i];
        let mut values = gpu_readings(
            self.sensors.get_mut(&d.label).unwrap(),
            d,
            &self.symbols,
            bus,
            self.now_ns,
            false,
        );
        values.extend(self.psu.reads(d, bus, self.now_ns));
        Ok(values)
    }
    pub fn observe_gpu(&mut self, id: &DeviceIdentity, bus: u64) -> IsgResult<Vec<Reading>> {
        let index = self.identity_index(id)?;
        if self.sleeping {
            return Err(IsgError::new(
                ErrorKind::Unavailable,
                "virtual GPU is asleep",
            ));
        }
        let device = &self.devices[index];
        let sources = self.sensors.get_mut(&device.label).ok_or_else(|| {
            IsgError::new(ErrorKind::Unavailable, "virtual GPU sensors unavailable")
        })?;
        ensure_pcie_sources(sources);
        let mut readings = gpu_readings(sources, device, &self.symbols, bus, self.now_ns, true);
        isg_nvml_hal::pcie_observations(&mut readings);
        Ok(readings)
    }
    pub fn psu(&mut self, bdf: &PciBdf, connector: Option<&str>) -> IsgResult<Option<PsuFrame>> {
        let i = self.active(bdf)?;
        Ok(self.psu.frame(&self.devices[i], connector, self.now_ns))
    }
    pub fn enforced(&self, bdf: &PciBdf) -> IsgResult<Option<u32>> {
        let d = &self.devices[self.active(bdf)?];
        Ok(self
            .symbols
            .contains("nvmlDeviceGetEnforcedPowerLimit")
            .then(|| d.power_mw().min(d.external_limit_mw.unwrap_or(u32::MAX))))
    }
    pub(crate) fn deliver_due_replies(&mut self) {
        for reply in self
            .late_replies
            .iter_mut()
            .filter(|r| !r.awaited && r.completed_at_ns.is_none() && r.reason.is_none())
        {
            let end_of_boot = reply.boot_id != self.boot_id;
            if end_of_boot || reply.due_ns <= self.now_ns {
                let old_device = !self.devices.iter().any(|g| {
                    g.online
                        && g.identity.bdf == reply.bdf
                        && g.identity.generation == reply.device_epoch
                });
                let reason = if end_of_boot {
                    "old_boot"
                } else if old_device {
                    "old_device_epoch"
                } else {
                    "request_timed_out"
                };
                reply.discarded_at_ns = Some(if end_of_boot {
                    self.now_ns
                } else {
                    reply.due_ns
                });
                reply.reason = Some(reason.into());
            }
        }
    }
    #[cfg(target_os = "linux")]
    pub fn finish_reply(
        &mut self,
        index: usize,
        cancel: Option<&str>,
    ) -> IsgResult<Option<Setting>> {
        let r = self.late_replies[index].clone();
        let i = self.active(&r.bdf);
        let stale = i
            .as_ref()
            .ok()
            .is_none_or(|&i| self.devices[i].identity.generation != r.device_epoch);
        let cause = if r.boot_id != self.boot_id {
            Some("old_boot")
        } else if stale {
            Some("old_device_epoch")
        } else {
            cancel
        };
        if let Some(reason) = cause {
            let state = &mut self.late_replies[index];
            state.awaited = false;
            state.discarded_at_ns = Some(self.now_ns);
            state.reason = Some(reason.into());
            return Err(IsgError::new(
                if reason == "host_barrier_timeout" {
                    ErrorKind::Timeout
                } else {
                    ErrorKind::Conflict
                },
                reason,
            ));
        }
        if self.now_ns < r.due_ns {
            return Err(IsgError::new(ErrorKind::Unavailable, "reply is not due"));
        }
        let i = i?;
        let out = (|| {
            if let Some(status) = r.status {
                return Err(error(status));
            }
            if let Some(setting) = r.requested {
                let v = self.devices[i].accepted(&setting)?;
                let field = v.field();
                self.late_replies[index].changed = self.devices[i].put(v)?;
                let d = &self.devices[i];
                refresh_settings(
                    self.sensors.get_mut(&d.label).unwrap(),
                    d,
                    &field,
                    self.now_ns,
                )?;
                for fault in &mut self.rules {
                    if fault.target == d.label
                        && fault.rule.device_epoch == r.device_epoch
                        && fault.rule.field == field
                    {
                        fault.after_write = false
                    }
                }
                Ok(None)
            } else {
                r.read_at_request.map(Some).ok_or_else(unsupported)
            }
        })();
        let state = &mut self.late_replies[index];
        state.awaited = false;
        state.completed_at_ns = Some(self.now_ns);
        state.status = out.as_ref().err().map(|e| e.kind);
        out
    }
    pub fn inject(&mut self, bdf: &PciBdf, f: &SimFault, actor: &Actor) -> IsgResult<()> {
        let i = self.raw_index(bdf)?;
        let label = self.devices[i].label.clone();
        match f {
            SimFault::Advance { ms } => {
                self.now_ns = self
                    .now_ns
                    .checked_add(
                        ms.checked_mul(1_000_000)
                            .ok_or_else(|| IsgError::invalid("time overflow"))?,
                    )
                    .ok_or_else(|| IsgError::invalid("time overflow"))?
            }
            SimFault::Temperature { c } => {
                if !(-100..=250).contains(c) {
                    return Err(IsgError::invalid("invalid synthetic temperature"));
                }
                capture_gpu(
                    self.sensors.get_mut(&label).unwrap(),
                    "gpu_temperature",
                    f64::from(*c),
                    self.now_ns,
                )?
            }
            SimFault::Xid { code } => {
                capture_gpu(
                    self.sensors.get_mut(&label).unwrap(),
                    "xid",
                    f64::from(*code),
                    self.now_ns,
                )?;
                self.devices[i].scan_xid();
            }
            SimFault::Psu { frame } => self.psu.inject(frame, self.now_ns)?,
            SimFault::Stale { metric } => {
                let mut found = false;
                for s in self.sensors.get_mut(&label).unwrap().iter_mut().chain(
                    self.psu
                        .connectors
                        .values_mut()
                        .flat_map(|c| c.streams.iter_mut()),
                ) {
                    if s.matches(metric)
                        || metric == "temperature" && s.metric == "gpu_temperature"
                        || metric == "psu"
                            && matches!(s.metric.as_str(), "current" | "firmware_alarm")
                    {
                        s.status = SampleStatus::Timeout;
                        found = true
                    }
                }
                if !found {
                    return Err(IsgError::invalid(format!("unknown stream: {metric}")));
                }
            }
            SimFault::RejectNext { field } => self.rule(
                i,
                field,
                &operation(field, true),
                Effect::Reject {
                    status: ErrorKind::Permission,
                },
                false,
                false,
            )?,
            SimFault::RejectRestore { field } => self.rule(
                i,
                field,
                &operation(field, true),
                Effect::Reject {
                    status: ErrorKind::Permission,
                },
                false,
                true,
            )?,
            SimFault::ReadFailure { field } | SimFault::ReadbackFailure { field } => self.rule(
                i,
                field,
                &operation(field, false),
                Effect::Reject {
                    status: ErrorKind::Timeout,
                },
                matches!(f, SimFault::ReadbackFailure { .. }),
                false,
            )?,
            SimFault::WrongRead { setting } => {
                let field = setting.field();
                self.rule(
                    i,
                    &field,
                    &operation(&field, false),
                    Effect::WrongRead {
                        value: setting.clone(),
                        unit: unit(&field).into(),
                    },
                    true,
                    false,
                )?
            }
            SimFault::CommitDropAck { field } => self.rule(
                i,
                field,
                &operation(field, true),
                Effect::CommitDropAck,
                false,
                false,
            )?,
            SimFault::ExternalWrite { setting } => {
                let mut external = actor.clone();
                external.role = "external".into();
                self.access(bdf, &setting.field(), Some(setting), &external)?;
            }
            SimFault::LoseDevice => self.devices[i].online = false,
            SimFault::Reconnect => self.rebind(i),
            SimFault::Sleep { preparing } => {
                if self.sleeping && !preparing {
                    for j in 0..self.devices.len() {
                        if self.devices[j].online {
                            self.rebind(j)
                        }
                    }
                    self.psu.reset();
                }
                self.sleeping = *preparing
            }
            SimFault::DropSymbol { name } | SimFault::RestoreSymbol { name } => {
                if !known_symbols().contains(name) {
                    return Err(IsgError::invalid("unknown public symbol"));
                }
                if matches!(f, SimFault::DropSymbol { .. }) {
                    self.symbols.remove(name);
                } else {
                    self.symbols.insert(name.clone());
                }
            }
            SimFault::ClearFaults => {
                self.rules.retain(|e| e.target != label);
                self.devices[i].denied.clear();
            }
            SimFault::LockReadback { available } => self.devices[i].exact_lock = *available,
            SimFault::EnforcedPower { mw } => {
                self.devices[i].external_limit_mw = Some(*mw);
                let d = &self.devices[i];
                capture_gpu(
                    self.sensors.get_mut(&label).unwrap(),
                    "enforced_power_limit",
                    f64::from((*mw).min(d.power_mw())),
                    self.now_ns,
                )?
            }
            SimFault::ReorderDevices => self.devices.reverse(),
            SimFault::ReplaceDevice { uuid } => {
                self.devices[i].identity.uuid = uuid.clone();
                self.rebind(i)
            }
            SimFault::Quantum { field, step } => {
                if *step == 0 {
                    return Err(IsgError::invalid("zero quantum"));
                }
                let d = &mut self.devices[i];
                match field {
                    Field::PowerLimit => d.power.step_mw = Some(*step),
                    Field::ClockOffset { domain, .. } => {
                        d.offset_steps[usize::from(*domain == ClockDomain::Memory)] = *step
                    }
                    Field::LockedClocks => d.lock_step = *step,
                    _ => return Err(unsupported()),
                }
            }
            SimFault::PsuBinding { connector, device } => {
                let binding = match device {
                    Some(b) => {
                        let idx = self.active(b)?;
                        Some((b.clone(), self.devices[idx].identity.uuid.clone()))
                    }
                    None => None,
                };
                self.psu
                    .connectors
                    .get_mut(connector)
                    .ok_or_else(|| IsgError::invalid("unknown connector"))?
                    .binding = binding;
            }
            SimFault::PowerBounds {
                min_mw,
                default_mw,
                max_mw,
            } => {
                if *min_mw == 0 || min_mw > default_mw || default_mw > max_mw {
                    return Err(IsgError::invalid("invalid power range"));
                }
                let p = &mut self.devices[i].power;
                p.min_mw = *min_mw;
                p.default_mw = *default_mw;
                p.max_mw = *max_mw;
                let d = &self.devices[i];
                refresh_power_bounds(self.sensors.get_mut(&label).unwrap(), d, self.now_ns);
            }
            SimFault::AmdTuningFault { .. }
            | SimFault::AmdTuningCaps { .. }
            | SimFault::AmdScenario { .. } => {
                return Err(IsgError::unsupported(
                    "AMD simulator fault requires simulated AMD GPU 0000:7e:00.0",
                ));
            }
        }
        self.deliver_due_replies();
        Ok(())
    }
    fn rebind(&mut self, i: usize) {
        let d = &mut self.devices[i];
        d.online = true;
        d.identity.generation += 1;
        d.bump_vf_revision();
        d.verified.clear();
        d.denied.clear();
        d.unsupported_writes.clear();
        reset_gpu(self.sensors.get_mut(&d.label).unwrap());
    }
    pub fn program(&mut self, bdf: &PciBdf, e: &Program, actor: &Actor) -> IsgResult<()> {
        let i = self.raw_index(bdf)?;
        let label = self.devices[i].label.clone();
        match e {
            Program::At { at_ms } => {
                let at = at_ms
                    .checked_mul(1_000_000)
                    .ok_or_else(|| IsgError::invalid("time overflow"))?;
                if at < self.now_ns {
                    return Err(IsgError::invalid(
                        "virtual time cannot reverse within a boot",
                    ));
                }
                self.now_ns = at;
            }
            Program::ColdBoot { boot_id } => {
                if boot_id.is_empty() || *boot_id == self.boot_id {
                    return Err(IsgError::invalid("new boot id required"));
                }
                self.boot_id = boot_id.clone();
                self.now_ns = 0;
                self.sleeping = false;
                self.rules.clear();
                for j in 0..self.devices.len() {
                    self.rebind(j)
                }
                self.psu.reset();
            }
            Program::DriverVersion { version } => self.version = version.clone(),
            Program::Initialization { error } => self.init_error = *error,
            Program::Library { available } => self.library_present = *available,
            Program::Capture { stream, value } => capture_gpu(
                self.sensors.get_mut(&label).unwrap(),
                stream,
                *value,
                self.now_ns,
            )?,
            Program::GpuReset => {
                let d = &mut self.devices[i];
                let defaults = Gpu::new(d.b(), self.driver);
                d.settings = defaults.settings;
                d.mem_lock = None;
                d.scanner = None;
                self.sensors.insert(label, gpu_sources(d));
                self.rebind(i);
            }
            Program::ScannerConfig { model } => self.devices[i].scan_configure(model)?,
            Program::ScannerBaseline { offsets_mhz, lock } => {
                let mv = self.devices[i].seed_scan_curve(offsets_mhz, lock)?;
                select_voltage(self.sensors.get_mut(&label).unwrap(), mv, self.now_ns);
            }
            Program::PassiveHid { record } => self.psu.passive_input(record, self.now_ns)?,
            Program::MoveGpu { bdf } => {
                self.devices[i].identity.bdf = bdf.clone();
                self.rebind(i);
            }
            Program::RpmSupport { available } => self.devices[i].expected_rpm = *available,
            Program::Scope {
                field,
                write,
                status,
            } => {
                let d = &mut self.devices[i];
                if d.stored(field).is_err() {
                    match *field {
                        Field::ClockOffset { domain, pstate } if pstate <= 15 => {
                            d.settings.push(Setting::ClockOffset {
                                domain,
                                pstate,
                                mhz: 0,
                            })
                        }
                        _ => return Err(unsupported()),
                    }
                }
                d.scoped_returns
                    .retain(|r| r.field != *field || r.write != *write);
                d.scoped_returns.push(ScopeReturn {
                    field: field.clone(),
                    write: *write,
                    status: *status,
                });
                d.verified.retain(|f| f != field);
                d.denied.retain(|f| f != field);
                d.unsupported_writes.retain(|f| f != field);
            }
            Program::PsuOnline { online } => {
                if !self.psu.online && *online {
                    self.psu.reset()
                }
                self.psu.online = *online;
                self.psu.passive_disconnected = false;
            }
            Program::PsuIdentity { serial } => {
                self.psu.serial = serial.clone();
                self.psu.reset();
                self.psu.online = serial == PSU_ID;
            }
            Program::HidReport(packet) => self.psu.report(packet, self.now_ns)?,
            Program::HidCapture {
                connector,
                currents_ma,
                alarm,
            } => {
                if !self.psu.online || self.psu.serial != PSU_ID {
                    return Err(IsgError::new(
                        ErrorKind::Unavailable,
                        "HID disconnected or incorrect identity",
                    ));
                }
                let c = self
                    .psu
                    .connectors
                    .get_mut(connector)
                    .ok_or_else(|| IsgError::invalid("unknown connector"))?;
                if let Some(pins) = currents_ma {
                    if pins.iter().flatten().any(|v| *v > 30000) {
                        return Err(IsgError::invalid("pin current outside 0..30000 mA"));
                    }
                    for (s, v) in c.streams[..6].iter_mut().zip(pins) {
                        s.capture(v.map(|ma| f64::from(ma) / 1000.0), self.now_ns)
                    }
                }
                if let Some(alarm) = alarm {
                    c.streams[6].capture(Some(if *alarm { 1.0 } else { 0.0 }), self.now_ns)
                }
                c.scripted = true;
            }
            Program::HidFail {
                connector,
                stream,
                status,
            } => {
                if *status == SampleStatus::Ok {
                    return Err(IsgError::invalid("failure requires non-ok status"));
                }
                let c = self
                    .psu
                    .connectors
                    .get_mut(connector)
                    .ok_or_else(|| IsgError::invalid("unknown connector"))?;
                let range = match stream.as_str() {
                    "currents" => 0..6,
                    "firmware_alarm" => 6..7,
                    _ => return Err(IsgError::invalid("unknown HID stream")),
                };
                c.scripted = true;
                for s in &mut c.streams[range] {
                    s.status = *status
                }
            }
            Program::Rule { rule } => self.add_rule(i, rule.clone(), false, false)?,
            Program::AssertRulesConsumed => {
                if self.rules.iter().any(|r| r.rule.required) {
                    return Err(IsgError::new(
                        ErrorKind::Conflict,
                        "unconsumed required call faults",
                    ));
                }
            }
            Program::MemoryLock { range } => {
                let d = &mut self.devices[i];
                let sym = if range.is_some() {
                    "nvmlDeviceSetMemoryLockedClocks"
                } else {
                    "nvmlDeviceResetMemoryLockedClocks"
                };
                if !self.symbols.contains(sym) {
                    return Err(IsgError::unsupported(format!("symbol_missing: {sym}")));
                }
                if let Some(r) = range {
                    let (lo, hi) = if d.b() { (7000, 10000) } else { (6000, 9000) };
                    validate_lock(
                        r,
                        &ClockRange {
                            min_mhz: lo,
                            max_mhz: hi,
                        },
                        250,
                    )?
                }
                d.mem_lock = range.clone();
            }
            Program::Inject { fault } => return self.inject(bdf, fault, actor),
        }
        self.deliver_due_replies();
        Ok(())
    }
    pub fn inspect(&self) -> Value {
        let mut operations = self.operations.clone();
        for r in &self.late_replies {
            let Some(o) = operations.get_mut(r.request_seq.saturating_sub(1) as usize) else {
                continue;
            };
            if r.awaited {
                o.status = "pending".into();
                o.reply_ns = None;
            }
            if let Some(at) = r.completed_at_ns {
                o.reply_ns = Some(at);
                o.status = r
                    .status
                    .map(|s| error(s).message)
                    .unwrap_or_else(|| "ok".into());
                o.accepted = r.requested.is_some() && r.status.is_none();
                o.changed = r.changed;
                if r.status.is_none() {
                    o.readback = r.read_at_request.clone();
                }
            }
        }
        let devices:Vec<_>=self.devices.iter().map(|d|{
            let fans:Vec<_>=d.settings.iter().filter_map(|s|if let Setting::Fan{index,percent}=s {
                Some(json!({"index":index,"mode":if percent.is_some(){"manual"}else{"auto"},"percent":percent,"target_percent":d.fan_target(*index)}))
            }else{None}).collect();
            json!({"id":d.label,"bdf":d.identity.bdf,"uuid":d.identity.uuid,"identity":d.identity,"device_epoch":d.identity.generation,"online":d.online,
                "memory_type":d.vram,"power_limit_mw":d.power_mw(),"fans":fans,"settings":d.settings,"memory_lock":d.mem_lock,"exact_lock_readback":d.exact_lock,
                "scanner":d.scan_snapshot()})
        }).collect();
        // Derive the readback association from actual later read operations, preserving the write log.
        let mut writes = Vec::new();
        let mut waiting = BTreeMap::new();
        for op in &operations {
            let k = (&op.boot_id, &op.bdf, op.device_epoch, &op.field);
            if op.direction == "write" {
                let mut record = json!(op);
                record["readback_status"] = json!("unobserved");
                record["readback_at_ns"] = Value::Null;
                waiting.insert(k, (writes.len(), &op.actor));
                writes.push(record);
            } else if let Some((idx, a)) = waiting.get(&k).copied() {
                if a.tx_id == op.actor.tx_id
                    && a.session == op.actor.session
                    && a.pid == op.actor.pid
                {
                    writes[idx]["readback_status"] = json!(op.status);
                    writes[idx]["readback"] = json!(op.readback);
                    writes[idx]["readback_at_ns"] = json!(op.at_ns);
                    waiting.remove(&k);
                }
            }
        }
        json!({"schema_version":self.schema_version,"family":self.family,"driver":self.version,"boot_id":self.boot_id,"now_ns":self.now_ns,"sleeping":self.sleeping,
            "devices":devices,"psu":self.psu,"writes":writes,"operations":operations,"pending_rules":self.rules,"late_replies":self.late_replies,"symbols":self.symbols})
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nvml_machine_rejects_amd_only_sim_faults_as_unsupported() {
        let mut machine = Machine::new("modern-pair", 570).unwrap();
        let bdf = machine.devices[0].identity.bdf.clone();
        let actor = Actor::default();
        let before = machine.inspect();
        for fault in [
            SimFault::AmdTuningFault {
                read: Some(ErrorKind::Unsupported),
                write: None,
            },
            SimFault::AmdTuningCaps {
                capabilities: AmdTuningCaps::default(),
            },
            SimFault::AmdScenario {
                scenario: AmdSimScenario::OverdriveClamp,
            },
        ] {
            let err = machine.inject(&bdf, &fault, &actor).unwrap_err();
            assert_eq!(err.kind, ErrorKind::Unsupported);
            assert_eq!(
                err.message,
                "AMD simulator fault requires simulated AMD GPU 0000:7e:00.0"
            );
        }
        assert_eq!(machine.inspect(), before);
    }

    fn find_reading<'a>(readings: &'a [Reading], channel: &str, metric: &str) -> &'a Reading {
        readings
            .iter()
            .find(|r| r.key.channel_id == channel && r.key.metric == metric)
            .unwrap_or_else(|| panic!("missing reading {channel}/{metric}"))
    }

    #[test]
    fn v04_observation_parity_validation_and_frame_budget() {
        let mut machine = Machine::new("modern-pair", 570).unwrap();
        let a = machine.devices[0].identity.clone();
        let b = machine.devices[1].identity.clone();
        let actor = Actor::default();

        machine
            .program(&a.bdf, &Program::At { at_ms: 123_456_789 }, &actor)
            .unwrap();
        let obs_a = machine.observe_gpu(&a, 1).unwrap();
        let obs_b = machine.observe_gpu(&b, 1).unwrap();

        let envelope = GpuObservations {
            simulated: true,
            devices: vec![
                GpuObservation {
                    binding: GpuBinding {
                        bdf: a.bdf.clone(),
                        uuid: Some(a.uuid.clone()),
                        generation: a.generation,
                        vendor: GpuVendor::Nvidia,
                    },
                    provider: "sim.nvml".into(),
                    readings: obs_a.clone(),
                },
                GpuObservation {
                    binding: GpuBinding {
                        bdf: b.bdf.clone(),
                        uuid: Some(b.uuid.clone()),
                        generation: b.generation,
                        vendor: GpuVendor::Nvidia,
                    },
                    provider: "sim.nvml".into(),
                    readings: obs_b.clone(),
                },
            ],
        };
        envelope.validate().unwrap();

        let bytes = serde_json::to_vec(&envelope).unwrap().len();
        assert!(
            bytes <= MAX_FRAME - 25_000,
            "two-GPU sim.nvml observations used {bytes} bytes"
        );

        assert_eq!(
            find_reading(&obs_a, "gpu", "gpu_max_temperature").status,
            SampleStatus::Unavailable
        );
        assert_eq!(
            find_reading(&obs_a, "ecc", "enabled_current").status,
            SampleStatus::Ok
        );
        assert_eq!(
            find_reading(&obs_b, "ecc", "enabled_current").status,
            SampleStatus::Unsupported
        );
        assert_eq!(
            find_reading(&obs_a, "gpu", "power_average_1s").time_basis,
            TimeBasis::SourceSample
        );
        assert_eq!(
            find_reading(&obs_a, "gpu", "power_limit_min").time_basis,
            TimeBasis::DirectRead
        );
        assert_eq!(
            find_reading(&obs_a, "pcie", "current_link_generation")
                .key
                .unit,
            "gen"
        );
        assert_eq!(
            find_reading(&obs_a, "pcie", "current_link_width").key.unit,
            "lanes"
        );
        assert_eq!(
            find_reading(&obs_a, "fan0", "driver_speed").value,
            Some(32.0)
        );
        assert_eq!(
            find_reading(&obs_a, "memory", "reserved").value,
            Some(536_870_912.0)
        );

        let legacy = machine.readings(&a.bdf, 1).unwrap();
        assert!(legacy.iter().all(|r| r.key.channel_id != "pcie"));
        assert!(legacy.iter().all(|r| r.key.channel_id != "ecc"));
        assert!(legacy
            .iter()
            .all(|r| !r.key.metric.starts_with("clock_reason_")));
    }

    #[test]
    fn branch_620_omits_legacy_vf_symbols_while_known_symbols_supports_restore() {
        let mut machine = Machine::new("modern-pair", 620).unwrap();
        let a = machine.devices[0].identity.clone();
        let actor = Actor::default();

        for sym in [
            "nvmlDeviceGetGpcClkVfOffset",
            "nvmlDeviceGetGpcClkMinMaxVfOffset",
            "nvmlDeviceSetGpcClkVfOffset",
            "nvmlDeviceGetMemClkVfOffset",
            "nvmlDeviceGetMemClkMinMaxVfOffset",
            "nvmlDeviceSetMemClkVfOffset",
        ] {
            assert!(!machine.symbols.contains(sym), "{sym} leaked on 620");
            assert!(
                known_symbols().contains(sym),
                "{sym} missing from known_symbols"
            );
        }
        let caps = machine.caps().unwrap();
        assert!(caps[0]
            .offsets
            .iter()
            .all(|o| o.api == OffsetApi::ClockOffsets && o.pstate == 0));

        machine
            .inject(
                &a.bdf,
                &SimFault::RestoreSymbol {
                    name: "nvmlDeviceGetGpcClkVfOffset".into(),
                },
                &actor,
            )
            .unwrap();
        assert!(machine.symbols.contains("nvmlDeviceGetGpcClkVfOffset"));
    }

    #[test]
    fn driver_535_uses_throttle_reasons_and_drop_symbol_toggles_parity_streams() {
        let mut machine = Machine::new("modern-pair", 535).unwrap();
        let a = machine.devices[0].identity.clone();
        let actor = Actor::default();

        assert!(machine
            .symbols
            .contains("nvmlDeviceGetCurrentClocksThrottleReasons"));
        assert!(machine
            .symbols
            .contains("nvmlDeviceGetSupportedClocksThrottleReasons"));
        assert!(!machine
            .symbols
            .contains("nvmlDeviceGetCurrentClocksEventReasons"));
        let obs = machine.observe_gpu(&a, 1).unwrap();
        assert_eq!(
            find_reading(&obs, "gpu", "clock_reason_display_clock_setting").status,
            SampleStatus::Ok
        );

        machine
            .inject(
                &a.bdf,
                &SimFault::DropSymbol {
                    name: "nvmlDeviceGetSupportedClocksThrottleReasons".into(),
                },
                &actor,
            )
            .unwrap();
        let obs = machine.observe_gpu(&a, 1).unwrap();
        assert_eq!(
            find_reading(&obs, "gpu", "thermal_limit_active").status,
            SampleStatus::Ok
        );
        assert_eq!(
            find_reading(&obs, "gpu", "clock_reason_display_clock_setting").status,
            SampleStatus::Unsupported
        );

        machine
            .inject(
                &a.bdf,
                &SimFault::DropSymbol {
                    name: "nvmlDeviceGetMemoryInfo_v2".into(),
                },
                &actor,
            )
            .unwrap();
        let obs = machine.observe_gpu(&a, 1).unwrap();
        assert_eq!(
            find_reading(&obs, "memory", "total").status,
            SampleStatus::Ok
        );
        assert_eq!(
            find_reading(&obs, "memory", "reserved").status,
            SampleStatus::Unsupported
        );

        // Verify PowerBounds refreshes power_limit_{min,max,default} and gpu_max_temperature survives Reconnect.
        machine
            .inject(
                &a.bdf,
                &SimFault::PowerBounds {
                    min_mw: 155_000,
                    default_mw: 245_000,
                    max_mw: 315_000,
                },
                &actor,
            )
            .unwrap();
        let obs = machine.observe_gpu(&a, 1).unwrap();
        assert_eq!(
            find_reading(&obs, "gpu", "power_limit_min").value,
            Some(155_000.0)
        );
        assert_eq!(
            find_reading(&obs, "gpu", "power_limit_default").value,
            Some(245_000.0)
        );
        assert_eq!(
            find_reading(&obs, "gpu", "power_limit_max").value,
            Some(315_000.0)
        );

        machine
            .inject(&a.bdf, &SimFault::Reconnect, &actor)
            .unwrap();
        let a2 = machine.devices[0].identity.clone();
        let obs = machine.observe_gpu(&a2, 2).unwrap();
        assert_eq!(
            find_reading(&obs, "gpu", "gpu_max_temperature").status,
            SampleStatus::Unavailable
        );
    }
}
