use isg_protocol::v04::{
    ComputeBackend, GpuBinding, StressLookup, StressPlan, StressStatus, StressWorkload,
};
use isg_protocol::RpcError;
use std::fmt;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum StressPhase {
    #[default]
    Idle,
    Starting,
    StartUnconfirmed,
    LookingUp,
    Running,
    CancelPending,
    Terminal,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StressOperation {
    Start,
    Lookup,
    Status,
    Cancel,
}

impl fmt::Display for StressOperation {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Start => "start",
            Self::Lookup => "lookup",
            Self::Status => "status",
            Self::Cancel => "cancel",
        })
    }
}

/// Identifies one request across device selections, including a later return to the same GPU.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct StressTicket {
    operation: StressOperation,
    id: u64,
}

impl StressTicket {
    pub fn id(self) -> u64 {
        self.id
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum EvidenceError {
    Binding,
    Mode,
    Workload,
    Minimum { expected: u64, received: u64 },
    RunId { expected: u64, received: u64 },
    CompletedRegressed { previous: u64, received: u64 },
    ErrorsRegressed { previous: u64, received: u64 },
    BackendChanged,
    Invalid(String),
}

impl fmt::Display for EvidenceError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Binding => f.write_str("The reply identifies a different GPU binding."),
            Self::Mode => f.write_str("The reply identifies a different simulation mode."),
            Self::Workload => f.write_str("The reply identifies a different workload."),
            Self::Minimum { expected, received } => {
                write!(
                    f,
                    "Requested {expected} minimum work units. Received {received}."
                )
            }
            Self::RunId { expected, received } => {
                write!(f, "Expected run {expected}. Received run {received}.")
            }
            Self::CompletedRegressed { previous, received } => {
                write!(
                    f,
                    "Verified work decreased from {previous} to {received} units."
                )
            }
            Self::ErrorsRegressed { previous, received } => {
                write!(
                    f,
                    "The data-error count decreased from {previous} to {received}."
                )
            }
            Self::BackendChanged => {
                f.write_str("The reported compute backend changed during this run.")
            }
            Self::Invalid(message) => f.write_str(message),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum StressError {
    NoBinding,
    PlanBinding,
    PlanMode,
    InvalidPlan(String),
    InvalidLookup(String),
    AlreadyTerminal(u64),
    Unavailable(StressOperation, StressPhase),
    TicketExhausted,
    StaleTicket,
    NotSent(StressOperation, String),
    Rpc(StressOperation, i32, String),
    Evidence(StressOperation, EvidenceError),
}

// These are request-level rejections. I/O, timeout, stale-reply and internal errors
// can also originate after dispatch, when the GUI cannot infer the write outcome.
fn rejected(code: i32) -> bool {
    matches!(code, -32600 | -32601 | -32602 | -32003 | -32004 | -32009)
}

impl fmt::Display for StressError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NoBinding => f.write_str("Select a GPU to track a stress run."),
            Self::PlanBinding => f.write_str("The plan identifies a different GPU binding."),
            Self::PlanMode => {
                f.write_str("The plan requires a simulator. The selected GPU is physical.")
            }
            Self::InvalidPlan(detail) => write!(f, "Invalid stress plan. {detail}"),
            Self::InvalidLookup(detail) => write!(f, "Invalid stress lookup. {detail}"),
            Self::AlreadyTerminal(id) => {
                write!(f, "Run {id} already has a confirmed terminal result.")
            }
            Self::Unavailable(op, phase) => {
                write!(f, "Stress {op} is unavailable during {phase:?}.")
            }
            Self::TicketExhausted => {
                f.write_str("The desktop has exhausted its stress request IDs.")
            }
            Self::StaleTicket => f.write_str("The reply belongs to an expired stress request."),
            Self::NotSent(op, detail) => {
                write!(f, "The desktop could not submit stress {op}. {detail}")
            }
            Self::Rpc(op, code, detail) => {
                if rejected(*code) {
                    write!(f, "The daemon rejected stress {op} ({code}). {detail}")
                } else {
                    write!(f, "{} RPC error {code}. {detail}", unconfirmed(*op))
                }
            }
            Self::Evidence(op, issue) => write!(f, "{} {issue}", unconfirmed(*op)),
        }
    }
}

impl std::error::Error for StressError {}

fn unconfirmed(op: StressOperation) -> &'static str {
    match op {
        StressOperation::Start => {
            "Start is unconfirmed. The daemon may have started a run. Its run ID is unknown."
        }
        StressOperation::Lookup => {
            "The requested run could not be verified. Check the run ID and retry."
        }
        StressOperation::Status => {
            "Status is unconfirmed. The last verified counts are still shown."
        }
        StressOperation::Cancel => {
            "Cancellation is unconfirmed. Poll the run for its terminal outcome."
        }
    }
}

#[derive(Debug, Default)]
struct Pending {
    start: Option<StressTicket>,
    status: Option<StressTicket>,
    cancel: Option<StressTicket>,
    lookup_id: Option<u64>,
}

impl Pending {
    fn slot(&mut self, operation: StressOperation) -> &mut Option<StressTicket> {
        match operation {
            StressOperation::Start => &mut self.start,
            StressOperation::Lookup | StressOperation::Status => &mut self.status,
            StressOperation::Cancel => &mut self.cancel,
        }
    }
}

#[derive(Debug, Default)]
pub struct StressRun {
    binding: Option<GpuBinding>,
    simulated: bool,
    expected_work: Option<(StressWorkload, u64)>,
    backend: Option<ComputeBackend>,
    phase: StressPhase,
    latest: Option<StressStatus>,
    error: Option<StressError>,
    last_ticket: u64,
    pending: Pending,
}

impl StressRun {
    pub fn select(&mut self, binding: Option<&GpuBinding>, simulated: bool) {
        if self.binding.as_ref() != binding || self.simulated != simulated {
            *self = Self {
                binding: binding.cloned(),
                simulated,
                last_ticket: self.last_ticket,
                ..Self::default()
            };
        }
    }

    pub fn phase(&self) -> StressPhase {
        if self.pending.lookup_id.is_some() {
            StressPhase::LookingUp
        } else {
            self.phase
        }
    }

    /// Last accepted status, including the exact checked-element count and its measured evidence.
    pub fn latest(&self) -> Option<&StressStatus> {
        if self.pending.lookup_id.is_some() {
            None
        } else {
            self.latest.as_ref()
        }
    }

    pub fn error(&self) -> Option<&StressError> {
        self.error.as_ref()
    }

    pub fn passed(&self) -> Option<bool> {
        self.latest()
            .filter(|status| status.termination_reason.is_some())
            .map(StressStatus::passed)
    }

    pub fn can_start(&self) -> bool {
        self.binding.is_some() && matches!(self.phase(), StressPhase::Idle | StressPhase::Terminal)
    }

    pub fn can_lookup(&self) -> bool {
        self.binding.is_some()
            && matches!(
                self.phase(),
                StressPhase::Idle | StressPhase::StartUnconfirmed | StressPhase::Terminal
            )
    }

    pub fn can_poll(&self) -> bool {
        self.pending.status.is_none()
            && matches!(
                self.phase,
                StressPhase::Running | StressPhase::CancelPending
            )
    }

    pub fn can_cancel(&self) -> bool {
        self.phase == StressPhase::Running
    }

    fn issue(&mut self, operation: StressOperation) -> Result<StressTicket, StressError> {
        let id = self
            .last_ticket
            .checked_add(1)
            .ok_or(StressError::TicketExhausted)?;
        let ticket = StressTicket { operation, id };
        self.last_ticket = ticket.id();
        *self.pending.slot(operation) = Some(ticket);
        Ok(ticket)
    }

    fn consume(&mut self, ticket: StressTicket) -> Result<Option<u64>, StressError> {
        let slot = self.pending.slot(ticket.operation);
        if *slot != Some(ticket) {
            return Err(StressError::StaleTicket);
        }
        *slot = None;
        Ok(if ticket.operation == StressOperation::Lookup {
            self.pending.lookup_id.take()
        } else {
            None
        })
    }

    pub fn begin_start(&mut self, plan: &StressPlan) -> Result<StressTicket, StressError> {
        let binding = self.binding.as_ref().ok_or(StressError::NoBinding)?;
        if !self.can_start() {
            return Err(StressError::Unavailable(
                StressOperation::Start,
                self.phase(),
            ));
        }
        if binding != &plan.binding {
            return Err(StressError::PlanBinding);
        }
        if plan.require_sim && !self.simulated {
            return Err(StressError::PlanMode);
        }
        plan.validate()
            .map_err(|error| StressError::InvalidPlan(error.to_string()))?;
        let ticket = self.issue(StressOperation::Start)?;
        self.phase = StressPhase::Starting;
        self.expected_work = Some((plan.workload, plan.expected_min_work));
        self.backend = None;
        self.latest = None;
        self.error = None;
        Ok(ticket)
    }

    /// Follow a daemon-issued ID without write authorization or knowledge of the original plan.
    pub fn begin_lookup(
        &mut self,
        run_id: u64,
    ) -> Result<(StressTicket, StressLookup), StressError> {
        let binding = self.binding.as_ref().ok_or(StressError::NoBinding)?;
        if !self.can_lookup() {
            return Err(StressError::Unavailable(
                StressOperation::Lookup,
                self.phase(),
            ));
        }
        if self.phase == StressPhase::Terminal && self.latest().is_some_and(|s| s.run_id == run_id)
        {
            return Err(StressError::AlreadyTerminal(run_id));
        }
        let lookup = StressLookup {
            binding: binding.clone(),
            run_id,
            require_sim: self.simulated,
        };
        lookup
            .validate()
            .map_err(|error| StressError::InvalidLookup(error.to_string()))?;
        let ticket = self.issue(StressOperation::Lookup)?;
        self.pending.lookup_id = Some(run_id);
        Ok((ticket, lookup))
    }

    pub fn begin_status(&mut self) -> Result<(StressTicket, StressLookup), StressError> {
        if !self.can_poll() {
            return Err(StressError::Unavailable(
                StressOperation::Status,
                self.phase(),
            ));
        }
        self.lookup_current(StressOperation::Status)
    }

    pub fn begin_cancel(&mut self) -> Result<(StressTicket, StressLookup), StressError> {
        if !self.can_cancel() {
            return Err(StressError::Unavailable(
                StressOperation::Cancel,
                self.phase(),
            ));
        }
        let request = self.lookup_current(StressOperation::Cancel)?;
        self.phase = StressPhase::CancelPending;
        Ok(request)
    }

    fn lookup_current(
        &mut self,
        op: StressOperation,
    ) -> Result<(StressTicket, StressLookup), StressError> {
        let status = self
            .latest()
            .ok_or(StressError::Unavailable(op, self.phase))?;
        let lookup = StressLookup {
            binding: status.binding.clone(),
            run_id: status.run_id,
            require_sim: status.simulated,
        };
        Ok((self.issue(op)?, lookup))
    }

    pub fn accept(
        &mut self,
        ticket: StressTicket,
        status: StressStatus,
    ) -> Result<(), StressError> {
        let lookup_id = self.consume(ticket)?;
        if let Err(issue) = self.check_evidence(lookup_id, &status) {
            let error = StressError::Evidence(ticket.operation, issue);
            return self.failure(ticket.operation, error, false);
        }
        if lookup_id.is_some() {
            self.expected_work = Some((status.workload, status.expected_min_work));
            self.backend = None;
        }
        if self.backend.is_none() {
            self.backend = status.backend;
        }
        if status.termination_reason.is_some() {
            self.phase = StressPhase::Terminal;
            self.pending = Pending::default();
        } else if matches!(
            ticket.operation,
            StressOperation::Start | StressOperation::Lookup
        ) {
            self.phase = StressPhase::Running;
        }
        if !self.retain_cancel_error(ticket.operation) {
            self.error = None;
        }
        self.latest = Some(status);
        Ok(())
    }

    fn check_evidence(
        &self,
        lookup_id: Option<u64>,
        status: &StressStatus,
    ) -> Result<(), EvidenceError> {
        if self.binding.as_ref() != Some(&status.binding) {
            return Err(EvidenceError::Binding);
        }
        if status.simulated != self.simulated {
            return Err(EvidenceError::Mode);
        }
        let expected_id = lookup_id.or_else(|| self.latest().map(|s| s.run_id));
        if let Some(id) = expected_id {
            if status.run_id != id {
                return Err(EvidenceError::RunId {
                    expected: id,
                    received: status.run_id,
                });
            }
        }
        if lookup_id.is_none() {
            if let Some((workload, minimum)) = self.expected_work {
                if status.workload != workload {
                    return Err(EvidenceError::Workload);
                }
                if status.expected_min_work != minimum {
                    return Err(EvidenceError::Minimum {
                        expected: minimum,
                        received: status.expected_min_work,
                    });
                }
            }
            if let Some(previous) = self.latest() {
                if status.completed_work < previous.completed_work {
                    return Err(EvidenceError::CompletedRegressed {
                        previous: previous.completed_work,
                        received: status.completed_work,
                    });
                }
                if status.data_errors < previous.data_errors {
                    return Err(EvidenceError::ErrorsRegressed {
                        previous: previous.data_errors,
                        received: status.data_errors,
                    });
                }
            }
            if matches!((&self.backend, &status.backend), (Some(a), Some(b)) if a != b) {
                return Err(EvidenceError::BackendChanged);
            }
        }
        status
            .validate()
            .map_err(|error| EvidenceError::Invalid(error.to_string()))
    }

    pub fn fail(&mut self, ticket: StressTicket, rpc: &RpcError) -> Result<(), StressError> {
        let _ = self.consume(ticket)?;
        let error = StressError::Rpc(ticket.operation, rpc.code, rpc.message.clone());
        self.failure(ticket.operation, error, rejected(rpc.code))
    }

    /// The caller knows the request never left the desktop (e.g. the queue was full).
    pub fn not_sent(
        &mut self,
        ticket: StressTicket,
        detail: impl Into<String>,
    ) -> Result<(), StressError> {
        let _ = self.consume(ticket)?;
        let error = StressError::NotSent(ticket.operation, detail.into());
        self.failure(ticket.operation, error, true)
    }

    fn failure(
        &mut self,
        op: StressOperation,
        error: StressError,
        request_rejected: bool,
    ) -> Result<(), StressError> {
        match op {
            StressOperation::Start if request_rejected => {
                self.phase = StressPhase::Idle;
                self.expected_work = None;
            }
            StressOperation::Start => self.phase = StressPhase::StartUnconfirmed,
            StressOperation::Cancel if request_rejected => self.phase = StressPhase::Running,
            _ => {}
        }
        if !self.retain_cancel_error(op) {
            self.error = Some(error.clone());
        }
        Err(error)
    }

    // Reading progress cannot establish whether an unacknowledged cancel was delivered.
    fn retain_cancel_error(&self, op: StressOperation) -> bool {
        self.phase == StressPhase::CancelPending
            && op == StressOperation::Status
            && matches!(
                self.error,
                Some(
                    StressError::Rpc(StressOperation::Cancel, ..)
                        | StressError::Evidence(StressOperation::Cancel, _)
                )
            )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use isg_protocol::v04::{BandwidthSample, BandwidthTimeBasis, GpuVendor, TerminationReason};

    const ID: u64 = (1 << 60) + 17;

    fn plan() -> StressPlan {
        StressPlan {
            binding: GpuBinding {
                bdf: "0000:03:00.0".parse().unwrap(),
                uuid: Some("GPU-desktop-test".into()),
                generation: 41,
                vendor: GpuVendor::Nvidia,
            },
            workload: StressWorkload::Vram,
            expected_min_work: 1024,
            timeout_ms: 5000,
            seed: 7,
            require_sim: true,
        }
    }

    fn running() -> (StressRun, StressStatus) {
        let plan = plan();
        let mut run = StressRun::default();
        run.select(Some(&plan.binding), true);
        let start = run.begin_start(&plan).unwrap();
        let mut status = StressStatus::new(ID, &plan, true);
        status.completed_work = 8;
        run.accept(start, status.clone()).unwrap();
        (run, status)
    }

    #[test]
    fn preserves_exact_binding_mode_plan_id_and_counts_on_invalid_replies() {
        let (mut run, mut previous) = running();
        let (poll, lookup) = run.begin_status().unwrap();
        assert_eq!(lookup.run_id, ID);
        assert_eq!(lookup.binding, previous.binding);
        assert!(lookup.require_sim);
        previous.data_errors = 2;
        run.accept(poll, previous.clone()).unwrap();

        let mut changes: Vec<(StressStatus, EvidenceError)> = Vec::new();
        let mut wrong = previous.clone();
        wrong.binding.bdf = "0000:05:00.0".parse().unwrap();
        changes.push((wrong, EvidenceError::Binding));
        let mut wrong = previous.clone();
        wrong.binding.uuid = None;
        changes.push((wrong, EvidenceError::Binding));
        let mut wrong = previous.clone();
        wrong.binding.generation += 1;
        changes.push((wrong, EvidenceError::Binding));
        let mut wrong = previous.clone();
        wrong.binding.vendor = GpuVendor::Amd;
        changes.push((wrong, EvidenceError::Binding));
        let mut wrong = previous.clone();
        wrong.simulated = false;
        changes.push((wrong, EvidenceError::Mode));
        let mut wrong = previous.clone();
        wrong.workload = StressWorkload::Interconnect;
        changes.push((wrong, EvidenceError::Workload));
        let mut wrong = previous.clone();
        wrong.expected_min_work = 3;
        changes.push((
            wrong,
            EvidenceError::Minimum {
                expected: 1024,
                received: 3,
            },
        ));
        let mut wrong = previous.clone();
        wrong.run_id = ID + 1;
        changes.push((
            wrong,
            EvidenceError::RunId {
                expected: ID,
                received: ID + 1,
            },
        ));
        let mut wrong = previous.clone();
        wrong.completed_work = 7;
        changes.push((
            wrong,
            EvidenceError::CompletedRegressed {
                previous: 8,
                received: 7,
            },
        ));
        let mut wrong = previous.clone();
        wrong.completed_work = 10;
        wrong.data_errors = 1;
        changes.push((
            wrong,
            EvidenceError::ErrorsRegressed {
                previous: 2,
                received: 1,
            },
        ));

        for (mut wrong, issue) in changes {
            wrong.termination_reason = Some(TerminationReason::Completed);
            let (poll, _) = run.begin_status().unwrap();
            assert_eq!(
                run.accept(poll, wrong),
                Err(StressError::Evidence(StressOperation::Status, issue))
            );
            assert_eq!(run.latest(), Some(&previous));
            assert_eq!(run.passed(), None);
            assert!(run.can_poll());
        }
    }

    #[test]
    fn only_first_confirmed_terminal_wins_with_poll_and_cancel_outstanding() {
        for cancel_first in [false, true] {
            let (mut run, mut status) = running();
            let (poll, _) = run.begin_status().unwrap();
            let (cancel, lookup) = run.begin_cancel().unwrap();
            assert_eq!(lookup.run_id, ID);
            assert_eq!(run.phase(), StressPhase::CancelPending);
            assert!(!run.can_cancel());
            assert_eq!(run.passed(), None);
            let (first, late) = if cancel_first {
                (cancel, poll)
            } else {
                (poll, cancel)
            };
            status.termination_reason = Some(TerminationReason::Cancelled);
            run.accept(first, status.clone()).unwrap();
            let mut contradictory = status.clone();
            contradictory.completed_work = status.expected_min_work;
            contradictory.termination_reason = Some(TerminationReason::Completed);
            assert_eq!(
                run.accept(late, contradictory),
                Err(StressError::StaleTicket)
            );
            assert_eq!(
                run.fail(first, &RpcError::new(-32013, "late")),
                Err(StressError::StaleTicket)
            );
            assert_eq!(run.phase(), StressPhase::Terminal);
            assert_eq!(run.passed(), Some(false));
            assert_eq!(run.latest(), Some(&status));
            assert!(run.error().is_none());
            assert!(!run.can_poll());
        }
    }

    #[test]
    fn acknowledged_cancel_stays_pending_through_progress_until_terminal() {
        let (mut run, mut status) = running();
        let (poll, _) = run.begin_status().unwrap();
        let (cancel, _) = run.begin_cancel().unwrap();
        run.accept(cancel, status.clone()).unwrap();
        status.completed_work = status.expected_min_work;
        run.accept(poll, status.clone()).unwrap();
        assert_eq!(run.phase(), StressPhase::CancelPending);
        assert_eq!(run.passed(), None);
        let (poll, _) = run.begin_status().unwrap();
        status.termination_reason = Some(TerminationReason::Completed);
        run.accept(poll, status).unwrap();
        assert_eq!(run.passed(), Some(true));
    }

    #[test]
    fn ambiguous_writes_and_read_failures_recover_with_a_known_run_id() {
        let plan = plan();
        let mut run = StressRun::default();
        run.select(Some(&plan.binding), true);
        let start = run.begin_start(&plan).unwrap();
        let io = RpcError::new(-32013, "socket closed");
        assert!(run
            .fail(start, &io)
            .unwrap_err()
            .to_string()
            .contains("run ID is unknown"));
        assert_eq!(run.phase(), StressPhase::StartUnconfirmed);
        assert!(!run.can_start());
        assert!(run.can_lookup());

        let mut status = StressStatus::new(ID, &plan, true);
        let (follow, _) = run.begin_lookup(ID).unwrap();
        run.accept(follow, status.clone()).unwrap();
        let (cancel, _) = run.begin_cancel().unwrap();
        let cancel_error = run.fail(cancel, &io).unwrap_err();
        assert!(cancel_error
            .to_string()
            .contains("Cancellation is unconfirmed"));
        let (poll, _) = run.begin_status().unwrap();
        run.fail(poll, &io).unwrap_err();
        let (poll, _) = run.begin_status().unwrap();
        status.completed_work = 12;
        run.accept(poll, status.clone()).unwrap();
        assert_eq!(run.phase(), StressPhase::CancelPending);
        assert_eq!(run.error(), Some(&cancel_error));
        let (poll, _) = run.begin_status().unwrap();
        status.termination_reason = Some(TerminationReason::Cancelled);
        run.accept(poll, status).unwrap();
        assert!(run.error().is_none());
        assert_eq!(run.passed(), Some(false));
    }

    #[test]
    fn explicit_request_rejection_and_queue_failure_allow_retries() {
        let plan = plan();
        let mut run = StressRun::default();
        assert_eq!(run.begin_start(&plan), Err(StressError::NoBinding));
        run.select(Some(&plan.binding), false);
        assert_eq!(run.begin_start(&plan), Err(StressError::PlanMode));
        run.select(Some(&plan.binding), true);
        let mut invalid = plan.clone();
        invalid.expected_min_work = 0;
        assert!(matches!(
            run.begin_start(&invalid),
            Err(StressError::InvalidPlan(_))
        ));
        let start = run.begin_start(&plan).unwrap();
        run.fail(start, &RpcError::new(-32003, "read-only"))
            .unwrap_err();
        assert_eq!(run.phase(), StressPhase::Idle);
        let start = run.begin_start(&plan).unwrap();
        run.not_sent(start, "queue full").unwrap_err();
        assert!(run.can_start());
        let start = run.begin_start(&plan).unwrap();
        let status = StressStatus::new(ID, &plan, true);
        run.accept(start, status.clone()).unwrap();
        let (cancel, _) = run.begin_cancel().unwrap();
        run.not_sent(cancel, "offline before dispatch").unwrap_err();
        assert!(run.can_cancel());
        assert!(run.can_poll());
        assert_eq!(run.latest(), Some(&status));
    }

    #[test]
    fn lookup_verifies_requested_id_and_adopts_only_a_valid_report() {
        let mut plan = plan();
        plan.workload = StressWorkload::Interconnect;
        let mut run = StressRun::default();
        run.select(Some(&plan.binding), true);
        assert!(matches!(
            run.begin_lookup(0),
            Err(StressError::InvalidLookup(_))
        ));
        let status = StressStatus::new(ID, &plan, true);
        let (follow, lookup) = run.begin_lookup(ID).unwrap();
        assert_eq!(lookup.run_id, ID);
        assert_eq!(run.phase(), StressPhase::LookingUp);
        assert!(!run.can_lookup() && !run.can_start() && !run.can_poll() && !run.can_cancel());
        let mut wrong = status.clone();
        wrong.run_id -= 1;
        assert!(matches!(
            run.accept(follow, wrong),
            Err(StressError::Evidence(
                StressOperation::Lookup,
                EvidenceError::RunId { .. }
            ))
        ));
        assert!(run.can_lookup());
        let (follow, _) = run.begin_lookup(ID).unwrap();
        let mut wrong = status.clone();
        wrong.data_errors = 1;
        assert!(matches!(
            run.accept(follow, wrong),
            Err(StressError::Evidence(
                StressOperation::Lookup,
                EvidenceError::Invalid(_)
            ))
        ));
        assert!(run.latest().is_none());
        let (follow, _) = run.begin_lookup(ID).unwrap();
        run.accept(follow, status.clone()).unwrap();
        let (poll, _) = run.begin_status().unwrap();
        let mut wrong = status.clone();
        wrong.workload = StressWorkload::Vram;
        assert_eq!(
            run.accept(poll, wrong),
            Err(StressError::Evidence(
                StressOperation::Status,
                EvidenceError::Workload
            ))
        );
        let (poll, _) = run.begin_status().unwrap();
        let mut wrong = status.clone();
        wrong.expected_min_work += 1;
        assert!(matches!(
            run.accept(poll, wrong),
            Err(StressError::Evidence(
                StressOperation::Status,
                EvidenceError::Minimum { .. }
            ))
        ));
        let (poll, _) = run.begin_status().unwrap();
        let mut terminal = status;
        terminal.termination_reason = Some(TerminationReason::TimedOut);
        run.accept(poll, terminal.clone()).unwrap();
        assert!(matches!(
            run.begin_lookup(ID),
            Err(StressError::AlreadyTerminal(ID))
        ));
        let (follow, _) = run.begin_lookup(ID + 1).unwrap();
        assert_eq!(run.passed(), None);
        run.fail(follow, &RpcError::new(-32001, "unknown run"))
            .unwrap_err();
        assert_eq!(run.latest(), Some(&terminal));
        assert!(run.can_lookup());
    }

    #[test]
    fn selection_change_invalidates_old_tickets_even_after_return_to_same_gpu() {
        let (mut run, status) = running();
        let (poll, _) = run.begin_status().unwrap();
        run.select(Some(&status.binding), true);
        assert!(!run.can_poll());
        let mut replacement = status.binding.clone();
        replacement.generation += 1;
        run.select(Some(&replacement), true);
        assert!(run.latest().is_none());
        assert_eq!(run.phase(), StressPhase::Idle);
        run.select(Some(&status.binding), true);
        let (follow, _) = run.begin_lookup(ID).unwrap();
        assert!(follow.id() > poll.id());
        assert_eq!(
            run.accept(poll, status.clone()),
            Err(StressError::StaleTicket)
        );
        assert_eq!(run.phase(), StressPhase::LookingUp);
        run.accept(follow, status.clone()).unwrap();
        run.select(Some(&status.binding), false);
        assert!(run.latest().is_none());
        assert_eq!(run.phase(), StressPhase::Idle);
    }

    #[test]
    fn terminal_verdict_uses_verified_work_errors_and_reason() {
        for (completed, errors, reason, pass) in [
            (1024, 0, TerminationReason::Completed, true),
            (1023, 0, TerminationReason::Completed, false),
            (1024, 1, TerminationReason::Completed, false),
            (1024, 0, TerminationReason::TimedOut, false),
        ] {
            let (mut run, mut status) = running();
            let (poll, _) = run.begin_status().unwrap();
            status.completed_work = completed;
            status.data_errors = errors;
            status.termination_reason = Some(reason);
            run.accept(poll, status).unwrap();
            assert_eq!(run.passed(), Some(pass));
        }
    }

    #[test]
    fn retains_reported_bandwidth_evidence_and_rejects_a_changed_backend() {
        let mut plan = plan();
        plan.require_sim = false;
        let mut run = StressRun::default();
        run.select(Some(&plan.binding), false);
        let start = run.begin_start(&plan).unwrap();
        let mut status = StressStatus::new(ID, &plan, false);
        status.backend = Some(ComputeBackend::VulkanHardware);
        status.completed_work = 1024;
        let sample = BandwidthSample {
            bytes: plan.workload.bytes_for_work(status.completed_work).unwrap(),
            elapsed_ns: 125,
            time_basis: BandwidthTimeBasis::DeviceTimestamp,
        };
        status.measurement = Some(sample);
        status.vram_gib_s = sample.rate(plan.workload);
        run.accept(start, status.clone()).unwrap();
        assert_eq!(run.latest(), Some(&status));
        let (poll, lookup) = run.begin_status().unwrap();
        assert!(!lookup.require_sim);
        status.measurement = None;
        status.vram_gib_s = None;
        status.backend = None;
        run.accept(poll, status.clone()).unwrap();
        let (poll, _) = run.begin_status().unwrap();
        status.backend = Some(ComputeBackend::VulkanSoftware);
        assert_eq!(
            run.accept(poll, status),
            Err(StressError::Evidence(
                StressOperation::Status,
                EvidenceError::BackendChanged
            ))
        );
        assert_eq!(run.passed(), None);
    }
}
