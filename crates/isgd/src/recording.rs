use crate::ipc::{Answer, Reply};
use crate::service::{conflict, encode, Service};
use isg_protocol::*;
use isg_telemetry_bus::Recorder;
use std::{
    collections::{BTreeMap, VecDeque},
    path::PathBuf,
    sync::{atomic::Ordering, mpsc, Arc, OnceLock},
    thread,
    time::{Duration, Instant},
};

const MAX_TRACKED_STRESS_RUNS: usize = 64;
const V2_OBSERVATIONS_INTERVAL: Duration = Duration::from_millis(500);
const V2_OBSERVATIONS_MONO_NS: u64 = 500_000_000;

#[derive(Clone, Copy, PartialEq, Eq)]
enum SimClockDomain {
    Virtual,
    Boottime,
}

/// Single-threaded v2 recording state owned exclusively by `ipc::worker`.
#[derive(Default)]
struct V2State {
    session_id: Option<u64>,
    tracked_runs: VecDeque<StressLookup>,
    pending_pre_terminal: Option<BTreeMap<u64, StressStatus>>,
    last_stress: BTreeMap<u64, StressStatus>,
    last_obs_at: Option<Instant>,
    last_obs_mono_ns: Option<u64>,
    obs_emitted: bool,
    last_obs_device_count: usize,
    clock_domain: Option<SimClockDomain>,
    last_emitted_ns: Option<u64>,
}

/// Storage RPCs share a bounded, ordered queue. A stopped or slow file never owns
/// the GPU coordinator, including while a client is exporting a large recording.
#[derive(Default)]
pub(crate) struct Recording {
    storage: Arc<OnceLock<IsgResult<Recorder>>>,
    requests: Option<mpsc::SyncSender<(V03Command, Reply)>>,
    worker: Option<thread::JoinHandle<()>>,
    v2: V2State,
}

impl Recording {
    pub(crate) fn new(dir: PathBuf) -> Self {
        let mut recording = Self::default();
        let (requests, queue) = mpsc::sync_channel::<(V03Command, Reply)>(8);
        let storage = recording.storage.clone();
        let worker = thread::Builder::new()
            .name("isg-record-rpc".into())
            .spawn(move || {
                let ready = storage.get_or_init(|| Recorder::new(dir));
                if let Err(e) = ready {
                    tracing::warn!(error=%e,"recording storage unavailable");
                }
                while let Ok((method, reply)) = queue.recv() {
                    let result =
                        ready
                            .as_ref()
                            .map_err(Clone::clone)
                            .and_then(|files| match method {
                                V03Command::RecordStart(p) => files.start(p).and_then(encode),
                                V03Command::RecordStop(_) => files.stop().and_then(encode),
                                V03Command::RecordStatus(_) => files.status().and_then(encode),
                                V03Command::RecordRead(p) => files.read(&p).and_then(encode),
                                _ => Err(IsgError::invalid("unknown recording operation")),
                            });
                    let _ = reply.send(result.map(Answer::Json));
                }
                if let Ok(files) = ready {
                    if files.status().is_ok_and(|s| s.active) {
                        if let Err(e) = files.stop() {
                            tracing::warn!(error=%e,"closing recording");
                        }
                    }
                }
            });
        match worker {
            Ok(worker) => {
                recording.requests = Some(requests);
                recording.worker = Some(worker);
            }
            Err(e) => tracing::warn!(error=%e,"recording worker unavailable"),
        }
        recording
    }

    pub(crate) fn active_session(&self) -> Option<(u64, u32)> {
        self.storage
            .get()
            .and_then(|ready| ready.as_ref().ok())
            .and_then(Recorder::active_session)
    }

    pub(crate) fn is_recording_v2(&self) -> bool {
        self.storage
            .get()
            .and_then(|ready| ready.as_ref().ok())
            .is_some_and(Recorder::is_recording_v2)
    }

    pub(crate) fn publish_event(&self, at_mono_ns: u64, event: RecordingEvent) {
        if let Some(Ok(files)) = self.storage.get() {
            files.publish_event(at_mono_ns, event);
        }
    }

    pub(crate) fn publish_frame(&self, frame: &TelemetryFrame) {
        if let Some(Ok(files)) = self.storage.get() {
            files.publish_frame(frame);
        }
    }

    pub(crate) fn submit(&self, method: V03Command, reply: Reply) {
        let Some(sender) = &self.requests else {
            let _ = reply.send(Err(IsgError::new(
                ErrorKind::Unavailable,
                "recording worker unavailable",
            )));
            return;
        };
        if let Err(err) = sender.try_send((method, reply)) {
            let (reply, msg) = match err {
                mpsc::TrySendError::Full((_, r)) => (r, "recording operation queue is full"),
                mpsc::TrySendError::Disconnected((_, r)) => (r, "recording worker disconnected"),
            };
            let _ = reply.send(Err(conflict(msg)));
        }
    }
}

impl Drop for Recording {
    fn drop(&mut self) {
        self.requests.take();
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

impl Service {
    fn clear_v2_session(&mut self) {
        self.recording.v2.session_id = None;
        self.recording.v2.last_stress.clear();
        self.recording.v2.last_obs_at = None;
        self.recording.v2.last_obs_mono_ns = None;
        self.recording.v2.obs_emitted = false;
        self.recording.v2.last_obs_device_count = 0;
        self.recording.v2.clock_domain = None;
        self.recording.v2.last_emitted_ns = None;
    }

    /// Single monotonic clock domain for recording envelopes and AMD sim fault replies.
    pub(crate) fn recording_now_ns(&mut self) -> IsgResult<u64> {
        if !self.opts.sim {
            return isg_telemetry_bus::boottime_ns();
        }
        if self.sync_v2_recording_session().is_none() {
            return self.now().or_else(|_| isg_telemetry_bus::boottime_ns());
        }
        let floor = self.recording.v2.last_emitted_ns.unwrap_or(0);
        match self.recording.v2.clock_domain {
            Some(SimClockDomain::Boottime) => {
                let now = isg_telemetry_bus::boottime_ns()?.max(floor);
                self.recording.v2.last_emitted_ns = Some(now);
                Ok(now)
            }
            Some(SimClockDomain::Virtual) => match self.now() {
                Ok(now) => {
                    let stamped = now.max(floor);
                    self.recording.v2.last_emitted_ns = Some(stamped);
                    Ok(stamped)
                }
                Err(_) => Ok(floor),
            },
            None => match self.now() {
                Ok(now) => {
                    self.recording.v2.clock_domain = Some(SimClockDomain::Virtual);
                    self.recording.v2.last_emitted_ns = Some(now);
                    Ok(now)
                }
                Err(_) => {
                    let now = isg_telemetry_bus::boottime_ns()?;
                    self.recording.v2.clock_domain = Some(SimClockDomain::Boottime);
                    self.recording.v2.last_emitted_ns = Some(now);
                    Ok(now)
                }
            },
        }
    }

    /// Resolve a caller-provided timestamp (`self.now()` / `frame.published_at_mono_ns`)
    /// onto the active v2 recording session's monotonic clock domain.
    fn resolve_v2_timestamp(&mut self, proposed_ns: u64) -> u64 {
        if !self.opts.sim || self.sync_v2_recording_session().is_none() {
            return proposed_ns;
        }
        let floor = self.recording.v2.last_emitted_ns.unwrap_or(0);
        match self.recording.v2.clock_domain {
            Some(SimClockDomain::Boottime) => {
                let stamped = isg_telemetry_bus::boottime_ns().map_or(floor, |now| now.max(floor));
                self.recording.v2.last_emitted_ns = Some(stamped);
                stamped
            }
            Some(SimClockDomain::Virtual) => {
                let stamped = proposed_ns.max(floor);
                self.recording.v2.last_emitted_ns = Some(stamped);
                stamped
            }
            None => {
                self.recording.v2.clock_domain = Some(SimClockDomain::Virtual);
                self.recording.v2.last_emitted_ns = Some(proposed_ns);
                proposed_ns
            }
        }
    }

    pub(crate) fn publish_recorded_frame(&mut self, frame: &TelemetryFrame) {
        if self.opts.sim && self.sync_v2_recording_session().is_some() {
            let stamped = self.resolve_v2_timestamp(frame.published_at_mono_ns);
            if stamped != frame.published_at_mono_ns {
                let mut adjusted = frame.clone();
                adjusted.published_at_mono_ns = stamped;
                self.recording.publish_frame(&adjusted);
                return;
            }
        }
        self.recording.publish_frame(frame);
    }

    pub(crate) fn publish_recorded_event(&mut self, at_mono_ns: u64, event: RecordingEvent) {
        let stamped = self.resolve_v2_timestamp(at_mono_ns);
        self.recording.publish_event(stamped, event);
    }

    pub(crate) fn note_v2_record_start(&mut self) {
        if self.recording.active_session().is_some() {
            return;
        }
        let terminal = self.collect_terminal_stress();
        self.recording.v2.pending_pre_terminal = Some(terminal);
    }

    fn collect_terminal_stress(&mut self) -> BTreeMap<u64, StressStatus> {
        let lookups = std::mem::take(&mut self.recording.v2.tracked_runs);
        let mut live = VecDeque::with_capacity(lookups.len());
        let mut terminal = BTreeMap::new();
        for lookup in lookups {
            if let Ok(status) = self.gpu04.stress.status(&lookup) {
                if status.termination_reason.is_some() {
                    terminal.insert(status.run_id, status);
                }
                live.push_back(lookup);
            }
        }
        self.recording.v2.tracked_runs = live;
        terminal
    }

    pub(crate) fn sync_v2_recording_session(&mut self) -> Option<u64> {
        let Some((session_id, version)) = self.recording.active_session() else {
            self.clear_v2_session();
            return None;
        };
        if version != RECORDING_VERSION_V2 {
            self.clear_v2_session();
            return None;
        }
        if self.recording.v2.session_id != Some(session_id) {
            self.recording.v2.session_id = Some(session_id);
            self.recording.v2.last_obs_at = None;
            self.recording.v2.last_obs_mono_ns = None;
            self.recording.v2.obs_emitted = false;
            self.recording.v2.last_obs_device_count = 0;
            self.recording.v2.clock_domain = None;
            self.recording.v2.last_emitted_ns = None;
            // Seed runs that already reached a terminal state before this session started
            // so prior history is not re-emitted, while keeping active runs eligible.
            self.recording.v2.last_stress = match self.recording.v2.pending_pre_terminal.take() {
                Some(terminal) => terminal,
                None => self.collect_terminal_stress(),
            };
        }
        Some(session_id)
    }

    pub(crate) fn track_stress_start(&mut self, status: &StressStatus) {
        let lookup = StressLookup {
            binding: status.binding.clone(),
            run_id: status.run_id,
            require_sim: false,
        };
        if !self
            .recording
            .v2
            .tracked_runs
            .iter()
            .any(|item| item.run_id == lookup.run_id && item.binding == lookup.binding)
        {
            if self.recording.v2.tracked_runs.len() >= MAX_TRACKED_STRESS_RUNS {
                // First drop entries already evicted by StressRuns (which only evicts cleaned runs).
                let lookups = std::mem::take(&mut self.recording.v2.tracked_runs);
                let mut live = VecDeque::with_capacity(lookups.len());
                for item in lookups {
                    if self.gpu04.stress.status(&item).is_ok() {
                        live.push_back(item);
                    }
                }
                self.recording.v2.tracked_runs = live;
            }
            if self.recording.v2.tracked_runs.len() >= MAX_TRACKED_STRESS_RUNS {
                // Defensive fallback: evict the oldest terminal run only; never evict an active run.
                if let Some(pos) = self.recording.v2.tracked_runs.iter().position(|item| {
                    self.gpu04
                        .stress
                        .status(item)
                        .is_ok_and(|s| s.termination_reason.is_some())
                }) {
                    self.recording.v2.tracked_runs.remove(pos);
                }
            }
            self.recording.v2.tracked_runs.push_back(lookup);
        }
        self.record_v2_stress_snapshot(status);
    }

    pub(crate) fn record_v2_stress_snapshot(&mut self, status: &StressStatus) {
        if self.sync_v2_recording_session().is_none() {
            return;
        }
        if self.recording.v2.last_stress.get(&status.run_id) == Some(status) {
            return;
        }
        let Ok(at_mono_ns) = self.recording_now_ns() else {
            return;
        };
        self.recording.publish_event(
            at_mono_ns,
            RecordingEvent::StressStatus {
                status: Box::new(status.clone()),
            },
        );
        self.recording
            .v2
            .last_stress
            .insert(status.run_id, status.clone());
    }

    pub(crate) fn record_v2_stress(&mut self) {
        if self.sync_v2_recording_session().is_none() {
            return;
        }
        let lookups = std::mem::take(&mut self.recording.v2.tracked_runs);
        let mut live = VecDeque::with_capacity(lookups.len());
        let mut changed = Vec::new();
        for lookup in lookups {
            if let Ok(status) = self.gpu04.stress.status(&lookup) {
                if self.recording.v2.last_stress.get(&status.run_id) != Some(&status) {
                    changed.push(status);
                }
                live.push_back(lookup);
            }
        }
        self.recording.v2.tracked_runs = live;
        if changed.is_empty() {
            return;
        }
        let Ok(at_mono_ns) = self.recording_now_ns() else {
            return;
        };
        for status in changed {
            self.recording.publish_event(
                at_mono_ns,
                RecordingEvent::StressStatus {
                    status: Box::new(status.clone()),
                },
            );
            self.recording.v2.last_stress.insert(status.run_id, status);
        }
    }

    fn all_gpus_absent_now(&mut self) -> bool {
        if !self.caps.is_empty() {
            return false;
        }
        self.amd_bindings()
            .is_ok_and(|bindings| bindings.is_empty())
    }

    pub(crate) fn record_v2_observations(&mut self, force: bool) {
        if self.sync_v2_recording_session().is_none() || self.paused() {
            return;
        }
        let Ok(at_mono_ns) = self.recording_now_ns() else {
            return;
        };
        let wall_due = self
            .recording
            .v2
            .last_obs_at
            .is_none_or(|at| at.elapsed() >= V2_OBSERVATIONS_INTERVAL);
        let mono_due = self
            .recording
            .v2
            .last_obs_mono_ns
            .is_none_or(|prev| at_mono_ns.saturating_sub(prev) >= V2_OBSERVATIONS_MONO_NS);
        let disappeared = self.recording.v2.last_obs_device_count > 0 && self.all_gpus_absent_now();
        if !force && !disappeared && self.recording.v2.obs_emitted && !wall_due && !mono_due {
            return;
        }
        let query = GpuQuery {
            device: None,
            require_sim: false,
        };
        let Ok(observations) = self.gpu_observations(query, true) else {
            return;
        };
        if observations.devices.is_empty() && self.recording.v2.last_obs_device_count == 0 {
            return;
        }
        let device_count = observations.devices.len();
        let Ok(stamped_ns) = self.recording_now_ns() else {
            return;
        };
        let stamped_ns = stamped_ns.max(at_mono_ns);
        self.recording.publish_event(
            stamped_ns,
            RecordingEvent::GpuObservations {
                observations: Box::new(observations),
            },
        );
        self.recording.v2.last_obs_at = Some(Instant::now());
        self.recording.v2.last_obs_mono_ns = Some(stamped_ns);
        self.recording.v2.obs_emitted = true;
        self.recording.v2.last_obs_device_count = device_count;
    }

    pub(crate) fn record_v2_tick(&mut self) {
        if !self.recording.is_recording_v2() {
            self.clear_v2_session();
            return;
        }
        self.record_v2_observations(false);
        self.record_v2_stress();
    }

    pub(crate) fn flush_v2_recording(&mut self) {
        if self.sync_v2_recording_session().is_none() {
            return;
        }
        if !self.recording.v2.obs_emitted
            || (self.recording.v2.last_obs_device_count > 0 && self.all_gpus_absent_now())
        {
            self.record_v2_observations(true);
        }
        self.record_v2_stress();
    }

    pub(crate) fn flush_v2_recording_for_shutdown(&mut self) {
        if self.sync_v2_recording_session().is_none() {
            return;
        }
        if !self.sleeping
            && (!self.recording.v2.obs_emitted
                || (self.recording.v2.last_obs_device_count > 0 && self.all_gpus_absent_now()))
        {
            let was_gated = self.suspend_gate.swap(false, Ordering::AcqRel);
            self.record_v2_observations(true);
            self.suspend_gate.store(was_gated, Ordering::Release);
        }
        self.record_v2_stress();
    }
}
