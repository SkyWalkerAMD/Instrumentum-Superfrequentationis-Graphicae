use isg_protocol::v04::{
    BandwidthSample, ComputeBackend, GpuBinding, StressLookup, StressPlan, StressStatus,
    StressWorkload, TerminationReason, WorkerEvent, MAX_EXPECTED_WORK,
};
use isg_protocol::{ErrorKind, IsgError, IsgResult};
use std::collections::{hash_map::RandomState, VecDeque};
use std::hash::BuildHasher;
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::{Duration, Instant};

const MAX_RETAINED_RUNS: usize = 64;
const SHUTDOWN_WAIT: Duration = Duration::from_secs(5);

#[cfg(test)]
type TestLauncher = Box<dyn FnMut(u64, StressPlan, bool, WorkerRun) -> IsgResult<()> + Send>;

pub(crate) struct StressRuns {
    last_id: u64,
    runs: VecDeque<WorkerRun>,
    #[cfg(test)]
    launcher: Option<TestLauncher>,
}

impl Default for StressRuns {
    fn default() -> Self {
        // An old CLI may resolve a new binding while still holding the previous run ID.
        // Use a fresh namespace per registry and leave room for checked increments.
        Self {
            last_id: RandomState::new().hash_one(std::process::id()) >> 1,
            runs: VecDeque::new(),
            #[cfg(test)]
            launcher: None,
        }
    }
}

/// Each supervisor receives a handle for exactly one daemon-issued plan.
#[derive(Clone)]
pub(crate) struct WorkerRun(Arc<Job>);

struct Job {
    id: u64,
    binding: GpuBinding,
    simulated: bool,
    state: Mutex<RunState>,
    released: Condvar,
}

struct RunState {
    status: StressStatus,
    deadline: Instant,
    ready: bool,
    received_final: bool,
    stop_request: Option<TerminationReason>,
    cleaned: bool,
}

impl StressRuns {
    #[cfg(test)]
    pub(crate) fn set_test_launcher(
        &mut self,
        launcher: impl FnMut(u64, StressPlan, bool, WorkerRun) -> IsgResult<()> + Send + 'static,
    ) {
        self.launcher = Some(Box::new(launcher));
    }

    pub(crate) fn start(&mut self, plan: StressPlan, simulated: bool) -> IsgResult<StressStatus> {
        #[cfg(test)]
        if let Some(mut launcher) = self.launcher.take() {
            let result = self.start_with(plan, simulated, &mut *launcher);
            self.launcher = Some(launcher);
            return result;
        }
        self.start_with(plan, simulated, crate::stress_transport04::launch)
    }

    fn start_with(
        &mut self,
        plan: StressPlan,
        simulated: bool,
        launch: impl FnOnce(u64, StressPlan, bool, WorkerRun) -> IsgResult<()>,
    ) -> IsgResult<StressStatus> {
        plan.validate()?;
        check_mode(plan.require_sim, simulated)?;
        if self
            .runs
            .iter()
            .any(|run| run.0.binding.bdf == plan.binding.bdf && !run.is_cleaned())
        {
            return Err(IsgError::new(
                ErrorKind::Conflict,
                "a stress worker still owns this PCI device",
            ));
        }

        // Evict only after a successful launch. Unconfirmed scopes must stay reachable.
        let evict = if self.runs.len() == MAX_RETAINED_RUNS {
            Some(
                self.runs
                    .iter()
                    .position(WorkerRun::is_cleaned)
                    .ok_or_else(|| {
                        IsgError::new(ErrorKind::Conflict, "all stress worker slots are in use")
                    })?,
            )
        } else {
            None
        };
        let id = self
            .last_id
            .checked_add(1)
            .ok_or_else(|| IsgError::new(ErrorKind::Unavailable, "stress run IDs are exhausted"))?;
        self.last_id = id;
        let run = WorkerRun::new(id, &plan, simulated);
        launch(id, plan, simulated, run.clone())?;
        if let Some(index) = evict {
            self.runs.remove(index);
        }
        let status = run.snapshot();
        self.runs.push_back(run);
        Ok(status)
    }

    fn lookup(&self, lookup: &StressLookup) -> IsgResult<&WorkerRun> {
        lookup.validate()?;
        let run = self
            .runs
            .iter()
            .find(|run| run.0.id == lookup.run_id && run.0.binding == lookup.binding)
            .ok_or_else(|| {
                IsgError::new(ErrorKind::Stale, "unknown stress run for this binding")
            })?;
        check_mode(lookup.require_sim, run.0.simulated)?;
        Ok(run)
    }

    pub(crate) fn status(&self, lookup: &StressLookup) -> IsgResult<StressStatus> {
        Ok(self.lookup(lookup)?.snapshot())
    }

    pub(crate) fn cancel(&mut self, lookup: &StressLookup) -> IsgResult<StressStatus> {
        let run = self.lookup(lookup)?;
        run.fail(TerminationReason::Cancelled);
        Ok(run.snapshot())
    }

    pub(crate) fn active_bindings(&self) -> Vec<GpuBinding> {
        self.runs
            .iter()
            .filter(|run| !run.is_cleaned())
            .map(|run| run.0.binding.clone())
            .collect()
    }

    pub(crate) fn invalidate(&mut self, binding: &GpuBinding) {
        for run in &self.runs {
            if run.0.binding == *binding {
                run.fail(TerminationReason::DeviceLost);
            }
        }
    }

    pub(crate) fn stop_all(&mut self) -> IsgResult<()> {
        self.stop_all_until(Instant::now() + SHUTDOWN_WAIT)
    }

    pub(crate) fn request_stop_all(&self) {
        for run in &self.runs {
            run.fail(TerminationReason::Cancelled);
        }
    }

    fn stop_all_until(&self, deadline: Instant) -> IsgResult<()> {
        self.request_stop_all();
        for run in &self.runs {
            if !run.wait_for_cleanup(deadline) {
                return Err(IsgError::new(
                    ErrorKind::Timeout,
                    format!(
                        "worker cleanup unconfirmed for stress run {} on {}",
                        run.0.id, run.0.binding.bdf
                    ),
                ));
            }
        }
        Ok(())
    }
}

impl Drop for StressRuns {
    fn drop(&mut self) {
        self.request_stop_all();
    }
}

fn check_mode(require_sim: bool, simulated: bool) -> IsgResult<()> {
    if require_sim && !simulated {
        Err(IsgError::invalid("stress request requires the simulator"))
    } else {
        Ok(())
    }
}

impl WorkerRun {
    fn new(id: u64, plan: &StressPlan, simulated: bool) -> Self {
        Self(Arc::new(Job {
            id,
            binding: plan.binding.clone(),
            simulated,
            state: Mutex::new(RunState {
                status: StressStatus::new(id, plan, simulated),
                deadline: Instant::now() + Duration::from_millis(plan.timeout_ms),
                ready: false,
                received_final: false,
                stop_request: None,
                cleaned: false,
            }),
            released: Condvar::new(),
        }))
    }

    fn state(&self) -> MutexGuard<'_, RunState> {
        let mut state = self.0.state.lock().unwrap_or_else(|poison| {
            let mut state = poison.into_inner();
            state.request_stop(TerminationReason::WorkerExit);
            state
        });
        if !state.cleaned && Instant::now() >= state.deadline {
            state.request_stop(TerminationReason::TimedOut);
        }
        state
    }

    fn snapshot(&self) -> StressStatus {
        self.state().status.clone()
    }

    fn is_cleaned(&self) -> bool {
        self.state().cleaned
    }

    fn wait_for_cleanup(&self, deadline: Instant) -> bool {
        let state = self.state();
        let remaining = deadline.saturating_duration_since(Instant::now());
        let (state, _) = self
            .0
            .released
            .wait_timeout_while(state, remaining, |state| !state.cleaned)
            .unwrap_or_else(|poison| poison.into_inner());
        state.cleaned
    }

    /// The supervisor polls this even if the public client disconnects.
    pub(crate) fn stop_reason(&self) -> Option<TerminationReason> {
        self.state().stop_request
    }

    pub(crate) fn fail(&self, reason: TerminationReason) {
        // Only a validated worker Final and successful scope exit can complete a job.
        let reason = match reason {
            TerminationReason::Completed => TerminationReason::ProtocolError,
            failure => failure,
        };
        self.state().request_stop(reason);
    }

    pub(crate) fn event(&self, event: WorkerEvent) {
        let (id, binding) = match &event {
            WorkerEvent::Ready {
                run_id, binding, ..
            }
            | WorkerEvent::Progress {
                run_id, binding, ..
            }
            | WorkerEvent::Final {
                run_id, binding, ..
            } => (*run_id, binding),
        };
        if id != self.0.id || binding != &self.0.binding {
            return;
        }
        let mut state = self.state();
        if state.received_final || state.status.termination_reason.is_some() {
            return;
        }
        match event {
            WorkerEvent::Ready { backend, .. } => {
                let expected = if self.0.simulated {
                    ComputeBackend::Simulator
                } else {
                    ComputeBackend::VulkanHardware
                };
                if !state.ready && backend == expected {
                    state.ready = true;
                    state.status.backend = Some(backend);
                } else {
                    state.request_stop(TerminationReason::ProtocolError);
                }
            }
            WorkerEvent::Progress {
                completed_work,
                data_errors,
                ..
            } => {
                if !state.ready || !state.accept_counts(completed_work, data_errors) {
                    state.request_stop(TerminationReason::ProtocolError);
                }
            }
            WorkerEvent::Final {
                completed_work,
                data_errors,
                reason,
                measurement,
                ..
            } => {
                state.finish_receipt(completed_work, data_errors, reason, measurement);
            }
        }
    }

    /// Call only after the owned worker has been reaped, or proven never to have started.
    pub(crate) fn cleaned(&self, exit_ok: bool) {
        let mut state = self.state();
        if state.cleaned {
            return;
        }
        state.cleaned = true;
        if state.status.termination_reason.is_none() {
            state.status.termination_reason = Some(if state.received_final && exit_ok {
                TerminationReason::Completed
            } else {
                TerminationReason::WorkerExit
            });
        }
        self.0.released.notify_all();
    }
}

impl RunState {
    fn request_stop(&mut self, reason: TerminationReason) {
        if !self.cleaned {
            self.status.termination_reason.get_or_insert(reason);
            self.stop_request.get_or_insert(reason);
        }
    }

    fn accept_counts(&mut self, work: u64, errors: u64) -> bool {
        let previous = &self.status;
        if work > MAX_EXPECTED_WORK
            || work < previous.completed_work
            || errors < previous.data_errors
            || errors - previous.data_errors > work - previous.completed_work
        {
            return false;
        }
        self.status.completed_work = work;
        self.status.data_errors = errors;
        true
    }

    fn finish_receipt(
        &mut self,
        work: u64,
        errors: u64,
        mut reason: TerminationReason,
        measurement: Option<BandwidthSample>,
    ) {
        if !self.ready
            && (work != 0
                || errors != 0
                || measurement.is_some()
                || matches!(
                    reason,
                    TerminationReason::Completed | TerminationReason::DataMismatch
                ))
        {
            self.request_stop(TerminationReason::ProtocolError);
            return;
        }
        if !self.accept_counts(work, errors) {
            self.request_stop(TerminationReason::ProtocolError);
            return;
        }
        reason = match reason {
            TerminationReason::Completed if errors > 0 => TerminationReason::DataMismatch,
            TerminationReason::Completed if work < self.status.expected_min_work => {
                TerminationReason::InsufficientWork
            }
            TerminationReason::DataMismatch if errors == 0 => TerminationReason::ProtocolError,
            TerminationReason::InsufficientWork if work >= self.status.expected_min_work => {
                TerminationReason::ProtocolError
            }
            other => other,
        };
        self.received_final = true;
        if reason != TerminationReason::Completed {
            self.status.termination_reason = Some(reason);
        }
        if self.status.backend != Some(ComputeBackend::VulkanHardware) || work == 0 {
            return;
        }
        let Some(sample) = measurement else { return };
        if self.status.workload.bytes_for_work(work) != Some(sample.bytes) {
            return;
        }
        if let Some(rate) = sample
            .rate(self.status.workload)
            .filter(|value| value.is_finite())
        {
            self.status.measurement = Some(sample);
            match self.status.workload {
                StressWorkload::Vram => self.status.vram_gib_s = Some(rate),
                StressWorkload::Interconnect => self.status.interconnect_gb_s = Some(rate),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use isg_protocol::v04::{BandwidthTimeBasis, GpuVendor};
    use std::sync::Barrier;
    use std::thread;

    fn plan(simulated: bool) -> StressPlan {
        StressPlan {
            binding: GpuBinding {
                bdf: "0000:01:00.0".parse().unwrap(),
                uuid: Some("gpu-test".into()),
                generation: 9,
                vendor: GpuVendor::Amd,
            },
            workload: StressWorkload::Vram,
            expected_min_work: 8,
            timeout_ms: 60_000,
            seed: 31,
            require_sim: simulated,
        }
    }

    fn begin(
        registry: &mut StressRuns,
        plan: StressPlan,
        simulated: bool,
    ) -> (StressLookup, WorkerRun) {
        let mut handle = None;
        let status = registry
            .start_with(plan, simulated, |_, _, _, run| {
                handle = Some(run);
                Ok(())
            })
            .unwrap();
        (
            StressLookup {
                binding: status.binding,
                run_id: status.run_id,
                require_sim: simulated,
            },
            handle.unwrap(),
        )
    }

    fn ready(run: &WorkerRun, backend: ComputeBackend) {
        run.event(WorkerEvent::Ready {
            run_id: run.0.id,
            binding: run.0.binding.clone(),
            backend,
        });
    }

    fn progress(run: &WorkerRun, completed_work: u64, data_errors: u64) {
        run.event(WorkerEvent::Progress {
            run_id: run.0.id,
            binding: run.0.binding.clone(),
            completed_work,
            data_errors,
        });
    }

    fn finish(
        run: &WorkerRun,
        completed_work: u64,
        data_errors: u64,
        reason: TerminationReason,
        measurement: Option<BandwidthSample>,
    ) {
        run.event(WorkerEvent::Final {
            run_id: run.0.id,
            binding: run.0.binding.clone(),
            completed_work,
            data_errors,
            reason,
            measurement,
        });
    }

    #[test]
    fn completion_requires_a_bound_ready_final_and_confirmed_successful_exit() {
        let run = WorkerRun::new((1 << 53) + 19, &plan(true), true);
        ready(&run, ComputeBackend::Simulator);
        progress(&run, 8, 0);
        assert!(!run.snapshot().passed());
        finish(&run, 9, 0, TerminationReason::Completed, None);
        assert_eq!(run.snapshot().termination_reason, None);
        assert_eq!(run.stop_reason(), None);
        run.cleaned(true);
        let status = run.snapshot();
        assert!(status.passed());
        assert_eq!(status.completed_work, 9);
        let wire = serde_json::to_value(&status).unwrap();
        assert_eq!(wire["passed"], true);
        assert_eq!(wire["run_id"].as_u64(), Some((1 << 53) + 19));
        finish(&run, 10, 1, TerminationReason::DataMismatch, None);
        run.fail(TerminationReason::TimedOut);
        run.cleaned(false);
        assert_eq!(run.snapshot(), status);
    }

    #[test]
    fn a_process_exit_cannot_supply_missing_success_evidence() {
        for (has_final, exit_ok) in [(false, false), (false, true), (true, false)] {
            let run = WorkerRun::new(23, &plan(true), true);
            ready(&run, ComputeBackend::Simulator);
            progress(&run, 8, 0);
            if has_final {
                finish(&run, 8, 0, TerminationReason::Completed, None);
            }
            run.cleaned(exit_ok);
            let status = run.snapshot();
            assert_eq!(
                status.termination_reason,
                Some(TerminationReason::WorkerExit)
            );
            assert_eq!(status.completed_work, 8);
            assert!(!status.passed());
        }
        let run = WorkerRun::new(24, &plan(true), true);
        run.fail(TerminationReason::Completed);
        run.cleaned(true);
        assert_eq!(
            run.snapshot().termination_reason,
            Some(TerminationReason::ProtocolError)
        );
    }

    #[test]
    fn checks_completed_receipts_against_the_daemons_own_plan_and_preserves_failures() {
        use TerminationReason::*;
        for (work, errors, claimed, expected) in [
            (7, 0, Completed, InsufficientWork),
            (8, 1, Completed, DataMismatch),
            (8, 0, DataMismatch, ProtocolError),
            (8, 0, InsufficientWork, ProtocolError),
            (3, 1, DeviceLost, DeviceLost),
            (3, 0, DriverReset, DriverReset),
            (3, 0, GpuHang, GpuHang),
            (3, 0, OutOfMemory, OutOfMemory),
        ] {
            let run = WorkerRun::new(25, &plan(false), false);
            ready(&run, ComputeBackend::VulkanHardware);
            finish(&run, work, errors, claimed, None);
            run.fail(Cancelled);
            run.cleaned(false);
            let status = run.snapshot();
            assert_eq!(status.termination_reason, Some(expected));
            assert_eq!((status.completed_work, status.data_errors), (work, errors));
            assert!(!status.passed());
            status.validate().unwrap();
        }
    }

    #[test]
    fn refuses_unready_work_duplicate_ready_and_unselected_backends() {
        use TerminationReason::*;
        for reason in [Unsupported, OutOfMemory, DeviceLost, InsufficientWork] {
            let run = WorkerRun::new(26, &plan(false), false);
            finish(&run, 0, 0, reason, None);
            run.cleaned(true);
            assert_eq!(run.snapshot().termination_reason, Some(reason));
            assert_eq!(run.snapshot().backend, None);
        }
        let run = WorkerRun::new(27, &plan(true), true);
        finish(&run, 8, 0, Completed, None);
        assert_eq!(run.snapshot().termination_reason, Some(ProtocolError));
        assert_eq!(run.snapshot().completed_work, 0);
        let run = WorkerRun::new(28, &plan(true), true);
        progress(&run, 1, 0);
        assert_eq!(run.snapshot().termination_reason, Some(ProtocolError));
        for (simulated, backend) in [
            (false, ComputeBackend::Simulator),
            (true, ComputeBackend::VulkanHardware),
            (false, ComputeBackend::VulkanSoftware),
            (true, ComputeBackend::VulkanSoftware),
        ] {
            let run = WorkerRun::new(29, &plan(simulated), simulated);
            ready(&run, backend);
            assert_eq!(run.stop_reason(), Some(ProtocolError));
        }
        let run = WorkerRun::new(30, &plan(true), true);
        ready(&run, ComputeBackend::Simulator);
        ready(&run, ComputeBackend::Simulator);
        assert_eq!(run.stop_reason(), Some(ProtocolError));
    }

    #[test]
    fn invalid_counters_leave_the_last_verified_partial_progress_intact() {
        for (work, errors) in [(5, 1), (7, 0), (7, 3), (MAX_EXPECTED_WORK + 1, 1)] {
            let run = WorkerRun::new(31, &plan(true), true);
            ready(&run, ComputeBackend::Simulator);
            progress(&run, 6, 1);
            progress(&run, 6, 1);
            finish(&run, work, errors, TerminationReason::Completed, None);
            let status = run.snapshot();
            assert_eq!(
                status.termination_reason,
                Some(TerminationReason::ProtocolError)
            );
            assert_eq!((status.completed_work, status.data_errors), (6, 1));
            assert!(!status.passed());
        }
    }

    #[test]
    fn only_matching_work_bytes_backend_and_time_basis_publish_bandwidth() {
        use BandwidthTimeBasis::*;
        use StressWorkload::*;
        for (workload, basis, bytes, ns, simulated, publishes) in [
            (Vram, DeviceTimestamp, 64, 200, false, true),
            (Interconnect, HostRoundTrip, 64, 200, false, true),
            (Vram, HostRoundTrip, 64, 200, false, false),
            (Interconnect, DeviceTimestamp, 64, 200, false, false),
            (Vram, DeviceTimestamp, 64, 0, false, false),
            (Vram, DeviceTimestamp, 72, 200, false, false),
            (Vram, DeviceTimestamp, 64, 200, true, false),
        ] {
            let mut plan = plan(simulated);
            plan.workload = workload;
            let run = WorkerRun::new(32, &plan, simulated);
            ready(
                &run,
                if simulated {
                    ComputeBackend::Simulator
                } else {
                    ComputeBackend::VulkanHardware
                },
            );
            let sample = BandwidthSample {
                bytes,
                elapsed_ns: ns,
                time_basis: basis,
            };
            finish(&run, 8, 0, TerminationReason::Completed, Some(sample));
            run.cleaned(true);
            let status = run.snapshot();
            let rate = if publishes {
                sample.rate(workload)
            } else {
                None
            };
            assert_eq!(status.measurement, publishes.then_some(sample));
            assert_eq!(
                status.vram_gib_s,
                if workload == Vram { rate } else { None }
            );
            assert_eq!(
                status.interconnect_gb_s,
                if workload == Interconnect { rate } else { None }
            );
            status.validate().unwrap();
        }
    }

    #[test]
    fn deadline_and_cancel_keep_the_first_decision_and_verified_work() {
        use TerminationReason::*;
        for cancel_first in [false, true] {
            let mut registry = StressRuns::default();
            let (lookup, run) = begin(&mut registry, plan(true), true);
            ready(&run, ComputeBackend::Simulator);
            progress(&run, 4, 0);
            if cancel_first {
                registry.cancel(&lookup).unwrap();
            }
            run.0.state.lock().unwrap().deadline = Instant::now();
            let expected = if cancel_first { Cancelled } else { TimedOut };
            assert_eq!(run.stop_reason(), Some(expected));
            registry.cancel(&lookup).unwrap();
            finish(&run, 8, 0, Completed, None);
            run.cleaned(true);
            let status = registry.status(&lookup).unwrap();
            assert_eq!(status.termination_reason, Some(expected));
            assert_eq!(status.completed_work, 4);
            assert!(!status.passed());
        }
        let run = WorkerRun::new(33, &plan(true), true);
        ready(&run, ComputeBackend::Simulator);
        finish(&run, 8, 0, Completed, None);
        run.0.state.lock().unwrap().deadline = Instant::now();
        run.cleaned(true);
        assert_eq!(run.snapshot().termination_reason, Some(TimedOut));
    }

    #[test]
    fn competing_completion_and_cancellation_set_one_immutable_terminal_state() {
        let run = WorkerRun::new(34, &plan(true), true);
        ready(&run, ComputeBackend::Simulator);
        finish(&run, 8, 0, TerminationReason::Completed, None);
        let barrier = Barrier::new(2);
        thread::scope(|scope| {
            scope.spawn(|| {
                barrier.wait();
                run.fail(TerminationReason::Cancelled);
            });
            barrier.wait();
            run.cleaned(true);
        });
        let status = run.snapshot();
        assert!(matches!(
            status.termination_reason,
            Some(TerminationReason::Cancelled | TerminationReason::Completed)
        ));
        assert_eq!(
            status.passed(),
            status.termination_reason == Some(TerminationReason::Completed)
        );
        run.fail(TerminationReason::DeviceLost);
        run.cleaned(false);
        assert_eq!(run.snapshot(), status);
    }

    #[test]
    fn binding_and_id_scope_every_event_and_keep_replaced_pci_device_reserved_until_reaped() {
        let mut registry = StressRuns::default();
        let (lookup, run) = begin(&mut registry, plan(true), true);
        let mut replacement = plan(true);
        replacement.binding.generation += 1;
        let replaced_lookup = StressLookup {
            binding: replacement.binding.clone(),
            ..lookup.clone()
        };
        assert_eq!(
            registry.cancel(&replaced_lookup).unwrap_err().kind,
            ErrorKind::Stale
        );
        for (run_id, binding) in [
            (run.0.id + 1, lookup.binding.clone()),
            (run.0.id, replacement.binding.clone()),
        ] {
            run.event(WorkerEvent::Final {
                run_id,
                binding,
                completed_work: 0,
                data_errors: 0,
                reason: TerminationReason::Unsupported,
                measurement: None,
            });
        }
        registry.invalidate(&replacement.binding);
        assert_eq!(registry.status(&lookup).unwrap().termination_reason, None);
        registry.invalidate(&lookup.binding);
        assert_eq!(run.stop_reason(), Some(TerminationReason::DeviceLost));
        assert_eq!(registry.active_bindings(), vec![lookup.binding.clone()]);
        assert_eq!(
            registry
                .start_with(replacement.clone(), true, |_, _, _, _| unreachable!())
                .unwrap_err()
                .kind,
            ErrorKind::Conflict
        );
        run.cleaned(false);
        assert!(registry.active_bindings().is_empty());
        let (new_lookup, new_run) = begin(&mut registry, replacement, true);
        registry.invalidate(&lookup.binding);
        registry.cancel(&lookup).unwrap();
        assert_ne!(lookup.run_id, new_lookup.run_id);
        assert_eq!(new_run.stop_reason(), None);
    }

    #[test]
    fn rejects_invalid_request_bounds_and_simulator_requirements_before_dispatch_or_cancel() {
        let mut registry = StressRuns::default();
        let mut invalid = plan(true);
        invalid.expected_min_work = MAX_EXPECTED_WORK + 1;
        assert_eq!(
            registry.start(invalid, true).unwrap_err().kind,
            ErrorKind::Invalid
        );
        assert_eq!(
            registry.start(plan(true), false).unwrap_err().kind,
            ErrorKind::Invalid
        );
        let (mut lookup, run) = begin(&mut registry, plan(false), false);
        lookup.require_sim = true;
        assert_eq!(
            registry.status(&lookup).unwrap_err().kind,
            ErrorKind::Invalid
        );
        assert_eq!(
            registry.cancel(&lookup).unwrap_err().kind,
            ErrorKind::Invalid
        );
        assert_eq!(run.stop_reason(), None);
    }

    #[test]
    fn full_registry_only_evicts_reaped_history_after_a_successful_new_launch() {
        let mut registry = StressRuns::default();
        let mut active = Vec::new();
        for bus in 0..MAX_RETAINED_RUNS {
            let mut plan = plan(true);
            plan.binding.bdf = format!("0000:{bus:02x}:00.0").parse().unwrap();
            active.push(begin(&mut registry, plan, true));
        }
        let mut next = plan(true);
        next.binding.bdf = "0000:ff:00.0".parse().unwrap();
        assert_eq!(
            registry
                .start_with(next.clone(), true, |_, _, _, _| unreachable!())
                .unwrap_err()
                .kind,
            ErrorKind::Conflict
        );
        active[1].1.cleaned(false);
        assert!(registry
            .start_with(next.clone(), true, |_, _, _, _| Err(IsgError::unsupported(
                "worker unavailable"
            )))
            .is_err());
        assert!(registry.status(&active[1].0).is_ok());
        begin(&mut registry, next, true);
        assert_eq!(registry.runs.len(), MAX_RETAINED_RUNS);
        assert!(registry.status(&active[0].0).is_ok());
        assert_eq!(
            registry.status(&active[1].0).unwrap_err().kind,
            ErrorKind::Stale
        );
    }

    #[test]
    fn shutdown_reports_unconfirmed_ownership_and_wakes_after_scope_exit() {
        let mut registry = StressRuns::default();
        let (lookup, run) = begin(&mut registry, plan(true), true);
        let mut other = plan(true);
        other.binding.bdf = "0000:09:00.0".parse().unwrap();
        let (_, second) = begin(&mut registry, other, true);
        assert_eq!(
            registry.stop_all_until(Instant::now()).unwrap_err().kind,
            ErrorKind::Timeout
        );
        assert_eq!(run.stop_reason(), Some(TerminationReason::Cancelled));
        assert_eq!(second.stop_reason(), Some(TerminationReason::Cancelled));
        assert_eq!(registry.active_bindings().len(), 2);
        let barrier = Barrier::new(2);
        thread::scope(|scope| {
            scope.spawn(|| {
                barrier.wait();
                run.cleaned(false);
                second.cleaned(false);
            });
            barrier.wait();
            registry.stop_all().unwrap();
        });
        assert!(registry.active_bindings().is_empty());
        assert_eq!(
            registry.status(&lookup).unwrap().termination_reason,
            Some(TerminationReason::Cancelled)
        );
    }

    #[test]
    fn run_id_overflow_does_not_reuse_an_issued_id() {
        let mut registry = StressRuns::default();
        registry.last_id = u64::MAX - 1;
        let (lookup, run) = begin(&mut registry, plan(true), true);
        assert_eq!(lookup.run_id, u64::MAX);
        run.cleaned(false);
        assert_eq!(
            registry
                .start_with(plan(true), true, |_, _, _, _| unreachable!())
                .unwrap_err()
                .kind,
            ErrorKind::Unavailable
        );
    }

    #[test]
    fn test_launcher_hook_is_restored_across_failed_and_repeated_starts() {
        let mut registry = StressRuns::default();
        let launches = Arc::new(Mutex::new(Vec::new()));
        let seen = Arc::clone(&launches);
        registry.set_test_launcher(move |id, plan, simulated, run| {
            seen.lock()
                .unwrap()
                .push((id, plan.binding.bdf.clone(), simulated));
            if plan.seed == 99 {
                return Err(IsgError::unsupported("injected launch failure"));
            }
            run.cleaned(false);
            Ok(())
        });

        let mut failing = plan(true);
        failing.seed = 99;
        assert_eq!(
            registry.start(failing, true).unwrap_err().kind,
            ErrorKind::Unsupported
        );

        let first = registry.start(plan(true), true).unwrap();
        let second = registry.start(plan(true), true).unwrap();
        assert_ne!(first.run_id, second.run_id);

        let seen = launches.lock().unwrap();
        assert_eq!(seen.len(), 3);
        assert!(seen.iter().all(|(_, _, simulated)| *simulated));
        assert_eq!(seen[1].0, first.run_id);
        assert_eq!(seen[2].0, second.run_id);
    }
}
