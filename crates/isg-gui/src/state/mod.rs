mod gpu;
mod monitor;
mod request;

use isg_protocol::{
    BootGuardStatus, DeviceCaps, DeviceIdentity, DeviceStatus, EffectiveRole, GuardDetail, PciBdf,
    RpcError, Sample, ScanProgress, StreamKey, TelemetryFrame, WatchdogStatus, WhoAmI,
};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc,
};
use std::time::Instant;

pub(crate) use gpu::{GpuDispatch, GpuMethod, GpuRequest, GpuResponse, GpuRoute, GpuScope};
pub(crate) use monitor::Poll;
use monitor::{Clock, Polls};
pub use request::RpcCall;
pub(crate) use request::{classify, fits_frame, Queued, Route};

const REQUEST_LIMIT: usize = 32;

fn is_global_key(key: &str) -> bool {
    key.starts_with("record.") || key.starts_with("sim.amd.")
}

fn is_global_dirty_section(section: &str) -> bool {
    matches!(section, "amd_tuning" | "vf_exact")
}

struct Pending {
    write: bool,
    holds_watchdog: bool,
    global_scope: bool,
}

/// A bus address can be reused after unplug, driver reload, or device replacement.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct DraftKey {
    pub bdf: PciBdf,
    pub uuid: String,
    pub generation: u64,
}

impl From<&DeviceIdentity> for DraftKey {
    fn from(id: &DeviceIdentity) -> Self {
        Self {
            bdf: id.bdf.clone(),
            uuid: id.uuid.clone(),
            generation: id.generation,
        }
    }
}

pub(crate) fn write_role(identity: &WhoAmI) -> bool {
    identity.can_write && identity.effective_role == EffectiveRole::Administrator
}

#[derive(Default)]
pub struct Store {
    pub connected: bool,
    pub notice: String,
    pub identity: Option<WhoAmI>,
    pub devices: Vec<DeviceCaps>,
    pub selected: Option<PciBdf>,
    pub status: Option<DeviceStatus>,
    pub telemetry: Option<TelemetryFrame>,
    pub history: BTreeMap<StreamKey, VecDeque<Sample>>,
    pub watchdog: Option<WatchdogStatus>,
    pub scan: Option<ScanProgress>,
    pub scan_error: Option<RpcError>,
    pub guard: Option<GuardDetail>,
    pub bootguard: Option<BootGuardStatus>,
    pub readonly: bool,
    readonly_at_start: bool,
    peer: Option<WhoAmI>,
    uncertain_write: Option<String>,
    connection: u64,
    selection: u64,
    cancelled: Arc<AtomicBool>,
    connection_cancelled: Arc<AtomicBool>,
    preferred: Option<PciBdf>,
    replies: BTreeMap<String, Value>,
    pending: BTreeMap<String, Pending>,
    dirty: BTreeMap<DraftKey, BTreeSet<String>>,
    global_dirty: BTreeSet<String>,
    outgoing: VecDeque<Queued>,
    gpu_lanes: [gpu::GpuIo; GpuScope::ALL.len()],
    polls: Polls,
    clock: Option<Clock>,
    virtual_clock: bool,
    telemetry_current: bool,
}

impl Store {
    pub fn new(readonly: bool) -> Self {
        Self {
            readonly,
            readonly_at_start: readonly,
            ..Self::default()
        }
    }

    pub fn can_write(&self) -> bool {
        self.connected
            && !self.readonly
            && !self.readonly_at_start
            && self.identity == self.peer
            && self.identity.as_ref().is_some_and(write_role)
    }

    pub fn sim_mode(&self) -> bool {
        self.connected
            && self.identity == self.peer
            && self.identity.as_ref().is_some_and(|p| p.sim_mode)
    }

    pub fn selected_caps(&self) -> Option<&DeviceCaps> {
        let selected = self.selected.as_ref()?;
        self.devices
            .iter()
            .find(|caps| &caps.identity.bdf == selected)
    }

    pub fn draft_key(&self) -> Option<DraftKey> {
        self.selected_caps()
            .map(|cap| DraftKey::from(&cap.identity))
    }

    pub fn connection_epoch(&self) -> u64 {
        self.connection
    }

    /// Changes even when the user switches away and back to the same card.
    pub fn selection_epoch(&self) -> u64 {
        self.selection
    }

    pub fn select(&mut self, device: &PciBdf) {
        if self.selected.as_ref() != Some(device)
            && self.devices.iter().any(|cap| &cap.identity.bdf == device)
        {
            self.clear_selection();
            self.selected = Some(device.clone());
            self.preferred = Some(device.clone());
        }
    }

    fn clear_selection(&mut self) {
        self.cancelled.store(true, Ordering::Release);
        self.cancelled = Arc::default();
        self.selection = self.selection.wrapping_add(1);
        self.selected = None;
        self.replies.retain(|key, _| is_global_key(key));
        self.pending.retain(|_, pending| pending.global_scope);
        self.outgoing.retain(|work| {
            self.pending
                .get(&work.call.key)
                .is_some_and(|pending| pending.global_scope)
        });
        self.history.clear();
        self.status = None;
        self.telemetry = None;
        self.telemetry_current = false;
        self.watchdog = None;
        self.scan = None;
        self.scan_error = None;
        self.guard = None;
        self.bootguard = None;
        self.clock = None;
        self.polls.reset_selection();
    }

    fn reset_connection_requests(&mut self) {
        self.connection_cancelled.store(true, Ordering::Release);
        self.connection_cancelled = Arc::default();
        self.replies.clear();
        self.pending.clear();
        self.outgoing.clear();
        self.global_dirty.clear();
    }

    pub(crate) fn online(&mut self, connection: u64, peer: Result<WhoAmI, String>) {
        if connection <= self.connection {
            return;
        }
        self.clear_selection();
        self.reset_connection_requests();
        for lane in &mut self.gpu_lanes {
            lane.reset_connection();
        }
        self.devices.clear();
        self.polls = Polls::default();
        self.connection = connection;
        self.connected = true;
        self.notice = self.uncertain_write.clone().unwrap_or_default();
        self.identity = match peer {
            Ok(id) if id.can_write == (id.effective_role == EffectiveRole::Administrator) => {
                Some(id)
            }
            Ok(_) => {
                self.notice = "Inconsistent daemon role. Write access is disabled.".into();
                None
            }
            Err(message) => {
                self.notice = format!("Daemon identity unavailable. {message}");
                None
            }
        };
        self.peer.clone_from(&self.identity);
        self.virtual_clock = self.sim_mode();
    }

    pub(crate) fn offline(&mut self, connection: u64, reason: String) {
        if connection < self.connection {
            return;
        }
        if self.connected {
            let mut uncertain = Vec::new();
            if self.pending.values().any(|p| p.write) {
                let target = self
                    .selected
                    .as_ref()
                    .map(ToString::to_string)
                    .unwrap_or_else(|| "the device".into());
                uncertain.push(format!(
                    "Connection lost. Check {target} for the outcome of pending changes."
                ));
            }
            for scope in GpuScope::ALL {
                let lane = &self.gpu_lanes[scope.index()];
                if lane.has_sent_write() {
                    if let Some(binding) = &lane.binding {
                        let kind = match scope {
                            GpuScope::Stress => "stress",
                            GpuScope::AmdTuning => "AMD tuning",
                            GpuScope::VfExact => "V/F",
                            GpuScope::Accept => "GPU acceptance",
                        };
                        uncertain.push(format!(
                            "The {kind} request for {} has an unconfirmed outcome.",
                            binding.bdf
                        ));
                    }
                }
            }
            if !uncertain.is_empty() {
                self.uncertain_write = Some(uncertain.join(" "));
            }
            self.clear_selection();
            self.reset_connection_requests();
            for lane in &mut self.gpu_lanes {
                lane.reset_connection();
            }
            self.devices.clear();
            self.identity = None;
            self.peer = None;
            self.connected = false;
            self.virtual_clock = false;
        }
        self.notice = self
            .uncertain_write
            .as_ref()
            .map_or(reason.clone(), |message| format!("{message} {reason}"));
    }

    pub fn request(&mut self, key: &str, method: &str, params: Value, write: bool) -> bool {
        if !self.connected || key.is_empty() || key.len() > 128 || self.pending.contains_key(key) {
            return false;
        }
        if self.pending.len() + self.replies.len() >= REQUEST_LIMIT
            && !self.replies.contains_key(key)
        {
            self.notice = "Request queue is full.".into();
            return false;
        }
        let mut call = RpcCall {
            key: key.into(),
            method: method.into(),
            params,
            write,
        };
        let device = self.draft_key();
        let policy = match classify(&call, device.as_ref()) {
            Ok(p) => p,
            Err(e) => {
                self.notice = e.message;
                return false;
            }
        };
        call.write |= policy.write;
        if (call.write && !self.can_write()) || (policy.sim_only && !self.sim_mode()) {
            self.notice = "The current session does not have permission for this request.".into();
            return false;
        }
        let global_scope = policy.global
            || policy.amd_sim_inject
            || matches!(
                call.method.as_str(),
                "record-status" | "record-read" | "plugin-list" | "plugin-status"
            );
        let pending = Pending {
            write: call.write,
            holds_watchdog: call.write
                && call.method != "sim-scenario"
                && !policy.global
                && !policy.amd_sim_inject,
            global_scope,
        };
        if pending.holds_watchdog {
            self.watchdog = None;
        }
        let work = if global_scope {
            self.queued_global(call, Instant::now())
        } else {
            self.queued(call, Route::View, Instant::now())
        };
        self.replies.remove(key);
        self.pending.insert(key.into(), pending);
        self.outgoing.push_back(work);
        true
    }

    pub fn pending(&self, key: &str) -> bool {
        self.pending.contains_key(key)
    }

    pub fn reply(&self, key: &str) -> Option<&Value> {
        self.replies.get(key)
    }

    /// A success is the daemon's result. A failure contains the JSON-RPC error object.
    pub fn take_reply(&mut self, key: &str) -> Option<Value> {
        self.replies.remove(key)
    }

    pub fn set_dirty(&mut self, section: &str, dirty: bool) {
        if is_global_dirty_section(section) {
            if dirty {
                self.global_dirty.insert(section.into());
            } else {
                self.global_dirty.remove(section);
            }
            return;
        }
        let Some(device) = self.draft_key() else {
            return;
        };
        if dirty {
            self.dirty.entry(device).or_default().insert(section.into());
        } else if let Some(sections) = self.dirty.get_mut(&device) {
            sections.remove(section);
            if sections.is_empty() {
                self.dirty.remove(&device);
            }
        }
    }

    pub fn dirty(&self, section: &str) -> bool {
        if is_global_dirty_section(section) {
            return self.global_dirty.contains(section);
        }
        self.draft_key()
            .as_ref()
            .and_then(|key| self.dirty.get(key))
            .is_some_and(|sections| sections.contains(section))
    }

    fn queued(&self, call: RpcCall, route: Route, now: Instant) -> Queued {
        Queued {
            call,
            route,
            connection: self.connection,
            selection: self.selection,
            device: self.draft_key(),
            cancelled: self.cancelled.clone(),
            readonly: self.readonly || self.readonly_at_start,
            queued_at: now,
        }
    }

    fn queued_global(&self, call: RpcCall, now: Instant) -> Queued {
        Queued {
            call,
            route: Route::View,
            connection: self.connection,
            selection: 0,
            device: None,
            cancelled: self.connection_cancelled.clone(),
            readonly: self.readonly || self.readonly_at_start,
            queued_at: now,
        }
    }

    pub(crate) fn next_call(&mut self, now: Instant) -> Option<Queued> {
        if !self.connected {
            return None;
        }
        let gpu_call = GpuScope::ALL
            .into_iter()
            .find_map(|scope| self.gpu_lanes[scope.index()].outgoing.pop_front());
        if let Some(mut user) = gpu_call.or_else(|| self.outgoing.pop_front()) {
            user.readonly |= self.readonly || self.readonly_at_start;
            return Some(user);
        }
        let poll = self.polls.next(now, self.selected.is_some())?;
        let cursor = self.cursor();
        let call = poll.call(self.selected.as_ref(), cursor);
        Some(self.queued(call, Route::Poll(poll, cursor), now))
    }

    pub(crate) fn complete(&mut self, work: Queued, result: Result<Value, RpcError>, at: Instant) {
        if !self.connected
            || work.connection != self.connection
            || work.cancelled.load(Ordering::Acquire)
        {
            return;
        }
        match work.route {
            Route::Gpu(route) => {
                self.gpu_lanes[route.scope.index()].complete(work.selection, *route, result, at);
            }
            Route::View
                if self
                    .pending
                    .get(&work.call.key)
                    .is_some_and(|pending| pending.global_scope) =>
            {
                self.complete_view(work, result, true);
            }
            _ if work.selection != self.selection => {}
            Route::Poll(poll, base) => {
                self.poll_result(poll, base, result, at);
            }
            Route::View => {
                self.complete_view(work, result, false);
            }
        }
    }

    fn complete_view(&mut self, work: Queued, result: Result<Value, RpcError>, global_scope: bool) {
        self.pending.remove(&work.call.key);
        if work.call.write && !global_scope {
            self.watchdog = None;
            self.status = None;
            self.guard = None;
            self.bootguard = None;
            self.polls.refresh();
        }
        let result = result.and_then(|value| {
            if matches!(work.call.method.as_str(), "scan-start" | "scan-cancel") {
                let progress: ScanProgress = serde_json::from_value(value.clone())
                    .map_err(|e| RpcError::new(-32603, format!("Invalid scanner reply: {e}")))?;
                if progress.job_id.is_none()
                    || (work.call.method == "scan-cancel"
                        && work.call.params.get("job_id").and_then(Value::as_u64)
                            != progress.job_id)
                {
                    return Err(RpcError::new(
                        -32010,
                        "Reply identifies a different scan job.",
                    ));
                }
                self.adopt_scan(progress)?;
            }
            Ok(value)
        });
        let value = match result {
            Ok(value) => value,
            Err(e) => {
                if e.code == -32005 && !global_scope {
                    self.clear_selection();
                    self.devices.clear();
                    self.notice = e.message;
                    return;
                }
                self.notice = format!("{}: {}", work.call.method, e.message);
                json!({ "error": e })
            }
        };
        self.replies.insert(work.call.key, value);
    }
}

#[cfg(test)]
mod tests;
