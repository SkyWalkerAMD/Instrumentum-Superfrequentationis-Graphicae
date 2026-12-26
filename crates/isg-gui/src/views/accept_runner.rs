use crate::state::{GpuRequest, GpuResponse};
use isg_protocol::{
    AcceptanceMode, AcceptanceProfile, AcceptanceReport, AcceptanceStep, AmdFanAnchor, AmdRange,
    AmdTuning, AmdTuningRead, AmdTuningState, AmdTuningWrite, ApplyOutcome, ApplyParams,
    ApplyReport, BandwidthTimeBasis, BootGuardStatus, ClockDomain, ComputeBackend, DeviceCaps,
    DeviceParams, EffectiveRole, FanOwner, FanPolicy, FanRequest, Field, GpuBinding,
    GpuObservation, GpuObservations, GpuQuery, GpuVendor, GuardDetail, InjectParams, PciBdf,
    ProbeResult, Query, RpcError, SampleStatus, ScanPhase, ScanProgress, Setting, SimFault,
    StatusResult, StepOutcome, StressLookup, StressPlan, StressStatus, StressWorkload,
    TerminationReason, TimeBasis, TrialPhase, WatchdogStatus, WhoAmI, WriteSupport,
};
use serde::Deserialize;
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

pub(crate) const DEFAULT_REVERSIBLE_TRIAL_SECS: u32 = 15;
pub(crate) const DEFAULT_STRESS_WORK: u64 = 65_539;
pub(crate) const DEFAULT_STRESS_TIMEOUT_MS: u64 = 30_000;

const SIM_PRIMARY_BDF: &str = "0000:21:00.0";
const SIM_PRIMARY_UUID: &str = "GPU-00000000-0000-4000-8000-00000000000a";

#[cfg(test)]
const STRESS_POLL_INTERVAL: Duration = Duration::from_millis(1);
#[cfg(not(test))]
const STRESS_POLL_INTERVAL: Duration = Duration::from_millis(100);

#[cfg(test)]
const STRESS_GRACE: Duration = Duration::from_millis(20);
#[cfg(not(test))]
const STRESS_GRACE: Duration = Duration::from_secs(5);

#[cfg(test)]
const WATCHDOG_POLL_INTERVAL: Duration = Duration::from_millis(1);
#[cfg(not(test))]
const WATCHDOG_POLL_INTERVAL: Duration = Duration::from_millis(100);

#[cfg(test)]
const WATCHDOG_GRACE: Duration = Duration::from_millis(50);
#[cfg(not(test))]
const WATCHDOG_GRACE: Duration = Duration::from_secs(5);

const NV_STEPS: [&str; 6] = [
    "connection",
    "probe_caps",
    "baseline",
    "trial_write_readback",
    "watchdog_rollback",
    "external_fan_ownership",
];

const AMD_STEPS: [&str; 7] = [
    "connection",
    "gpu_inventory",
    "gpu_observations",
    "amd_tuning_read",
    "amd_write_rejection",
    "stress_vram",
    "stress_interconnect",
];

const READONLY_BASE_STEPS: [&str; 3] = ["connection", "gpu_inventory", "gpu_observations"];
const READONLY_NV_TAIL: [&str; 2] = ["probe_caps", "baseline"];
const READONLY_AMD_TAIL: [&str; 2] = ["amd_tuning_read", "amd_write_rejection"];

static NEXT_TX: AtomicU64 = AtomicU64::new(0);

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum AcceptWorkflow {
    #[default]
    Readonly,
    AmdV04,
    NvidiaFull,
}

impl AcceptWorkflow {
    pub(crate) const ALL: [Self; 3] = [Self::Readonly, Self::AmdV04, Self::NvidiaFull];

    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::Readonly => "Read-only (v04_readonly)",
            Self::AmdV04 => "AMD v0.4 (amd_v04)",
            Self::NvidiaFull => "NVIDIA 6-step",
        }
    }

    pub(crate) fn description(self) -> &'static str {
        match self {
            Self::Readonly => {
                "5-step read-only verification for NVIDIA or AMD without reversible trials or stress runs."
            }
            Self::AmdV04 => {
                "7-step AMD v0.4 verification including OverDrive read, write-refusal check, VRAM and interconnect stress."
            }
            Self::NvidiaFull => {
                "6-step NVIDIA verification including reversible trial write/readback, watchdog rollback, and external fan guard."
            }
        }
    }

    pub(crate) fn requires_write(self) -> bool {
        matches!(self, Self::AmdV04 | Self::NvidiaFull)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct AcceptConfig {
    pub workflow: AcceptWorkflow,
    pub mode: AcceptanceMode,
    pub device: Option<PciBdf>,
    pub client_readonly: bool,
    pub reversible_trial_secs: u32,
    pub stress_work: u64,
    pub stress_timeout_ms: u64,
}

impl AcceptConfig {
    pub(crate) fn new(
        workflow: AcceptWorkflow,
        mode: AcceptanceMode,
        device: Option<PciBdf>,
        client_readonly: bool,
    ) -> Self {
        Self {
            workflow,
            mode,
            device,
            client_readonly,
            reversible_trial_secs: DEFAULT_REVERSIBLE_TRIAL_SECS,
            stress_work: DEFAULT_STRESS_WORK,
            stress_timeout_ms: DEFAULT_STRESS_TIMEOUT_MS,
        }
    }
}

#[derive(Debug, Clone)]
pub(crate) enum AcceptNextCall {
    Gpu {
        binding: Option<GpuBinding>,
        request: GpuRequest,
    },
    Legacy {
        select_device: Option<PciBdf>,
        method: &'static str,
        params: Value,
        write: bool,
    },
    Wait(Instant),
}

#[derive(Debug)]
pub(crate) enum AcceptReply {
    Gpu(Result<GpuResponse, RpcError>),
    Legacy(Result<Value, RpcError>),
    TimerElapsed,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum AcceptPhase {
    Running,
    Cancelling,
    Finished,
}

/// Only static constants from this module may enter public acceptance evidence.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Issue(StepOutcome, &'static str);
type Check<T> = Result<T, Issue>;

fn failed(reason: &'static str) -> Issue {
    Issue(StepOutcome::Failed, reason)
}

fn unsupported(reason: &'static str) -> Issue {
    Issue(StepOutcome::Unsupported, reason)
}

fn skipped_step(step: &str) -> AcceptanceStep {
    AcceptanceStep {
        step: step.into(),
        outcome: StepOutcome::Skipped,
        reason: "prerequisite_unmet".into(),
    }
}

fn map_rpc_error(error: &RpcError) -> Issue {
    match error.code {
        -32003 => failed("permission_denied"),
        -32004 | -32601 => unsupported("capability_unavailable"),
        -32005 => failed("device_lost"),
        -32009 => failed("control_conflict"),
        -32010 => failed("input_stale"),
        -32011 => failed("deadline_expired"),
        -32012 => failed("readback_failed"),
        -32001 => failed("backend_unavailable"),
        -32013 => failed("connection_unavailable"),
        _ => failed("daemon_error"),
    }
}

fn map_stress_rpc_error(error: &RpcError, expect_sim: bool) -> Issue {
    if error.code == -32004 {
        return unsupported("compute_backend_unsupported");
    }
    if error.code == -32603 {
        let msg = error.message.as_str();
        if msg.contains("stress bandwidth disagrees")
            || msg.contains("matching time basis")
            || msg.contains("bandwidth bytes disagree")
        {
            return failed("bandwidth_unit_mismatch");
        }
        if msg.contains("stress backend disagrees")
            || msg.contains("requires a Vulkan backend")
            || (expect_sim && msg.contains("simulator"))
        {
            return failed("unexpected_compute_backend");
        }
        return failed("invalid_daemon_reply");
    }
    if error.code == -32010 {
        return failed("device_identity_changed");
    }
    map_rpc_error(error)
}

fn is_frame_limit_error(error: &RpcError) -> bool {
    error.code == -32603
        && (error.message.contains("result exceeds frame limit")
            || error.message.contains("frame limit"))
}

fn expected_provider(vendor: GpuVendor, mode: AcceptanceMode) -> &'static str {
    match (vendor, mode) {
        (GpuVendor::Amd, AcceptanceMode::Hardware) => "amdgpu-sysfs",
        (GpuVendor::Amd, AcceptanceMode::Sim) => "sim-amdgpu",
        (GpuVendor::Nvidia, AcceptanceMode::Hardware) => "nvml",
        (GpuVendor::Nvidia, AcceptanceMode::Sim) => "sim.nvml",
    }
}

fn cross_mode_provider(vendor: GpuVendor, mode: AcceptanceMode) -> &'static str {
    match (vendor, mode) {
        (GpuVendor::Amd, AcceptanceMode::Hardware) => "sim-amdgpu",
        (GpuVendor::Amd, AcceptanceMode::Sim) => "amdgpu-sysfs",
        (GpuVendor::Nvidia, AcceptanceMode::Hardware) => "sim.nvml",
        (GpuVendor::Nvidia, AcceptanceMode::Sim) => "nvml",
    }
}

fn mode_matches(mode: AcceptanceMode, reported: &str) -> bool {
    matches!(
        (mode, reported),
        (AcceptanceMode::Sim, "sim") | (AcceptanceMode::Hardware, "nvml")
    )
}

fn validate_selected_inventory(selected: &GpuObservation, mode: AcceptanceMode) -> Check<()> {
    if selected.binding.generation == 0 {
        return Err(failed("invalid_daemon_reply"));
    }
    if selected.binding.vendor == GpuVendor::Nvidia
        && selected.binding.uuid.as_deref().is_none_or(str::is_empty)
    {
        return Err(failed("ambiguous_device_identity"));
    }
    let expected = expected_provider(selected.binding.vendor, mode);
    if selected.provider == expected {
        Ok(())
    } else if selected.provider == cross_mode_provider(selected.binding.vendor, mode) {
        Err(failed("mode_mismatch"))
    } else {
        Err(failed("unexpected_provider"))
    }
}

fn validate_observation(
    mut obs: GpuObservations,
    mode: AcceptanceMode,
    expected: &GpuObservation,
    require_direct_read: bool,
) -> Check<GpuObservation> {
    let expect_sim = mode == AcceptanceMode::Sim;
    let query = GpuQuery {
        device: Some(expected.binding.bdf.clone()),
        require_sim: expect_sim,
    };
    if obs.simulated != expect_sim {
        return Err(failed("mode_mismatch"));
    }
    if query.validate_response(&obs).is_err() {
        return Err(failed("invalid_daemon_reply"));
    }
    if obs.devices.len() != 1 {
        return Err(failed("device_identity_changed"));
    }
    let gpu = obs.devices.remove(0);
    if gpu.binding != expected.binding {
        return Err(failed("device_identity_changed"));
    }
    let expected_prov = expected_provider(expected.binding.vendor, mode);
    if gpu.provider != expected_prov {
        return Err(
            if gpu.provider == cross_mode_provider(expected.binding.vendor, mode) {
                failed("mode_mismatch")
            } else {
                failed("unexpected_provider")
            },
        );
    }
    if gpu.readings.is_empty() {
        return Err(failed("telemetry_unavailable"));
    }
    let has_primary_ok = gpu.readings.iter().any(|r| {
        let basis_ok = if require_direct_read {
            r.time_basis == TimeBasis::DirectRead
        } else {
            r.time_basis != TimeBasis::Unknown
        };
        r.key.provider == expected_prov
            && r.status == SampleStatus::Ok
            && r.value.is_some_and(f64::is_finite)
            && r.collected_at_mono_ns.is_some()
            && basis_ok
            && r.ttl_ns > 0
    });
    if !has_primary_ok {
        return Err(failed("telemetry_unavailable"));
    }
    Ok(gpu)
}

fn range_contains(range: Option<AmdRange>, value: i64) -> bool {
    match range {
        None => true,
        Some(r) => r.min <= r.max && (i64::from(r.min)..=i64::from(r.max)).contains(&value),
    }
}

fn validate_amd_tuning_state(
    state: &AmdTuningState,
    mode: AcceptanceMode,
    expected: &GpuBinding,
) -> Check<()> {
    if state.simulated != (mode == AcceptanceMode::Sim) {
        return Err(failed("mode_mismatch"));
    }
    if &state.binding != expected {
        return Err(failed("device_identity_changed"));
    }
    if state.tuning.validate().is_err() {
        return Err(failed("invalid_daemon_reply"));
    }
    let caps = &state.capabilities;
    if !range_contains(caps.core_min_mhz, i64::from(state.tuning.core_min_mhz))
        || !range_contains(caps.core_max_mhz, i64::from(state.tuning.core_max_mhz))
        || !range_contains(
            caps.voltage_offset_mv,
            i64::from(state.tuning.voltage_offset_mv),
        )
        || state.tuning.fan_curve.iter().any(|anchor| {
            !range_contains(caps.fan_temperature_c, i64::from(anchor.temperature_c))
                || !range_contains(caps.fan_duty_percent, i64::from(anchor.duty_percent))
        })
    {
        return Err(failed("invalid_daemon_reply"));
    }
    Ok(())
}

fn fallback_amd_tuning() -> AmdTuning {
    AmdTuning {
        core_min_mhz: 500,
        core_max_mhz: 1500,
        voltage_offset_mv: 0,
        fan_curve: [(30, 20), (45, 35), (60, 55), (75, 75), (85, 90)].map(
            |(temperature_c, duty_percent)| AmdFanAnchor {
                temperature_c,
                duty_percent,
            },
        ),
    }
}

fn map_termination(reason: TerminationReason) -> Check<()> {
    match reason {
        TerminationReason::Completed => Ok(()),
        TerminationReason::Unsupported => Err(unsupported("compute_backend_unsupported")),
        TerminationReason::DataMismatch => Err(failed("stress_data_mismatch")),
        TerminationReason::TimedOut => Err(failed("stress_timed_out")),
        TerminationReason::WorkerExit => Err(failed("compute_worker_exit")),
        TerminationReason::DeviceLost => Err(failed("device_lost")),
        TerminationReason::GpuHang => Err(failed("gpu_hang")),
        TerminationReason::DriverReset => Err(failed("driver_reset")),
        TerminationReason::OutOfMemory => Err(failed("out_of_memory")),
        TerminationReason::InsufficientWork => Err(failed("insufficient_work")),
        TerminationReason::Cancelled => Err(failed("stress_cancelled")),
        TerminationReason::ProtocolError => Err(failed("stress_protocol_error")),
    }
}

fn validate_stress_units(status: &StressStatus) -> Check<()> {
    let (reported, opposite, expected_basis) = match status.workload {
        StressWorkload::Vram => (
            status.vram_gib_s,
            status.interconnect_gb_s,
            BandwidthTimeBasis::DeviceTimestamp,
        ),
        StressWorkload::Interconnect => (
            status.interconnect_gb_s,
            status.vram_gib_s,
            BandwidthTimeBasis::HostRoundTrip,
        ),
    };
    if opposite.is_some() {
        return Err(failed("bandwidth_unit_mismatch"));
    }
    match (reported, status.measurement) {
        (None, None) => Ok(()),
        (Some(rate), Some(sample)) => {
            if !rate.is_finite()
                || rate <= 0.0
                || sample.time_basis != expected_basis
                || status.workload.bytes_for_work(status.completed_work) != Some(sample.bytes)
            {
                return Err(failed("bandwidth_unit_mismatch"));
            }
            let Some(expected) = sample.rate(status.workload) else {
                return Err(failed("bandwidth_unit_mismatch"));
            };
            if (rate - expected).abs() > 4.0 * f64::EPSILON * expected {
                return Err(failed("bandwidth_unit_mismatch"));
            }
            Ok(())
        }
        _ => Err(failed("bandwidth_unit_mismatch")),
    }
}

fn validate_stress_progress(
    status: &StressStatus,
    plan: &StressPlan,
    expect_sim: bool,
    run_id: u64,
    min_work: u64,
) -> Check<()> {
    if status.simulated != expect_sim {
        return Err(failed("mode_mismatch"));
    }
    if status.binding != plan.binding {
        return Err(failed("device_identity_changed"));
    }
    if status.run_id != run_id
        || status.workload != plan.workload
        || status.expected_min_work != plan.expected_min_work
        || status.completed_work < min_work
    {
        return Err(failed("invalid_daemon_reply"));
    }
    let expected_backend = if expect_sim {
        ComputeBackend::Simulator
    } else {
        ComputeBackend::VulkanHardware
    };
    if let Some(backend) = status.backend {
        if backend != expected_backend {
            return Err(failed("unexpected_compute_backend"));
        }
    }
    validate_stress_units(status)?;
    if status.validate().is_err() {
        return Err(failed("invalid_daemon_reply"));
    }
    Ok(())
}

fn idle(w: &WatchdogStatus) -> bool {
    w.transaction.is_none()
        && w.phase.is_none()
        && w.deadline_mono_ns.is_none()
        && w.remaining_ms.is_none()
}

fn pending_deadline(w: &WatchdogStatus, tx: &str, seconds: u32, earliest: u64) -> Check<u64> {
    let deadline = w.deadline_mono_ns.ok_or(failed("watchdog_unarmed"))?;
    let started = deadline
        .checked_sub(u64::from(seconds) * 1_000_000_000)
        .ok_or(failed("watchdog_deadline_mismatch"))?;
    if w.transaction.as_deref() != Some(tx)
        || w.phase != Some(TrialPhase::Pending)
        || started < earliest
        || started > w.observed_mono_ns
        || deadline <= w.observed_mono_ns
        || w.remaining_ms != Some((deadline - w.observed_mono_ns).div_ceil(1_000_000))
    {
        return Err(failed("watchdog_deadline_mismatch"));
    }
    Ok(deadline)
}

fn candidates(
    caps: &DeviceCaps,
    settings: &BTreeMap<Field, Setting>,
) -> Check<Vec<(Setting, Setting)>> {
    if let (Some(power), Some(before @ Setting::PowerLimit { mw })) =
        (&caps.power, settings.get(&Field::PowerLimit))
    {
        let writable = caps.capabilities.get("power.write").is_some_and(|s| {
            matches!(s.as_str(), "untested" | "verified" | "available")
                || s.starts_with("verified:")
        });
        if writable
            && power.min_mw > 0
            && (power.min_mw..=power.max_mw).contains(mw)
            && (power.min_mw..=power.max_mw).contains(&power.default_mw)
        {
            match power.step_mw {
                Some(step) => {
                    if step > 0 {
                        if let Some(lower) = mw.checked_sub(step).filter(|&l| l >= power.min_mw) {
                            return Ok(vec![(before.clone(), Setting::PowerLimit { mw: lower })]);
                        }
                    }
                }
                None => {
                    let mut list = Vec::new();
                    for step in [1_000_u32, 5_000, 10_000] {
                        if let Some(lower) = mw.checked_sub(step).filter(|&l| l >= power.min_mw) {
                            list.push((before.clone(), Setting::PowerLimit { mw: lower }));
                        }
                    }
                    if !list.is_empty() {
                        return Ok(list);
                    }
                }
            }
        }
    }
    for offset in &caps.offsets {
        if offset.domain != ClockDomain::Graphics
            || !matches!(
                offset.write_support,
                WriteSupport::Untested | WriteSupport::Verified
            )
        {
            continue;
        }
        let field = Field::ClockOffset {
            domain: offset.domain,
            pstate: offset.pstate,
        };
        let Some(before @ Setting::ClockOffset { mhz, .. }) = settings.get(&field) else {
            continue;
        };
        if !(offset.min_mhz..=offset.max_mhz).contains(mhz) {
            continue;
        }
        match offset.step_mhz {
            Some(raw_step) => {
                let Some(step) = i32::try_from(raw_step).ok().filter(|s| *s > 0) else {
                    continue;
                };
                if let Some(lower) = mhz.checked_sub(step).filter(|&m| m >= offset.min_mhz) {
                    return Ok(vec![(
                        before.clone(),
                        Setting::ClockOffset {
                            domain: offset.domain,
                            pstate: offset.pstate,
                            mhz: lower,
                        },
                    )]);
                }
            }
            None => {
                let mut list = Vec::new();
                for step in [15_i32, 30] {
                    if let Some(lower) = mhz.checked_sub(step).filter(|&m| m >= offset.min_mhz) {
                        list.push((
                            before.clone(),
                            Setting::ClockOffset {
                                domain: offset.domain,
                                pstate: offset.pstate,
                                mhz: lower,
                            },
                        ));
                    }
                }
                if list.is_empty() {
                    if let Some(lower) = mhz.checked_sub(1).filter(|&m| m >= offset.min_mhz) {
                        list.push((
                            before.clone(),
                            Setting::ClockOffset {
                                domain: offset.domain,
                                pstate: offset.pstate,
                                mhz: lower,
                            },
                        ));
                    }
                }
                if !list.is_empty() {
                    return Ok(list);
                }
            }
        }
    }
    Err(unsupported("no_reversible_setting"))
}

fn transaction_id() -> Check<String> {
    let nonce = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(|_| failed("clock_unavailable"))?
        .as_nanos();
    let seq = NEXT_TX.fetch_add(1, Ordering::Relaxed);
    Ok(format!("accept-{:x}-{nonce:x}-{seq:x}", std::process::id()))
}

#[derive(Clone, Debug)]
struct Snapshot {
    settings: BTreeMap<Field, Setting>,
    pending: Option<String>,
}

#[derive(Clone, Debug)]
struct Baseline {
    snapshot: Snapshot,
    observed_ns: u64,
}

#[derive(Clone, Debug)]
struct TrialObservation {
    transaction: String,
    deadline: u64,
    verified_write: bool,
}

#[derive(Deserialize)]
struct Injection {
    injected: bool,
}

#[derive(Deserialize)]
struct FanChannel {
    index: u32,
}

#[derive(Deserialize)]
struct Fans {
    device: PciBdf,
    settings: Vec<Setting>,
    owners: Vec<FanOwner>,
    active: Vec<FanChannel>,
    saved: Vec<(u32, FanPolicy)>,
}

impl Fans {
    fn available(&self, index: u32) -> bool {
        !self.owners.iter().any(|o| o.index == index)
            && !self.active.iter().any(|p| p.index == index)
            && !self.saved.iter().any(|p| p.0 == index)
    }

    fn setting(&self, index: u32) -> Option<&Setting> {
        self.settings
            .iter()
            .find(|f| f.field() == Field::Fan { index })
    }
}

fn parse_snapshot(value: Value, caps: &DeviceCaps, mode: AcceptanceMode) -> Check<Snapshot> {
    let mut result: StatusResult =
        serde_json::from_value(value).map_err(|_| failed("invalid_daemon_reply"))?;
    if !mode_matches(mode, &result.mode) {
        return Err(failed("mode_mismatch"));
    }
    if result.sleeping {
        return Err(failed("device_sleeping"));
    }
    if result.devices.len() != 1 {
        return Err(failed("device_identity_changed"));
    }
    let current = result.devices.remove(0);
    if current.identity != caps.identity {
        return Err(failed("device_identity_changed"));
    }
    if current.maintenance {
        return Err(failed("maintenance_active"));
    }
    let mut settings = BTreeMap::new();
    for setting in current.settings {
        if settings.insert(setting.field(), setting).is_some() {
            return Err(failed("ambiguous_baseline"));
        }
    }
    if settings.is_empty() {
        return Err(unsupported("baseline_unavailable"));
    }
    Ok(Snapshot {
        settings,
        pending: current.pending_transaction,
    })
}

fn check_sim_peers_idle(value: Value, mode: AcceptanceMode, peers: &[PciBdf]) -> Check<()> {
    let result: StatusResult =
        serde_json::from_value(value).map_err(|_| failed("invalid_daemon_reply"))?;
    if !mode_matches(mode, &result.mode) {
        return Err(failed("mode_mismatch"));
    }
    if result.sleeping {
        return Err(failed("device_sleeping"));
    }
    for peer in peers {
        let Some(dev) = result.devices.iter().find(|d| &d.identity.bdf == peer) else {
            return Err(failed("device_identity_changed"));
        };
        if dev.maintenance {
            return Err(failed("maintenance_active"));
        }
        if dev.pending_transaction.is_some() {
            return Err(failed("trial_already_active"));
        }
    }
    Ok(())
}

fn parse_fans_reply(value: Value, snap: &Snapshot, caps: &DeviceCaps) -> Check<Fans> {
    let f: Fans = serde_json::from_value(value).map_err(|_| failed("invalid_daemon_reply"))?;
    let mut indices = BTreeSet::new();
    if f.device != caps.identity.bdf
        || f.owners.iter().any(|o| o.identity != caps.identity)
        || f.settings.iter().any(|s| {
            !matches!(s, Setting::Fan { .. })
                || !indices.insert(s.field())
                || snap.settings.get(&s.field()) != Some(s)
        })
    {
        return Err(failed("fan_state_changed"));
    }
    Ok(f)
}

#[derive(Clone, Copy, Debug)]
enum ObservePurpose {
    Initial,
    PostAmdWriteRefusal(&'static str),
    PostStress {
        step_index: usize,
        workload: StressWorkload,
    },
}

#[derive(Clone, Copy, Debug)]
enum BaselineStep {
    Status,
    Bootguard,
    Safeguard,
    PeersStatus,
    Watchdog,
    Scan,
}

#[derive(Clone, Debug)]
struct TrialState {
    candidates: Vec<(Setting, Setting)>,
    index: usize,
    transaction: String,
    observed: Option<Setting>,
    phase: TrialStage,
}

#[derive(Clone, Copy, Debug)]
enum TrialStage {
    Apply,
    RestoredVerify,
    SnapshotVerify,
    WatchdogVerify,
    FailedWatchdogCheck,
}

#[derive(Clone, Copy, Debug)]
enum RollbackStage {
    InitialWatchdog,
    PeersBeforeNear { ms: u64 },
    InjectNear,
    WatchdogNear,
    PeersBeforeFinal,
    InjectFinal,
    PostAdvanceWatchdog,
    PollWait { wait_until: Instant, prev_ns: u64 },
    PollWatchdog { wait_until: Instant, prev_ns: u64 },
    FinalSnapshot,
}

#[derive(Clone, Debug)]
struct FanGuardState {
    phase: FanPhase,
    index: u32,
    baseline: Setting,
    external: Setting,
    sim_injected: bool,
    tested_result: Option<Check<()>>,
    last_snapshot: Option<Snapshot>,
}

#[derive(Clone, Copy, Debug)]
enum FanPhase {
    InitialStatus,
    InitialFans,
    SimInjectExternal,
    GuardBeforeStatus,
    GuardBeforeFans,
    GuardAuto,
    GuardAfterStatus,
    GuardAfterFans,
    CleanupCheckStatus,
    CleanupCheckFans,
    CleanupRestoreInject,
    CleanupVerifyStatus,
    CleanupVerifyFans,
}

#[derive(Debug)]
enum Stage {
    WhoAmI,
    GpuInventory,
    GpuObserve(ObservePurpose),
    AmdTuningRead {
        post_write: Option<&'static str>,
    },
    AmdWriteRefusal,
    StressStart {
        step_index: usize,
        plan: Box<StressPlan>,
    },
    StressWait {
        step_index: usize,
        plan: Box<StressPlan>,
        run_id: u64,
        last_work: u64,
        deadline: Instant,
    },
    StressPoll {
        step_index: usize,
        plan: Box<StressPlan>,
        run_id: u64,
        last_work: u64,
        deadline: Instant,
    },
    StressCancel {
        step_index: usize,
        reason: &'static str,
    },
    NvReadonlyProbe,
    NvProbeAll,
    NvProbeScoped(PciBdf),
    NvBaseline {
        step_index: usize,
        readonly: bool,
        sub: BaselineStep,
        snapshot: Option<Snapshot>,
        observed_ns: Option<u64>,
    },
    NvTrial(Box<TrialState>),
    NvRollback {
        trial: Box<TrialObservation>,
        sub: RollbackStage,
    },
    NvFanGuard(Box<FanGuardState>),
    Done,
}

pub(crate) struct AcceptRunner {
    config: AcceptConfig,
    report: AcceptanceReport,
    stage: Stage,
    effective_can_write: bool,
    cancel_requested: bool,
    gpu: Option<GpuObservation>,
    amd_tuning: Option<AmdTuningState>,
    nv_caps: Option<DeviceCaps>,
    nv_peers: Vec<PciBdf>,
    nv_baseline: Option<Baseline>,
    current_call: Option<AcceptNextCall>,
}

impl AcceptRunner {
    pub(crate) fn start(config: AcceptConfig) -> Self {
        let report = match config.workflow {
            AcceptWorkflow::Readonly => AcceptanceReport {
                version: 1,
                mode: config.mode,
                profile: Some(AcceptanceProfile::V04Readonly),
                reversible_trial_secs: 0,
                passed: false,
                steps: READONLY_BASE_STEPS
                    .iter()
                    .map(|s| skipped_step(s))
                    .collect(),
            },
            AcceptWorkflow::AmdV04 => AcceptanceReport {
                version: 1,
                mode: config.mode,
                profile: Some(AcceptanceProfile::AmdV04),
                reversible_trial_secs: 0,
                passed: false,
                steps: AMD_STEPS.iter().map(|s| skipped_step(s)).collect(),
            },
            AcceptWorkflow::NvidiaFull => AcceptanceReport {
                version: 1,
                mode: config.mode,
                profile: None,
                reversible_trial_secs: config.reversible_trial_secs,
                passed: false,
                steps: NV_STEPS.iter().map(|s| skipped_step(s)).collect(),
            },
        };
        let first_call = AcceptNextCall::Legacy {
            select_device: None,
            method: "whoami",
            params: json!({}),
            write: false,
        };
        Self {
            config,
            report,
            stage: Stage::WhoAmI,
            effective_can_write: false,
            cancel_requested: false,
            gpu: None,
            amd_tuning: None,
            nv_caps: None,
            nv_peers: Vec::new(),
            nv_baseline: None,
            current_call: Some(first_call),
        }
    }

    pub(crate) fn phase(&self) -> AcceptPhase {
        if matches!(self.stage, Stage::Done) {
            AcceptPhase::Finished
        } else if self.cancel_requested {
            AcceptPhase::Cancelling
        } else {
            AcceptPhase::Running
        }
    }

    pub(crate) fn is_finished(&self) -> bool {
        matches!(self.stage, Stage::Done)
    }

    pub(crate) fn report(&self) -> &AcceptanceReport {
        &self.report
    }

    pub(crate) fn into_report(self) -> AcceptanceReport {
        self.report
    }

    pub(crate) fn active_step_name(&self) -> Option<&'static str> {
        match &self.stage {
            Stage::WhoAmI => Some("connection"),
            Stage::GpuInventory => Some("gpu_inventory"),
            Stage::GpuObserve(ObservePurpose::Initial) => Some("gpu_observations"),
            Stage::GpuObserve(ObservePurpose::PostAmdWriteRefusal(_)) | Stage::AmdWriteRefusal => {
                Some("amd_write_rejection")
            }
            Stage::GpuObserve(ObservePurpose::PostStress { workload, .. }) => match workload {
                StressWorkload::Vram => Some("stress_vram"),
                StressWorkload::Interconnect => Some("stress_interconnect"),
            },
            Stage::AmdTuningRead { post_write: None } => Some("amd_tuning_read"),
            Stage::AmdTuningRead {
                post_write: Some(_),
            } => Some("amd_write_rejection"),
            Stage::StressStart { plan, .. }
            | Stage::StressWait { plan, .. }
            | Stage::StressPoll { plan, .. } => match plan.workload {
                StressWorkload::Vram => Some("stress_vram"),
                StressWorkload::Interconnect => Some("stress_interconnect"),
            },
            Stage::StressCancel { step_index, .. } => {
                if *step_index == 5 {
                    Some("stress_vram")
                } else {
                    Some("stress_interconnect")
                }
            }
            Stage::NvReadonlyProbe | Stage::NvProbeAll | Stage::NvProbeScoped(_) => {
                Some("probe_caps")
            }
            Stage::NvBaseline { .. } => Some("baseline"),
            Stage::NvTrial(state) => match state.phase {
                TrialStage::FailedWatchdogCheck => Some("watchdog_rollback"),
                _ => Some("trial_write_readback"),
            },
            Stage::NvRollback { .. } => Some("watchdog_rollback"),
            Stage::NvFanGuard(_) => Some("external_fan_ownership"),
            Stage::Done => None,
        }
    }

    pub(crate) fn next_call(&self) -> Option<&AcceptNextCall> {
        self.current_call.as_ref()
    }

    /// Request cancellation. When waiting between stress polls, immediately
    /// transitions to sending `stress.cancel` without waiting for the timer.
    pub(crate) fn request_cancel(&mut self) {
        if matches!(self.stage, Stage::Done) {
            return;
        }
        self.cancel_requested = true;
        if let Stage::StressWait {
            step_index,
            plan,
            run_id,
            ..
        } = &self.stage
        {
            let step_index = *step_index;
            let lookup = StressLookup {
                binding: plan.binding.clone(),
                run_id: *run_id,
                require_sim: self.config.mode == AcceptanceMode::Sim,
            };
            self.enter_stress_cancel(step_index, lookup, "stress_cancelled");
        }
    }

    fn set_step(&mut self, index: usize, outcome: StepOutcome, reason: &'static str) {
        if let Some(step) = self.report.steps.get_mut(index) {
            step.outcome = outcome;
            step.reason = reason.into();
        }
    }

    fn fail_step_and_finish(&mut self, index: usize, issue: Issue) {
        self.set_step(index, issue.0, issue.1);
        self.finish();
    }

    fn finish(&mut self) {
        self.stage = Stage::Done;
        self.current_call = None;
        self.report.passed = self
            .report
            .steps
            .iter()
            .all(|s| s.outcome == StepOutcome::Passed);
    }

    fn current_step_index(&self) -> Option<usize> {
        match &self.stage {
            Stage::WhoAmI => Some(0),
            Stage::GpuInventory | Stage::NvProbeAll | Stage::NvProbeScoped(_) => Some(1),
            Stage::GpuObserve(ObservePurpose::Initial) => Some(2),
            Stage::AmdTuningRead { post_write: None } | Stage::NvReadonlyProbe => Some(3),
            Stage::AmdWriteRefusal
            | Stage::AmdTuningRead {
                post_write: Some(_),
            }
            | Stage::GpuObserve(ObservePurpose::PostAmdWriteRefusal(_)) => Some(4),
            Stage::StressStart { step_index, .. }
            | Stage::StressWait { step_index, .. }
            | Stage::StressPoll { step_index, .. }
            | Stage::StressCancel { step_index, .. }
            | Stage::GpuObserve(ObservePurpose::PostStress { step_index, .. })
            | Stage::NvBaseline { step_index, .. } => Some(*step_index),
            Stage::NvTrial(state) => match state.phase {
                TrialStage::FailedWatchdogCheck => Some(4),
                _ => Some(3),
            },
            Stage::NvRollback { .. } => Some(4),
            Stage::NvFanGuard(_) => Some(5),
            Stage::Done => None,
        }
    }

    pub(crate) fn on_reply(&mut self, reply: AcceptReply, now: Instant) {
        if matches!(self.stage, Stage::Done) {
            return;
        }
        // Always honour an active stress cancel or fan-cleanup even when cancel_requested is true.
        let stage = std::mem::replace(&mut self.stage, Stage::Done);
        match stage {
            Stage::WhoAmI => self.handle_whoami(reply),
            Stage::GpuInventory => self.handle_gpu_inventory(reply),
            Stage::GpuObserve(purpose) => self.handle_gpu_observe(purpose, reply, now),
            Stage::AmdTuningRead { post_write } => {
                self.handle_amd_tuning_read(post_write, reply, now);
            }
            Stage::AmdWriteRefusal => self.handle_amd_write_refusal(reply),
            Stage::StressStart { step_index, plan } => {
                self.handle_stress_start(step_index, *plan, reply, now);
            }
            Stage::StressWait {
                step_index,
                plan,
                run_id,
                last_work,
                deadline,
            } => {
                self.handle_stress_wait(step_index, *plan, run_id, last_work, deadline, reply, now);
            }
            Stage::StressPoll {
                step_index,
                plan,
                run_id,
                last_work,
                deadline,
            } => {
                self.handle_stress_poll(step_index, *plan, run_id, last_work, deadline, reply, now);
            }
            Stage::StressCancel { step_index, reason } => {
                self.fail_step_and_finish(step_index, failed(reason));
            }
            Stage::NvReadonlyProbe => self.handle_nv_readonly_probe(reply),
            Stage::NvProbeAll => self.handle_nv_probe_all(reply),
            Stage::NvProbeScoped(bdf) => self.handle_nv_probe_scoped(bdf, reply),
            Stage::NvBaseline {
                step_index,
                readonly,
                sub,
                snapshot,
                observed_ns,
            } => {
                self.handle_nv_baseline(step_index, readonly, sub, snapshot, observed_ns, reply);
            }
            Stage::NvTrial(state) => self.handle_nv_trial(*state, reply, now),
            Stage::NvRollback { trial, sub } => self.handle_nv_rollback(*trial, sub, reply, now),
            Stage::NvFanGuard(state) => self.handle_nv_fan_guard(*state, reply),
            Stage::Done => {}
        }
    }

    fn abort_if_cancelled(&mut self, next_step_index: usize) -> bool {
        if self.cancel_requested {
            self.fail_step_and_finish(next_step_index, failed("cancelled_by_user"));
            true
        } else {
            false
        }
    }

    pub(crate) fn abort_connection_lost(&mut self) {
        if let Some(index) = self.current_step_index() {
            self.fail_step_and_finish(index, failed("connection_unavailable"));
        }
    }

    // -----------------------------------------------------------------------
    // Step 0: whoami
    // -----------------------------------------------------------------------
    fn handle_whoami(&mut self, reply: AcceptReply) {
        let AcceptReply::Legacy(result) = reply else {
            self.fail_step_and_finish(0, failed("invalid_daemon_reply"));
            return;
        };
        let value = match result {
            Ok(v) => v,
            Err(e) => {
                self.fail_step_and_finish(0, map_rpc_error(&e));
                return;
            }
        };
        let who: WhoAmI = match serde_json::from_value(value) {
            Ok(w) => w,
            Err(_) => {
                self.fail_step_and_finish(0, failed("invalid_daemon_reply"));
                return;
            }
        };
        if who.sim_mode != (self.config.mode == AcceptanceMode::Sim) {
            self.fail_step_and_finish(0, failed("mode_mismatch"));
            return;
        }
        if who.can_write != (who.effective_role == EffectiveRole::Administrator) {
            self.fail_step_and_finish(0, failed("inconsistent_role"));
            return;
        }
        self.effective_can_write = who.can_write && !self.config.client_readonly;
        self.set_step(0, StepOutcome::Passed, "mode_verified");

        if self.abort_if_cancelled(1) {
            return;
        }

        match self.config.workflow {
            AcceptWorkflow::Readonly | AcceptWorkflow::AmdV04 => {
                self.stage = Stage::GpuInventory;
                self.current_call = Some(AcceptNextCall::Gpu {
                    binding: None,
                    request: GpuRequest::Inventory,
                });
            }
            AcceptWorkflow::NvidiaFull => {
                self.stage = Stage::NvProbeAll;
                self.current_call = Some(AcceptNextCall::Legacy {
                    select_device: None,
                    method: "probe-caps",
                    params: json!(Query::default()),
                    write: false,
                });
            }
        }
    }

    // -----------------------------------------------------------------------
    // Step 1 (v0.4): gpu.inventory
    // -----------------------------------------------------------------------
    fn handle_gpu_inventory(&mut self, reply: AcceptReply) {
        let AcceptReply::Gpu(result) = reply else {
            self.fail_step_and_finish(1, failed("invalid_daemon_reply"));
            return;
        };
        let inventory = match result {
            Ok(GpuResponse::Observations(inv, _)) => inv,
            Ok(_) => {
                self.fail_step_and_finish(1, failed("invalid_daemon_reply"));
                return;
            }
            Err(e) if e.code == -32601 => {
                self.fail_step_and_finish(1, unsupported("capability_unavailable"));
                return;
            }
            Err(e) if is_frame_limit_error(&e) => {
                let reason = if self.config.device.is_none() {
                    "device_selection_required"
                } else {
                    "invalid_daemon_reply"
                };
                self.fail_step_and_finish(1, failed(reason));
                return;
            }
            Err(e) if e.code == -32005 && self.config.device.is_some() => {
                self.fail_step_and_finish(1, failed("selected_device_missing"));
                return;
            }
            Err(e) => {
                self.fail_step_and_finish(1, map_rpc_error(&e));
                return;
            }
        };
        let expect_sim = self.config.mode == AcceptanceMode::Sim;
        if inventory.simulated != expect_sim {
            self.fail_step_and_finish(1, failed("mode_mismatch"));
            return;
        }
        let mut addresses = BTreeSet::new();
        if inventory
            .devices
            .iter()
            .any(|gpu| !addresses.insert(&gpu.binding.bdf))
        {
            self.fail_step_and_finish(1, failed("ambiguous_device_identity"));
            return;
        }
        let query = GpuQuery {
            device: None,
            require_sim: expect_sim,
        };
        if query.validate_inventory_response(&inventory).is_err() {
            self.fail_step_and_finish(1, failed("invalid_daemon_reply"));
            return;
        }
        let selected = match &self.config.device {
            Some(bdf) => match inventory.devices.iter().find(|d| &d.binding.bdf == bdf) {
                Some(gpu) => gpu,
                None => {
                    self.fail_step_and_finish(1, failed("selected_device_missing"));
                    return;
                }
            },
            None if inventory.devices.is_empty() => {
                self.fail_step_and_finish(1, unsupported("no_device"));
                return;
            }
            None if inventory.devices.len() == 1 => &inventory.devices[0],
            None if expect_sim => match inventory.devices.iter().find(|d| {
                d.binding.vendor == GpuVendor::Nvidia
                    && d.binding.bdf.as_str() == SIM_PRIMARY_BDF
                    && d.binding.uuid.as_deref() == Some(SIM_PRIMARY_UUID)
            }) {
                Some(gpu) => gpu,
                None => {
                    self.fail_step_and_finish(1, failed("device_selection_required"));
                    return;
                }
            },
            None => {
                self.fail_step_and_finish(1, failed("device_selection_required"));
                return;
            }
        };
        if let Err(issue) = validate_selected_inventory(selected, self.config.mode) {
            self.fail_step_and_finish(1, issue);
            return;
        }
        if self.config.workflow == AcceptWorkflow::AmdV04
            && selected.binding.vendor != GpuVendor::Amd
        {
            self.fail_step_and_finish(1, unsupported("amd_device_required"));
            return;
        }
        let selected = selected.clone();
        self.set_step(1, StepOutcome::Passed, "device_binding_verified");
        if self.config.workflow == AcceptWorkflow::Readonly {
            let tail = match selected.binding.vendor {
                GpuVendor::Nvidia => &READONLY_NV_TAIL,
                GpuVendor::Amd => &READONLY_AMD_TAIL,
            };
            self.report
                .steps
                .extend(tail.iter().map(|s| skipped_step(s)));
        }
        self.gpu = Some(selected);
        if self.abort_if_cancelled(2) {
            return;
        }
        self.enter_gpu_observe(ObservePurpose::Initial);
    }

    // -----------------------------------------------------------------------
    // gpu.observations (Initial, PostAmdWriteRefusal, PostStress)
    // -----------------------------------------------------------------------
    fn enter_gpu_observe(&mut self, purpose: ObservePurpose) {
        let binding = self.gpu.as_ref().expect("gpu resolved").binding.clone();
        self.stage = Stage::GpuObserve(purpose);
        self.current_call = Some(AcceptNextCall::Gpu {
            binding: Some(binding.clone()),
            request: GpuRequest::Observation(binding),
        });
    }

    fn handle_gpu_observe(&mut self, purpose: ObservePurpose, reply: AcceptReply, now: Instant) {
        let step_index = match purpose {
            ObservePurpose::Initial => 2,
            ObservePurpose::PostAmdWriteRefusal(_) => 4,
            ObservePurpose::PostStress { step_index, .. } => step_index,
        };
        let AcceptReply::Gpu(result) = reply else {
            self.fail_step_and_finish(step_index, failed("invalid_daemon_reply"));
            return;
        };
        let obs = match result {
            Ok(GpuResponse::Observations(obs, _)) => obs,
            Ok(_) => {
                self.fail_step_and_finish(step_index, failed("invalid_daemon_reply"));
                return;
            }
            Err(e) if e.code == -32010 => {
                self.fail_step_and_finish(step_index, failed("device_identity_changed"));
                return;
            }
            Err(e) => {
                self.fail_step_and_finish(step_index, map_rpc_error(&e));
                return;
            }
        };
        let expected = self.gpu.as_ref().expect("gpu resolved");
        let require_direct_read = expected.binding.vendor == GpuVendor::Amd;
        if let Err(issue) =
            validate_observation(obs, self.config.mode, expected, require_direct_read)
        {
            self.fail_step_and_finish(step_index, issue);
            return;
        }

        match purpose {
            ObservePurpose::Initial => {
                self.set_step(2, StepOutcome::Passed, "telemetry_observed");
                if self.abort_if_cancelled(3) {
                    return;
                }
                let binding = self.gpu.as_ref().expect("gpu resolved").binding.clone();
                match binding.vendor {
                    GpuVendor::Nvidia => {
                        self.stage = Stage::NvReadonlyProbe;
                        self.current_call = Some(AcceptNextCall::Legacy {
                            select_device: Some(binding.bdf.clone()),
                            method: "probe-caps",
                            params: json!(Query {
                                device: Some(binding.bdf),
                            }),
                            write: false,
                        });
                    }
                    GpuVendor::Amd => {
                        self.enter_amd_tuning_read(None);
                    }
                }
            }
            ObservePurpose::PostAmdWriteRefusal(success_reason) => {
                if self.amd_tuning.is_some() {
                    self.enter_amd_tuning_read(Some(success_reason));
                } else {
                    self.set_step(4, StepOutcome::Passed, success_reason);
                    self.after_amd_prefix(now);
                }
            }
            ObservePurpose::PostStress {
                step_index,
                workload,
            } => {
                let reason = match workload {
                    StressWorkload::Vram => "vram_workload_verified",
                    StressWorkload::Interconnect => "interconnect_workload_verified",
                };
                self.set_step(step_index, StepOutcome::Passed, reason);
                match workload {
                    StressWorkload::Vram => {
                        if self.abort_if_cancelled(6) {
                            return;
                        }
                        self.enter_amd_stress(6, StressWorkload::Interconnect);
                    }
                    StressWorkload::Interconnect => {
                        self.finish();
                    }
                }
            }
        }
    }

    // -----------------------------------------------------------------------
    // AMD Step 3 & 4: amd.tuning.read & amd.tuning.write refusal
    // -----------------------------------------------------------------------
    fn enter_amd_tuning_read(&mut self, post_write: Option<&'static str>) {
        let binding = self.gpu.as_ref().expect("amd gpu resolved").binding.clone();
        let req = AmdTuningRead {
            binding: binding.clone(),
            require_sim: self.config.mode == AcceptanceMode::Sim,
        };
        self.stage = Stage::AmdTuningRead { post_write };
        self.current_call = Some(AcceptNextCall::Gpu {
            binding: Some(binding),
            request: GpuRequest::AmdTuningRead(req),
        });
    }

    fn handle_amd_tuning_read(
        &mut self,
        post_write: Option<&'static str>,
        reply: AcceptReply,
        now: Instant,
    ) {
        let step_index = if post_write.is_some() { 4 } else { 3 };
        let AcceptReply::Gpu(result) = reply else {
            self.fail_step_and_finish(step_index, failed("invalid_daemon_reply"));
            return;
        };
        let state = match result {
            Ok(GpuResponse::AmdTuning(state)) => *state,
            Ok(_) => {
                self.fail_step_and_finish(step_index, failed("invalid_daemon_reply"));
                return;
            }
            Err(e) if post_write.is_none() && e.code == -32004 => {
                self.amd_tuning = None;
                self.set_step(3, StepOutcome::Unsupported, "amd_tuning_read_unsupported");
                if self.abort_if_cancelled(4) {
                    return;
                }
                self.enter_amd_write_rejection(now);
                return;
            }
            Err(e) => {
                self.fail_step_and_finish(step_index, map_rpc_error(&e));
                return;
            }
        };
        let expected_binding = &self.gpu.as_ref().expect("amd gpu resolved").binding;
        if let Err(issue) = validate_amd_tuning_state(&state, self.config.mode, expected_binding) {
            self.fail_step_and_finish(step_index, issue);
            return;
        }
        match post_write {
            None => {
                self.amd_tuning = Some(state);
                self.set_step(3, StepOutcome::Passed, "tuning_read_verified");
                if self.abort_if_cancelled(4) {
                    return;
                }
                self.enter_amd_write_rejection(now);
            }
            Some(success_reason) => {
                if self.amd_tuning.as_ref() != Some(&state) {
                    self.fail_step_and_finish(4, failed("amd_state_changed"));
                    return;
                }
                self.set_step(4, StepOutcome::Passed, success_reason);
                self.after_amd_prefix(now);
            }
        }
    }

    fn enter_amd_write_rejection(&mut self, now: Instant) {
        if !self.effective_can_write {
            match self.config.workflow {
                AcceptWorkflow::Readonly => {
                    self.set_step(4, StepOutcome::Unsupported, "client_readonly_write_guard");
                    self.finish();
                }
                AcceptWorkflow::AmdV04 => {
                    self.fail_step_and_finish(4, failed("permission_denied"));
                }
                AcceptWorkflow::NvidiaFull => unreachable!(),
            }
            return;
        }
        if self.config.mode == AcceptanceMode::Sim {
            self.set_step(4, StepOutcome::Unsupported, "simulated_amd_write_enabled");
            self.after_amd_prefix(now);
            return;
        }
        let binding = self.gpu.as_ref().expect("amd gpu resolved").binding.clone();
        let request = AmdTuningWrite {
            binding: binding.clone(),
            require_sim: false,
            tuning: self
                .amd_tuning
                .as_ref()
                .map(|s| s.tuning.clone())
                .unwrap_or_else(fallback_amd_tuning),
            clamp: false,
        };
        if request.validate().is_err() {
            self.fail_step_and_finish(4, failed("invalid_daemon_reply"));
            return;
        }
        self.stage = Stage::AmdWriteRefusal;
        self.current_call = Some(AcceptNextCall::Gpu {
            binding: Some(binding),
            request: GpuRequest::AmdTuningWrite(request),
        });
    }

    fn handle_amd_write_refusal(&mut self, reply: AcceptReply) {
        let AcceptReply::Gpu(result) = reply else {
            self.fail_step_and_finish(4, failed("invalid_daemon_reply"));
            return;
        };
        let success_reason = match result {
            Ok(_) => {
                self.fail_step_and_finish(4, failed("unexpected_physical_write_accepted"));
                return;
            }
            Err(e) if e.code == -32004 => "physical_write_rejected",
            Err(e) if e.code == -32003 => {
                self.fail_step_and_finish(4, failed("permission_denied"));
                return;
            }
            Err(e) if e.code == -32005 => {
                self.fail_step_and_finish(4, failed("device_lost"));
                return;
            }
            Err(e) if e.code == -32013 => {
                self.fail_step_and_finish(4, failed("connection_unavailable"));
                return;
            }
            Err(_) => {
                self.fail_step_and_finish(4, failed("unexpected_write_rejection_code"));
                return;
            }
        };
        self.enter_gpu_observe(ObservePurpose::PostAmdWriteRefusal(success_reason));
    }

    fn after_amd_prefix(&mut self, _now: Instant) {
        if self.config.workflow != AcceptWorkflow::AmdV04 {
            self.finish();
            return;
        }
        if self.abort_if_cancelled(5) {
            return;
        }
        if !self.effective_can_write {
            self.fail_step_and_finish(5, failed("permission_denied"));
            return;
        }
        self.enter_amd_stress(5, StressWorkload::Vram);
    }

    // -----------------------------------------------------------------------
    // AMD Step 5 & 6: stress_vram & stress_interconnect
    // -----------------------------------------------------------------------
    fn enter_amd_stress(&mut self, step_index: usize, workload: StressWorkload) {
        let binding = self.gpu.as_ref().expect("amd gpu resolved").binding.clone();
        let expect_sim = self.config.mode == AcceptanceMode::Sim;
        let plan = StressPlan {
            binding: binding.clone(),
            workload,
            expected_min_work: self.config.stress_work,
            timeout_ms: self.config.stress_timeout_ms,
            seed: 17,
            require_sim: expect_sim,
        };
        if plan.validate().is_err() {
            self.fail_step_and_finish(step_index, failed("invalid_daemon_reply"));
            return;
        }
        self.stage = Stage::StressStart {
            step_index,
            plan: Box::new(plan.clone()),
        };
        self.current_call = Some(AcceptNextCall::Gpu {
            binding: Some(binding),
            request: GpuRequest::Start(plan),
        });
    }

    fn enter_stress_cancel(
        &mut self,
        step_index: usize,
        lookup: StressLookup,
        reason: &'static str,
    ) {
        let binding = lookup.binding.clone();
        self.stage = Stage::StressCancel { step_index, reason };
        self.current_call = Some(AcceptNextCall::Gpu {
            binding: Some(binding),
            request: GpuRequest::Cancel(lookup),
        });
    }

    fn handle_stress_start(
        &mut self,
        step_index: usize,
        plan: StressPlan,
        reply: AcceptReply,
        now: Instant,
    ) {
        let expect_sim = self.config.mode == AcceptanceMode::Sim;
        let AcceptReply::Gpu(result) = reply else {
            self.fail_step_and_finish(step_index, failed("invalid_daemon_reply"));
            return;
        };
        let status = match result {
            Ok(GpuResponse::Stress(status)) => status,
            Ok(_) => {
                self.fail_step_and_finish(step_index, failed("invalid_daemon_reply"));
                return;
            }
            Err(e) => {
                self.fail_step_and_finish(step_index, map_stress_rpc_error(&e, expect_sim));
                return;
            }
        };
        let run_id = status.run_id;
        if let Err(issue) = validate_stress_progress(&status, &plan, expect_sim, run_id, 0) {
            self.fail_step_and_finish(step_index, issue);
            return;
        }
        if status.termination_reason.is_some() {
            self.complete_stress_status(step_index, &plan, &status);
            return;
        }
        if self.cancel_requested {
            let lookup = StressLookup {
                binding: plan.binding.clone(),
                run_id,
                require_sim: expect_sim,
            };
            self.enter_stress_cancel(step_index, lookup, "stress_cancelled");
            return;
        }
        let deadline = now + Duration::from_millis(self.config.stress_timeout_ms) + STRESS_GRACE;
        let wake_at = now + STRESS_POLL_INTERVAL;
        self.stage = Stage::StressWait {
            step_index,
            plan: Box::new(plan),
            run_id,
            last_work: status.completed_work,
            deadline,
        };
        self.current_call = Some(AcceptNextCall::Wait(wake_at));
    }

    #[allow(clippy::too_many_arguments)]
    fn handle_stress_wait(
        &mut self,
        step_index: usize,
        plan: StressPlan,
        run_id: u64,
        last_work: u64,
        deadline: Instant,
        reply: AcceptReply,
        now: Instant,
    ) {
        let AcceptReply::TimerElapsed = reply else {
            self.fail_step_and_finish(step_index, failed("invalid_daemon_reply"));
            return;
        };
        let expect_sim = self.config.mode == AcceptanceMode::Sim;
        let lookup = StressLookup {
            binding: plan.binding.clone(),
            run_id,
            require_sim: expect_sim,
        };
        if self.cancel_requested {
            self.enter_stress_cancel(step_index, lookup, "stress_cancelled");
            return;
        }
        if now >= deadline {
            self.enter_stress_cancel(step_index, lookup, "stress_timed_out");
            return;
        }
        let binding = plan.binding.clone();
        self.stage = Stage::StressPoll {
            step_index,
            plan: Box::new(plan),
            run_id,
            last_work,
            deadline,
        };
        self.current_call = Some(AcceptNextCall::Gpu {
            binding: Some(binding),
            request: GpuRequest::Status(lookup),
        });
    }

    #[allow(clippy::too_many_arguments)]
    fn handle_stress_poll(
        &mut self,
        step_index: usize,
        plan: StressPlan,
        run_id: u64,
        last_work: u64,
        deadline: Instant,
        reply: AcceptReply,
        now: Instant,
    ) {
        let expect_sim = self.config.mode == AcceptanceMode::Sim;
        let AcceptReply::Gpu(result) = reply else {
            self.fail_step_and_finish(step_index, failed("invalid_daemon_reply"));
            return;
        };
        let status = match result {
            Ok(GpuResponse::Stress(status)) => status,
            Ok(_) => {
                self.fail_step_and_finish(step_index, failed("invalid_daemon_reply"));
                return;
            }
            Err(e) => {
                self.fail_step_and_finish(step_index, map_stress_rpc_error(&e, expect_sim));
                return;
            }
        };
        if let Err(issue) = validate_stress_progress(&status, &plan, expect_sim, run_id, last_work)
        {
            self.fail_step_and_finish(step_index, issue);
            return;
        }
        if status.termination_reason.is_some() {
            self.complete_stress_status(step_index, &plan, &status);
            return;
        }
        let lookup = StressLookup {
            binding: plan.binding.clone(),
            run_id,
            require_sim: expect_sim,
        };
        if self.cancel_requested {
            self.enter_stress_cancel(step_index, lookup, "stress_cancelled");
            return;
        }
        if now >= deadline {
            self.enter_stress_cancel(step_index, lookup, "stress_timed_out");
            return;
        }
        let wake_at = now + STRESS_POLL_INTERVAL;
        self.stage = Stage::StressWait {
            step_index,
            plan: Box::new(plan),
            run_id,
            last_work: status.completed_work,
            deadline,
        };
        self.current_call = Some(AcceptNextCall::Wait(wake_at));
    }

    fn complete_stress_status(
        &mut self,
        step_index: usize,
        plan: &StressPlan,
        status: &StressStatus,
    ) {
        let Some(reason) = status.termination_reason else {
            self.fail_step_and_finish(step_index, failed("invalid_daemon_reply"));
            return;
        };
        if let Err(issue) = map_termination(reason) {
            self.fail_step_and_finish(step_index, issue);
            return;
        }
        let expected_backend = if self.config.mode == AcceptanceMode::Sim {
            ComputeBackend::Simulator
        } else {
            ComputeBackend::VulkanHardware
        };
        if status.backend != Some(expected_backend) {
            self.fail_step_and_finish(step_index, failed("unexpected_compute_backend"));
            return;
        }
        if status.data_errors != 0 {
            self.fail_step_and_finish(step_index, failed("stress_data_mismatch"));
            return;
        }
        if status.completed_work < plan.expected_min_work {
            self.fail_step_and_finish(step_index, failed("insufficient_work"));
            return;
        }
        if let Err(issue) = validate_stress_units(status) {
            self.fail_step_and_finish(step_index, issue);
            return;
        }
        if !status.passed() {
            self.fail_step_and_finish(step_index, failed("stress_failed"));
            return;
        }
        self.enter_gpu_observe(ObservePurpose::PostStress {
            step_index,
            workload: plan.workload,
        });
    }

    // -----------------------------------------------------------------------
    // NVIDIA Readonly Step 3: scoped probe-caps
    // -----------------------------------------------------------------------
    fn handle_nv_readonly_probe(&mut self, reply: AcceptReply) {
        let AcceptReply::Legacy(result) = reply else {
            self.fail_step_and_finish(3, failed("invalid_daemon_reply"));
            return;
        };
        let value = match result {
            Ok(v) => v,
            Err(e) => {
                self.fail_step_and_finish(3, map_rpc_error(&e));
                return;
            }
        };
        let mut probe: ProbeResult = match serde_json::from_value(value) {
            Ok(p) => p,
            Err(_) => {
                self.fail_step_and_finish(3, failed("invalid_daemon_reply"));
                return;
            }
        };
        if !mode_matches(self.config.mode, &probe.mode) {
            self.fail_step_and_finish(3, failed("mode_mismatch"));
            return;
        }
        if probe.devices.len() != 1 {
            self.fail_step_and_finish(3, failed("ambiguous_device_identity"));
            return;
        }
        let cap = probe.devices.remove(0);
        let binding = &self.gpu.as_ref().expect("nv gpu resolved").binding;
        if cap.identity.uuid.is_empty()
            || cap.identity.bdf != binding.bdf
            || binding.uuid.as_deref() != Some(cap.identity.uuid.as_str())
        {
            self.fail_step_and_finish(3, failed("device_identity_changed"));
            return;
        }
        self.nv_caps = Some(cap);
        self.nv_peers.clear();
        self.set_step(3, StepOutcome::Passed, "device_identity_verified");
        if self.abort_if_cancelled(4) {
            return;
        }
        self.enter_nv_baseline(4, true);
    }

    // -----------------------------------------------------------------------
    // NVIDIA Full Step 1: probe-caps
    // -----------------------------------------------------------------------
    fn handle_nv_probe_all(&mut self, reply: AcceptReply) {
        let AcceptReply::Legacy(result) = reply else {
            self.fail_step_and_finish(1, failed("invalid_daemon_reply"));
            return;
        };
        let value = match result {
            Ok(v) => v,
            Err(e) if is_frame_limit_error(&e) => {
                let Some(selected) = self.config.device.clone() else {
                    self.fail_step_and_finish(1, failed("device_selection_required"));
                    return;
                };
                if self.config.mode == AcceptanceMode::Sim {
                    self.fail_step_and_finish(1, failed("shared_sim_inventory_unavailable"));
                    return;
                }
                self.stage = Stage::NvProbeScoped(selected.clone());
                self.current_call = Some(AcceptNextCall::Legacy {
                    select_device: Some(selected.clone()),
                    method: "probe-caps",
                    params: json!(Query {
                        device: Some(selected),
                    }),
                    write: false,
                });
                return;
            }
            Err(e) => {
                self.fail_step_and_finish(1, map_rpc_error(&e));
                return;
            }
        };
        self.finish_nv_probe(value, None);
    }

    fn handle_nv_probe_scoped(&mut self, selected: PciBdf, reply: AcceptReply) {
        let AcceptReply::Legacy(result) = reply else {
            self.fail_step_and_finish(1, failed("invalid_daemon_reply"));
            return;
        };
        let value = match result {
            Ok(v) => v,
            Err(e) => {
                self.fail_step_and_finish(1, map_rpc_error(&e));
                return;
            }
        };
        self.finish_nv_probe(value, Some(&selected));
    }

    fn finish_nv_probe(&mut self, value: Value, scoped_bdf: Option<&PciBdf>) {
        let probe: ProbeResult = match serde_json::from_value(value) {
            Ok(p) => p,
            Err(_) => {
                self.fail_step_and_finish(1, failed("invalid_daemon_reply"));
                return;
            }
        };
        if !mode_matches(self.config.mode, &probe.mode) {
            self.fail_step_and_finish(1, failed("mode_mismatch"));
            return;
        }
        if let Some(expected) = scoped_bdf {
            if !matches!(probe.devices.as_slice(), [c] if &c.identity.bdf == expected) {
                self.fail_step_and_finish(1, failed("ambiguous_device_identity"));
                return;
            }
        }
        let devices = probe.devices;
        if devices.is_empty() {
            self.fail_step_and_finish(1, unsupported("no_device"));
            return;
        }
        let mut addresses = BTreeSet::new();
        let mut uuids = BTreeSet::new();
        if devices.iter().any(|cap| {
            cap.identity.uuid.is_empty()
                || !addresses.insert(&cap.identity.bdf)
                || !uuids.insert(&cap.identity.uuid)
        }) {
            self.fail_step_and_finish(1, failed("ambiguous_device_identity"));
            return;
        }
        let selected = match &self.config.device {
            Some(bdf) => match devices.iter().find(|c| &c.identity.bdf == bdf) {
                Some(c) => c,
                None => {
                    self.fail_step_and_finish(1, failed("selected_device_missing"));
                    return;
                }
            },
            None if devices.len() == 1 => &devices[0],
            None if self.config.mode == AcceptanceMode::Sim => match devices.iter().find(|c| {
                c.identity.bdf.as_str() == SIM_PRIMARY_BDF && c.identity.uuid == SIM_PRIMARY_UUID
            }) {
                Some(c) => c,
                None => {
                    self.fail_step_and_finish(1, failed("device_selection_required"));
                    return;
                }
            },
            None => {
                self.fail_step_and_finish(1, failed("device_selection_required"));
                return;
            }
        };
        let peers: Vec<PciBdf> = devices
            .iter()
            .filter(|d| d.identity.bdf != selected.identity.bdf)
            .map(|c| c.identity.bdf.clone())
            .collect();
        self.nv_caps = Some(selected.clone());
        self.nv_peers = peers;
        self.set_step(1, StepOutcome::Passed, "device_identity_verified");
        if self.abort_if_cancelled(2) {
            return;
        }
        self.enter_nv_baseline(2, false);
    }

    // -----------------------------------------------------------------------
    // NVIDIA Baseline (Step 4 in Readonly, Step 2 in NvidiaFull)
    // -----------------------------------------------------------------------
    fn enter_nv_baseline(&mut self, step_index: usize, readonly: bool) {
        let bdf = self
            .nv_caps
            .as_ref()
            .expect("nv caps resolved")
            .identity
            .bdf
            .clone();
        self.stage = Stage::NvBaseline {
            step_index,
            readonly,
            sub: BaselineStep::Status,
            snapshot: None,
            observed_ns: None,
        };
        self.current_call = Some(AcceptNextCall::Legacy {
            select_device: Some(bdf.clone()),
            method: "status",
            params: json!(Query { device: Some(bdf) }),
            write: false,
        });
    }

    fn handle_nv_baseline(
        &mut self,
        step_index: usize,
        readonly: bool,
        sub: BaselineStep,
        mut snapshot: Option<Snapshot>,
        mut observed_ns: Option<u64>,
        reply: AcceptReply,
    ) {
        let AcceptReply::Legacy(result) = reply else {
            self.fail_step_and_finish(step_index, failed("invalid_daemon_reply"));
            return;
        };
        let value = match result {
            Ok(v) => v,
            Err(e) => {
                self.fail_step_and_finish(step_index, map_rpc_error(&e));
                return;
            }
        };
        let caps = self.nv_caps.as_ref().expect("nv caps resolved").clone();
        let bdf = caps.identity.bdf.clone();

        match sub {
            BaselineStep::Status => {
                let snap = match parse_snapshot(value, &caps, self.config.mode) {
                    Ok(s) => s,
                    Err(issue) => {
                        self.fail_step_and_finish(step_index, issue);
                        return;
                    }
                };
                if snap.pending.is_some() {
                    self.fail_step_and_finish(step_index, failed("trial_already_active"));
                    return;
                }
                snapshot = Some(snap);
                self.stage = Stage::NvBaseline {
                    step_index,
                    readonly,
                    sub: BaselineStep::Bootguard,
                    snapshot,
                    observed_ns,
                };
                self.current_call = Some(AcceptNextCall::Legacy {
                    select_device: Some(bdf.clone()),
                    method: "bootguard-status",
                    params: json!(DeviceParams { device: bdf }),
                    write: false,
                });
            }
            BaselineStep::Bootguard => {
                let boot: BootGuardStatus = match serde_json::from_value(value) {
                    Ok(b) => b,
                    Err(_) => {
                        self.fail_step_and_finish(step_index, failed("invalid_daemon_reply"));
                        return;
                    }
                };
                if boot.device != bdf {
                    self.fail_step_and_finish(step_index, failed("device_identity_changed"));
                    return;
                }
                if boot.inhibited || boot.maintenance || boot.pending_transaction.is_some() {
                    self.fail_step_and_finish(step_index, failed("startup_guard_active"));
                    return;
                }
                self.stage = Stage::NvBaseline {
                    step_index,
                    readonly,
                    sub: BaselineStep::Safeguard,
                    snapshot,
                    observed_ns,
                };
                self.current_call = Some(AcceptNextCall::Legacy {
                    select_device: Some(bdf.clone()),
                    method: "safeguard-detail",
                    params: json!(DeviceParams { device: bdf }),
                    write: false,
                });
            }
            BaselineStep::Safeguard => {
                let guard: GuardDetail = match serde_json::from_value(value) {
                    Ok(g) => g,
                    Err(_) => {
                        self.fail_step_and_finish(step_index, failed("invalid_daemon_reply"));
                        return;
                    }
                };
                if guard.device != bdf {
                    self.fail_step_and_finish(step_index, failed("device_identity_changed"));
                    return;
                }
                if guard.protection_ceiling_mw.is_some() {
                    self.fail_step_and_finish(step_index, failed("safeguard_active"));
                    return;
                }
                if !readonly && self.config.mode == AcceptanceMode::Sim && !self.nv_peers.is_empty()
                {
                    // Check simulated peer devices via unfiltered `status` so we never
                    // violate `state/request.rs::classify()` selected-device scoping.
                    self.stage = Stage::NvBaseline {
                        step_index,
                        readonly,
                        sub: BaselineStep::PeersStatus,
                        snapshot,
                        observed_ns,
                    };
                    self.current_call = Some(AcceptNextCall::Legacy {
                        select_device: None,
                        method: "status",
                        params: json!(Query::default()),
                        write: false,
                    });
                } else {
                    self.stage = Stage::NvBaseline {
                        step_index,
                        readonly,
                        sub: BaselineStep::Watchdog,
                        snapshot,
                        observed_ns,
                    };
                    self.current_call = Some(AcceptNextCall::Legacy {
                        select_device: Some(bdf.clone()),
                        method: "watchdog-status",
                        params: json!(DeviceParams { device: bdf }),
                        write: false,
                    });
                }
            }
            BaselineStep::PeersStatus => {
                if let Err(issue) = check_sim_peers_idle(value, self.config.mode, &self.nv_peers) {
                    self.fail_step_and_finish(step_index, issue);
                    return;
                }
                self.stage = Stage::NvBaseline {
                    step_index,
                    readonly,
                    sub: BaselineStep::Watchdog,
                    snapshot,
                    observed_ns,
                };
                self.current_call = Some(AcceptNextCall::Legacy {
                    select_device: Some(bdf.clone()),
                    method: "watchdog-status",
                    params: json!(DeviceParams { device: bdf }),
                    write: false,
                });
            }
            BaselineStep::Watchdog => {
                let w: WatchdogStatus = match serde_json::from_value(value) {
                    Ok(w) => w,
                    Err(_) => {
                        self.fail_step_and_finish(step_index, failed("invalid_daemon_reply"));
                        return;
                    }
                };
                if w.device != bdf {
                    self.fail_step_and_finish(step_index, failed("device_identity_changed"));
                    return;
                }
                if !idle(&w) {
                    self.fail_step_and_finish(step_index, failed("trial_already_active"));
                    return;
                }
                observed_ns = Some(w.observed_mono_ns);
                self.stage = Stage::NvBaseline {
                    step_index,
                    readonly,
                    sub: BaselineStep::Scan,
                    snapshot,
                    observed_ns,
                };
                self.current_call = Some(AcceptNextCall::Legacy {
                    select_device: Some(bdf.clone()),
                    method: "scan-status",
                    params: json!(DeviceParams { device: bdf }),
                    write: false,
                });
            }
            BaselineStep::Scan => {
                let scan: ScanProgress = match serde_json::from_value(value) {
                    Ok(s) => s,
                    Err(_) => {
                        self.fail_step_and_finish(step_index, failed("invalid_daemon_reply"));
                        return;
                    }
                };
                if scan.device != bdf {
                    self.fail_step_and_finish(step_index, failed("device_identity_changed"));
                    return;
                }
                let scan_ready = match scan.phase {
                    ScanPhase::Idle => true,
                    ScanPhase::Cancelled | ScanPhase::Aborted | ScanPhase::Completed => {
                        scan.restored
                    }
                    _ => false,
                };
                if !scan_ready {
                    self.fail_step_and_finish(step_index, failed("scanner_busy_or_unrestored"));
                    return;
                }
                self.nv_baseline = Some(Baseline {
                    snapshot: snapshot.expect("baseline snapshot"),
                    observed_ns: observed_ns.expect("baseline watchdog observed_ns"),
                });
                self.set_step(step_index, StepOutcome::Passed, "baseline_read");
                if readonly {
                    self.finish();
                    return;
                }
                if self.abort_if_cancelled(3) {
                    return;
                }
                if !self.effective_can_write {
                    self.fail_step_and_finish(3, failed("permission_denied"));
                    return;
                }
                self.enter_nv_trial();
            }
        }
    }

    // -----------------------------------------------------------------------
    // NVIDIA Full Step 3: trial_write_readback (downward ladder)
    // -----------------------------------------------------------------------
    fn enter_nv_trial(&mut self) {
        let caps = self.nv_caps.as_ref().expect("nv caps resolved");
        let base = self.nv_baseline.as_ref().expect("nv baseline resolved");
        let list = match candidates(caps, &base.snapshot.settings) {
            Ok(list) => list,
            Err(issue) => {
                self.fail_step_and_finish(3, issue);
                return;
            }
        };
        self.submit_nv_trial_candidate(list, 0);
    }

    fn submit_nv_trial_candidate(&mut self, list: Vec<(Setting, Setting)>, index: usize) {
        let Some((_, requested)) = list.get(index).cloned() else {
            self.fail_step_and_finish(3, unsupported("no_reversible_setting"));
            return;
        };
        let tx = match transaction_id() {
            Ok(tx) => tx,
            Err(issue) => {
                self.fail_step_and_finish(3, issue);
                return;
            }
        };
        let bdf = self
            .nv_caps
            .as_ref()
            .expect("nv caps resolved")
            .identity
            .bdf
            .clone();
        let params = ApplyParams {
            device: bdf.clone(),
            settings: vec![requested],
            transaction: tx.clone(),
            timeout_s: self.config.reversible_trial_secs,
        };
        self.stage = Stage::NvTrial(Box::new(TrialState {
            candidates: list,
            index,
            transaction: tx,
            observed: None,
            phase: TrialStage::Apply,
        }));
        self.current_call = Some(AcceptNextCall::Legacy {
            select_device: Some(bdf),
            method: "apply",
            params: json!(params),
            write: true,
        });
    }

    fn fail_trial_and_check_watchdog(&mut self, mut state: TrialState, issue: Issue) {
        self.set_step(3, issue.0, issue.1);
        let bdf = self
            .nv_caps
            .as_ref()
            .expect("nv caps resolved")
            .identity
            .bdf
            .clone();
        state.phase = TrialStage::FailedWatchdogCheck;
        self.stage = Stage::NvTrial(Box::new(state));
        self.current_call = Some(AcceptNextCall::Legacy {
            select_device: Some(bdf.clone()),
            method: "watchdog-status",
            params: json!(DeviceParams { device: bdf }),
            write: false,
        });
    }

    fn handle_nv_trial(&mut self, mut state: TrialState, reply: AcceptReply, _now: Instant) {
        let AcceptReply::Legacy(result) = reply else {
            let step_idx = if matches!(state.phase, TrialStage::FailedWatchdogCheck) {
                4
            } else {
                3
            };
            self.fail_step_and_finish(step_idx, failed("invalid_daemon_reply"));
            return;
        };
        let caps = self.nv_caps.as_ref().expect("nv caps resolved").clone();
        let base = self
            .nv_baseline
            .as_ref()
            .expect("nv baseline resolved")
            .clone();
        let bdf = caps.identity.bdf.clone();

        match state.phase {
            TrialStage::Apply => {
                let value = match result {
                    Ok(v) => v,
                    Err(e) => {
                        self.fail_trial_and_check_watchdog(state, map_rpc_error(&e));
                        return;
                    }
                };
                let report: ApplyReport = match serde_json::from_value(value) {
                    Ok(r) => r,
                    Err(_) => {
                        self.fail_trial_and_check_watchdog(state, failed("invalid_daemon_reply"));
                        return;
                    }
                };
                if report.bdf != bdf || report.transaction != state.transaction {
                    self.fail_trial_and_check_watchdog(state, failed("trial_identity_mismatch"));
                    return;
                }
                let total = state.candidates.len();
                match report.outcome {
                    ApplyOutcome::Applied if report.pending_confirmation => {}
                    ApplyOutcome::Restored => {
                        if state.index + 1 < total {
                            state.phase = TrialStage::RestoredVerify;
                            self.stage = Stage::NvTrial(Box::new(state));
                            self.current_call = Some(AcceptNextCall::Legacy {
                                select_device: Some(bdf.clone()),
                                method: "status",
                                params: json!(Query { device: Some(bdf) }),
                                write: false,
                            });
                            return;
                        }
                        self.fail_trial_and_check_watchdog(
                            state,
                            failed("trial_failed_and_reverted"),
                        );
                        return;
                    }
                    ApplyOutcome::Partial => {
                        self.fail_trial_and_check_watchdog(
                            state,
                            failed("trial_recovery_incomplete"),
                        );
                        return;
                    }
                    ApplyOutcome::Unknown => {
                        self.fail_trial_and_check_watchdog(state, failed("trial_outcome_unknown"));
                        return;
                    }
                    _ => {
                        self.fail_trial_and_check_watchdog(state, failed("trial_not_applied"));
                        return;
                    }
                }
                let [step] = report.steps.as_slice() else {
                    self.fail_trial_and_check_watchdog(state, failed("trial_readback_mismatch"));
                    return;
                };
                let Some(observed) = step.readback.as_ref() else {
                    self.fail_trial_and_check_watchdog(state, failed("trial_readback_mismatch"));
                    return;
                };
                let (before, requested) = &state.candidates[state.index];
                if !step.attempted
                    || step.restored
                    || step.before.as_ref() != Some(before)
                    || &step.requested != requested
                    || observed == before
                    || !caps.matches_readback(requested, observed)
                {
                    self.fail_trial_and_check_watchdog(state, failed("trial_readback_mismatch"));
                    return;
                }
                state.observed = Some(observed.clone());
                state.phase = TrialStage::SnapshotVerify;
                self.stage = Stage::NvTrial(Box::new(state));
                self.current_call = Some(AcceptNextCall::Legacy {
                    select_device: Some(bdf.clone()),
                    method: "status",
                    params: json!(Query { device: Some(bdf) }),
                    write: false,
                });
            }
            TrialStage::RestoredVerify => {
                let value = match result {
                    Ok(v) => v,
                    Err(e) => {
                        self.fail_trial_and_check_watchdog(state, map_rpc_error(&e));
                        return;
                    }
                };
                let fresh = match parse_snapshot(value, &caps, self.config.mode) {
                    Ok(s) => s,
                    Err(issue) => {
                        self.fail_trial_and_check_watchdog(state, issue);
                        return;
                    }
                };
                if fresh.pending.is_some() || fresh.settings != base.snapshot.settings {
                    self.fail_trial_and_check_watchdog(state, failed("baseline_not_restored"));
                    return;
                }
                let next_idx = state.index + 1;
                self.submit_nv_trial_candidate(state.candidates, next_idx);
            }
            TrialStage::SnapshotVerify => {
                let value = match result {
                    Ok(v) => v,
                    Err(e) => {
                        self.fail_trial_and_check_watchdog(state, map_rpc_error(&e));
                        return;
                    }
                };
                let fresh = match parse_snapshot(value, &caps, self.config.mode) {
                    Ok(s) => s,
                    Err(issue) => {
                        self.fail_trial_and_check_watchdog(state, issue);
                        return;
                    }
                };
                let (_, requested) = &state.candidates[state.index];
                let observed = state.observed.as_ref().expect("observed setting");
                let mut expected = base.snapshot.settings.clone();
                expected.insert(requested.field(), observed.clone());
                if fresh.pending.as_deref() != Some(state.transaction.as_str())
                    || fresh.settings != expected
                {
                    self.fail_trial_and_check_watchdog(state, failed("trial_readback_mismatch"));
                    return;
                }
                state.phase = TrialStage::WatchdogVerify;
                self.stage = Stage::NvTrial(Box::new(state));
                self.current_call = Some(AcceptNextCall::Legacy {
                    select_device: Some(bdf.clone()),
                    method: "watchdog-status",
                    params: json!(DeviceParams { device: bdf }),
                    write: false,
                });
            }
            TrialStage::WatchdogVerify => {
                let value = match result {
                    Ok(v) => v,
                    Err(e) => {
                        self.fail_trial_and_check_watchdog(state, map_rpc_error(&e));
                        return;
                    }
                };
                let w: WatchdogStatus = match serde_json::from_value(value) {
                    Ok(w) => w,
                    Err(_) => {
                        self.fail_trial_and_check_watchdog(state, failed("invalid_daemon_reply"));
                        return;
                    }
                };
                if w.device != bdf {
                    self.fail_trial_and_check_watchdog(state, failed("device_identity_changed"));
                    return;
                }
                let deadline = match pending_deadline(
                    &w,
                    &state.transaction,
                    self.config.reversible_trial_secs,
                    base.observed_ns,
                ) {
                    Ok(d) => d,
                    Err(issue) => {
                        self.fail_trial_and_check_watchdog(state, issue);
                        return;
                    }
                };
                self.set_step(3, StepOutcome::Passed, "changed_value_read_back");
                self.enter_nv_rollback(TrialObservation {
                    transaction: state.transaction,
                    deadline,
                    verified_write: true,
                });
            }
            TrialStage::FailedWatchdogCheck => {
                let Ok(value) = result else {
                    self.finish();
                    return;
                };
                let Ok(w) = serde_json::from_value::<WatchdogStatus>(value) else {
                    self.finish();
                    return;
                };
                if w.device != bdf || w.transaction.as_deref() != Some(state.transaction.as_str()) {
                    self.finish();
                    return;
                }
                if matches!(
                    w.phase,
                    Some(TrialPhase::RecoveryClaimed | TrialPhase::NeedsRecovery)
                ) {
                    self.fail_step_and_finish(4, failed("watchdog_recovery_incomplete"));
                    return;
                }
                match pending_deadline(
                    &w,
                    &state.transaction,
                    self.config.reversible_trial_secs,
                    base.observed_ns,
                ) {
                    Ok(deadline) => {
                        self.enter_nv_rollback(TrialObservation {
                            transaction: state.transaction,
                            deadline,
                            verified_write: false,
                        });
                    }
                    Err(issue) => {
                        self.fail_step_and_finish(4, issue);
                    }
                }
            }
        }
    }

    // -----------------------------------------------------------------------
    // NVIDIA Full Step 4: watchdog_rollback
    // -----------------------------------------------------------------------
    fn enter_nv_rollback(&mut self, trial: TrialObservation) {
        let bdf = self
            .nv_caps
            .as_ref()
            .expect("nv caps resolved")
            .identity
            .bdf
            .clone();
        self.stage = Stage::NvRollback {
            trial: Box::new(trial),
            sub: RollbackStage::InitialWatchdog,
        };
        self.current_call = Some(AcceptNextCall::Legacy {
            select_device: Some(bdf.clone()),
            method: "watchdog-status",
            params: json!(DeviceParams { device: bdf }),
            write: false,
        });
    }

    fn handle_nv_rollback(
        &mut self,
        trial: TrialObservation,
        sub: RollbackStage,
        reply: AcceptReply,
        now: Instant,
    ) {
        let caps = self.nv_caps.as_ref().expect("nv caps resolved").clone();
        let base = self
            .nv_baseline
            .as_ref()
            .expect("nv baseline resolved")
            .clone();
        let bdf = caps.identity.bdf.clone();

        if let RollbackStage::PollWait {
            wait_until,
            prev_ns,
        } = sub
        {
            if !matches!(reply, AcceptReply::TimerElapsed) {
                self.fail_step_and_finish(4, failed("invalid_daemon_reply"));
                return;
            }
            if self.cancel_requested {
                self.fail_step_and_finish(4, failed("cancelled_by_user"));
                return;
            }
            self.stage = Stage::NvRollback {
                trial: Box::new(trial),
                sub: RollbackStage::PollWatchdog {
                    wait_until,
                    prev_ns,
                },
            };
            self.current_call = Some(AcceptNextCall::Legacy {
                select_device: Some(bdf.clone()),
                method: "watchdog-status",
                params: json!(DeviceParams { device: bdf }),
                write: false,
            });
            return;
        }

        let AcceptReply::Legacy(result) = reply else {
            self.fail_step_and_finish(4, failed("invalid_daemon_reply"));
            return;
        };
        let value = match result {
            Ok(v) => v,
            Err(e) => {
                self.fail_step_and_finish(4, map_rpc_error(&e));
                return;
            }
        };

        match sub {
            RollbackStage::InitialWatchdog => {
                let w: WatchdogStatus = match serde_json::from_value(value) {
                    Ok(w) => w,
                    Err(_) => {
                        self.fail_step_and_finish(4, failed("invalid_daemon_reply"));
                        return;
                    }
                };
                if w.device != bdf {
                    self.fail_step_and_finish(4, failed("device_identity_changed"));
                    return;
                }
                if self.config.mode == AcceptanceMode::Sim {
                    match pending_deadline(
                        &w,
                        &trial.transaction,
                        self.config.reversible_trial_secs,
                        base.observed_ns,
                    ) {
                        Ok(d) if d == trial.deadline => {}
                        Ok(_) => {
                            self.fail_step_and_finish(4, failed("watchdog_deadline_mismatch"));
                            return;
                        }
                        Err(issue) => {
                            self.fail_step_and_finish(4, issue);
                            return;
                        }
                    }
                    let ms = trial
                        .deadline
                        .saturating_sub(w.observed_mono_ns)
                        .div_ceil(1_000_000);
                    if ms > 1 {
                        if !self.nv_peers.is_empty() {
                            self.stage = Stage::NvRollback {
                                trial: Box::new(trial),
                                sub: RollbackStage::PeersBeforeNear { ms },
                            };
                            self.current_call = Some(AcceptNextCall::Legacy {
                                select_device: None,
                                method: "status",
                                params: json!(Query::default()),
                                write: false,
                            });
                        } else {
                            self.enter_sim_advance(trial, ms - 1, RollbackStage::InjectNear);
                        }
                    } else if ms > 0 {
                        if !self.nv_peers.is_empty() {
                            self.stage = Stage::NvRollback {
                                trial: Box::new(trial),
                                sub: RollbackStage::PeersBeforeFinal,
                            };
                            self.current_call = Some(AcceptNextCall::Legacy {
                                select_device: None,
                                method: "status",
                                params: json!(Query::default()),
                                write: false,
                            });
                        } else {
                            self.enter_sim_advance(trial, 1, RollbackStage::InjectFinal);
                        }
                    } else {
                        self.stage = Stage::NvRollback {
                            trial: Box::new(trial),
                            sub: RollbackStage::PostAdvanceWatchdog,
                        };
                        self.current_call = Some(AcceptNextCall::Legacy {
                            select_device: Some(bdf.clone()),
                            method: "watchdog-status",
                            params: json!(DeviceParams { device: bdf }),
                            write: false,
                        });
                    }
                } else {
                    let wait_until = now
                        + Duration::from_nanos(trial.deadline.saturating_sub(w.observed_mono_ns))
                        + WATCHDOG_GRACE;
                    self.evaluate_rollback_watchdog(trial, w, wait_until, None, now);
                }
            }
            RollbackStage::PeersBeforeNear { ms } => {
                if let Err(issue) = check_sim_peers_idle(value, self.config.mode, &self.nv_peers) {
                    self.fail_step_and_finish(4, issue);
                    return;
                }
                self.enter_sim_advance(trial, ms - 1, RollbackStage::InjectNear);
            }
            RollbackStage::InjectNear => {
                let ack: Injection = match serde_json::from_value(value) {
                    Ok(a) => a,
                    Err(_) => {
                        self.fail_step_and_finish(4, failed("invalid_daemon_reply"));
                        return;
                    }
                };
                if !ack.injected {
                    self.fail_step_and_finish(4, failed("simulation_event_unverified"));
                    return;
                }
                self.stage = Stage::NvRollback {
                    trial: Box::new(trial),
                    sub: RollbackStage::WatchdogNear,
                };
                self.current_call = Some(AcceptNextCall::Legacy {
                    select_device: Some(bdf.clone()),
                    method: "watchdog-status",
                    params: json!(DeviceParams { device: bdf }),
                    write: false,
                });
            }
            RollbackStage::WatchdogNear => {
                let before: WatchdogStatus = match serde_json::from_value(value) {
                    Ok(w) => w,
                    Err(_) => {
                        self.fail_step_and_finish(4, failed("invalid_daemon_reply"));
                        return;
                    }
                };
                if before.device != bdf {
                    self.fail_step_and_finish(4, failed("device_identity_changed"));
                    return;
                }
                if before.transaction.as_deref() != Some(trial.transaction.as_str())
                    || before.phase != Some(TrialPhase::Pending)
                    || before.deadline_mono_ns != Some(trial.deadline)
                    || before.observed_mono_ns >= trial.deadline
                {
                    self.fail_step_and_finish(4, failed("watchdog_withdrew_early"));
                    return;
                }
                if !self.nv_peers.is_empty() {
                    self.stage = Stage::NvRollback {
                        trial: Box::new(trial),
                        sub: RollbackStage::PeersBeforeFinal,
                    };
                    self.current_call = Some(AcceptNextCall::Legacy {
                        select_device: None,
                        method: "status",
                        params: json!(Query::default()),
                        write: false,
                    });
                } else {
                    self.enter_sim_advance(trial, 1, RollbackStage::InjectFinal);
                }
            }
            RollbackStage::PeersBeforeFinal => {
                if let Err(issue) = check_sim_peers_idle(value, self.config.mode, &self.nv_peers) {
                    self.fail_step_and_finish(4, issue);
                    return;
                }
                self.enter_sim_advance(trial, 1, RollbackStage::InjectFinal);
            }
            RollbackStage::InjectFinal => {
                let ack: Injection = match serde_json::from_value(value) {
                    Ok(a) => a,
                    Err(_) => {
                        self.fail_step_and_finish(4, failed("invalid_daemon_reply"));
                        return;
                    }
                };
                if !ack.injected {
                    self.fail_step_and_finish(4, failed("simulation_event_unverified"));
                    return;
                }
                self.stage = Stage::NvRollback {
                    trial: Box::new(trial),
                    sub: RollbackStage::PostAdvanceWatchdog,
                };
                self.current_call = Some(AcceptNextCall::Legacy {
                    select_device: Some(bdf.clone()),
                    method: "watchdog-status",
                    params: json!(DeviceParams { device: bdf }),
                    write: false,
                });
            }
            RollbackStage::PostAdvanceWatchdog => {
                let w: WatchdogStatus = match serde_json::from_value(value) {
                    Ok(w) => w,
                    Err(_) => {
                        self.fail_step_and_finish(4, failed("invalid_daemon_reply"));
                        return;
                    }
                };
                if w.device != bdf {
                    self.fail_step_and_finish(4, failed("device_identity_changed"));
                    return;
                }
                let wait_until = now
                    + Duration::from_nanos(trial.deadline.saturating_sub(w.observed_mono_ns))
                    + WATCHDOG_GRACE;
                self.evaluate_rollback_watchdog(trial, w, wait_until, None, now);
            }
            RollbackStage::PollWatchdog {
                wait_until,
                prev_ns,
            } => {
                let w: WatchdogStatus = match serde_json::from_value(value) {
                    Ok(w) => w,
                    Err(_) => {
                        self.fail_step_and_finish(4, failed("invalid_daemon_reply"));
                        return;
                    }
                };
                if w.device != bdf {
                    self.fail_step_and_finish(4, failed("device_identity_changed"));
                    return;
                }
                self.evaluate_rollback_watchdog(trial, w, wait_until, Some(prev_ns), now);
            }
            RollbackStage::FinalSnapshot => {
                let fresh = match parse_snapshot(value, &caps, self.config.mode) {
                    Ok(s) => s,
                    Err(issue) => {
                        self.fail_step_and_finish(4, issue);
                        return;
                    }
                };
                if fresh.pending.is_some() || fresh.settings != base.snapshot.settings {
                    self.fail_step_and_finish(4, failed("baseline_not_restored"));
                    return;
                }
                self.set_step(4, StepOutcome::Passed, "deadline_and_baseline_verified");
                if !trial.verified_write {
                    self.finish();
                    return;
                }
                if self.abort_if_cancelled(5) {
                    return;
                }
                self.enter_nv_fan_guard();
            }
            RollbackStage::PollWait { .. } => unreachable!(),
        }
    }

    fn enter_sim_advance(&mut self, trial: TrialObservation, ms: u64, sub: RollbackStage) {
        let bdf = self
            .nv_caps
            .as_ref()
            .expect("nv caps resolved")
            .identity
            .bdf
            .clone();
        self.stage = Stage::NvRollback {
            trial: Box::new(trial),
            sub,
        };
        self.current_call = Some(AcceptNextCall::Legacy {
            select_device: Some(bdf.clone()),
            method: "sim-inject",
            params: json!(InjectParams {
                device: bdf,
                fault: SimFault::Advance { ms },
            }),
            write: true,
        });
    }

    fn evaluate_rollback_watchdog(
        &mut self,
        trial: TrialObservation,
        w: WatchdogStatus,
        wait_until: Instant,
        prev_ns: Option<u64>,
        now: Instant,
    ) {
        if let Some(prev) = prev_ns {
            if w.observed_mono_ns < prev {
                self.fail_step_and_finish(4, failed("clock_regressed"));
                return;
            }
        }
        if idle(&w) {
            if w.observed_mono_ns < trial.deadline {
                self.fail_step_and_finish(4, failed("watchdog_withdrew_early"));
                return;
            }
            let bdf = self
                .nv_caps
                .as_ref()
                .expect("nv caps resolved")
                .identity
                .bdf
                .clone();
            self.stage = Stage::NvRollback {
                trial: Box::new(trial),
                sub: RollbackStage::FinalSnapshot,
            };
            self.current_call = Some(AcceptNextCall::Legacy {
                select_device: Some(bdf.clone()),
                method: "status",
                params: json!(Query { device: Some(bdf) }),
                write: false,
            });
            return;
        }
        if w.transaction.as_deref() != Some(trial.transaction.as_str())
            || w.phase != Some(TrialPhase::Pending)
            || w.deadline_mono_ns != Some(trial.deadline)
        {
            self.fail_step_and_finish(4, failed("watchdog_recovery_unverified"));
            return;
        }
        if now >= wait_until {
            self.fail_step_and_finish(4, failed("watchdog_rollback_timeout"));
            return;
        }
        if self.cancel_requested {
            self.fail_step_and_finish(4, failed("cancelled_by_user"));
            return;
        }
        let wake_at = now + WATCHDOG_POLL_INTERVAL;
        self.stage = Stage::NvRollback {
            trial: Box::new(trial),
            sub: RollbackStage::PollWait {
                wait_until,
                prev_ns: w.observed_mono_ns,
            },
        };
        self.current_call = Some(AcceptNextCall::Wait(wake_at));
    }

    // -----------------------------------------------------------------------
    // NVIDIA Full Step 5: external_fan_ownership
    // -----------------------------------------------------------------------
    fn enter_nv_fan_guard(&mut self) {
        let state = FanGuardState {
            phase: FanPhase::InitialStatus,
            index: 0,
            baseline: Setting::Fan {
                index: 0,
                percent: None,
            },
            external: Setting::Fan {
                index: 0,
                percent: None,
            },
            sim_injected: false,
            tested_result: None,
            last_snapshot: None,
        };
        self.request_fan_status_snap(state, FanPhase::InitialStatus);
    }

    fn request_fan_status_snap(&mut self, mut state: FanGuardState, phase: FanPhase) {
        let bdf = self
            .nv_caps
            .as_ref()
            .expect("nv caps resolved")
            .identity
            .bdf
            .clone();
        state.phase = phase;
        state.last_snapshot = None;
        self.stage = Stage::NvFanGuard(Box::new(state));
        self.current_call = Some(AcceptNextCall::Legacy {
            select_device: Some(bdf.clone()),
            method: "status",
            params: json!(Query { device: Some(bdf) }),
            write: false,
        });
    }

    fn request_fan_query(&mut self, mut state: FanGuardState, phase: FanPhase, snap: Snapshot) {
        let bdf = self
            .nv_caps
            .as_ref()
            .expect("nv caps resolved")
            .identity
            .bdf
            .clone();
        state.phase = phase;
        state.last_snapshot = Some(snap);
        self.stage = Stage::NvFanGuard(Box::new(state));
        self.current_call = Some(AcceptNextCall::Legacy {
            select_device: Some(bdf.clone()),
            method: "fan",
            params: json!(FanRequest::Status { device: bdf }),
            write: false,
        });
    }

    fn start_fan_cleanup_or_finish(&mut self, mut state: FanGuardState, tested: Check<()>) {
        if state.sim_injected {
            state.tested_result = Some(tested);
            self.request_fan_status_snap(state, FanPhase::CleanupCheckStatus);
        } else {
            match tested {
                Ok(()) => {
                    self.set_step(5, StepOutcome::Passed, "external_target_preserved");
                    self.finish();
                }
                Err(issue) => self.fail_step_and_finish(5, issue),
            }
        }
    }

    fn handle_nv_fan_guard(&mut self, mut state: FanGuardState, reply: AcceptReply) {
        let AcceptReply::Legacy(result) = reply else {
            self.fail_step_and_finish(5, failed("invalid_daemon_reply"));
            return;
        };
        let caps = self.nv_caps.as_ref().expect("nv caps resolved").clone();
        let bdf = caps.identity.bdf.clone();

        match state.phase {
            FanPhase::InitialStatus => {
                let value = match result {
                    Ok(v) => v,
                    Err(e) => {
                        self.fail_step_and_finish(5, map_rpc_error(&e));
                        return;
                    }
                };
                let snap = match parse_snapshot(value, &caps, self.config.mode) {
                    Ok(s) => s,
                    Err(issue) => {
                        self.fail_step_and_finish(5, issue);
                        return;
                    }
                };
                if snap.pending.is_some() {
                    self.fail_step_and_finish(5, failed("trial_already_active"));
                    return;
                }
                self.request_fan_query(state, FanPhase::InitialFans, snap);
            }
            FanPhase::InitialFans => {
                let value = match result {
                    Ok(v) => v,
                    Err(e) => {
                        self.fail_step_and_finish(5, map_rpc_error(&e));
                        return;
                    }
                };
                let snap = state.last_snapshot.take().expect("fan snapshot");
                let initial = match parse_fans_reply(value, &snap, &caps) {
                    Ok(f) => f,
                    Err(issue) => {
                        self.fail_step_and_finish(5, issue);
                        return;
                    }
                };
                let available: Vec<_> = caps
                    .fans
                    .iter()
                    .filter(|f| f.restore_auto && initial.available(f.index))
                    .collect();
                for fan in &available {
                    if let Some(
                        s @ Setting::Fan {
                            percent: Some(p), ..
                        },
                    ) = initial.setting(fan.index)
                    {
                        if *p <= 100 {
                            state.index = fan.index;
                            state.external = s.clone();
                            state.sim_injected = false;
                            self.request_fan_status_snap(state, FanPhase::GuardBeforeStatus);
                            return;
                        }
                    }
                }
                if self.config.mode == AcceptanceMode::Hardware {
                    self.fail_step_and_finish(5, unsupported("external_fan_not_observed"));
                    return;
                }
                let Some(fan) = available.into_iter().find(|f| {
                    f.manual
                        && f.min_percent <= f.max_percent
                        && f.max_percent <= 100
                        && matches!(
                            initial.setting(f.index),
                            Some(Setting::Fan { percent: None, .. })
                        )
                }) else {
                    self.fail_step_and_finish(5, unsupported("sim_fan_fixture_unavailable"));
                    return;
                };
                let baseline = Setting::Fan {
                    index: fan.index,
                    percent: None,
                };
                let external = Setting::Fan {
                    index: fan.index,
                    percent: Some(77_u8.clamp(fan.min_percent, fan.max_percent)),
                };
                state.index = fan.index;
                state.baseline = baseline;
                state.external = external.clone();
                state.sim_injected = true;
                state.phase = FanPhase::SimInjectExternal;
                self.stage = Stage::NvFanGuard(Box::new(state));
                self.current_call = Some(AcceptNextCall::Legacy {
                    select_device: Some(bdf.clone()),
                    method: "sim-inject",
                    params: json!(InjectParams {
                        device: bdf,
                        fault: SimFault::ExternalWrite { setting: external },
                    }),
                    write: true,
                });
            }
            FanPhase::SimInjectExternal => {
                let tested: Check<()> = match result {
                    Ok(v) => match serde_json::from_value::<Injection>(v) {
                        Ok(ack) if ack.injected => Ok(()),
                        Ok(_) => Err(failed("simulation_event_unverified")),
                        Err(_) => Err(failed("invalid_daemon_reply")),
                    },
                    Err(e) => Err(map_rpc_error(&e)),
                };
                if let Err(issue) = tested {
                    self.start_fan_cleanup_or_finish(state, Err(issue));
                    return;
                }
                self.request_fan_status_snap(state, FanPhase::GuardBeforeStatus);
            }
            FanPhase::GuardBeforeStatus => {
                let snap = match result
                    .map_err(|e| map_rpc_error(&e))
                    .and_then(|v| parse_snapshot(v, &caps, self.config.mode))
                    .and_then(|s| {
                        if s.pending.is_some() {
                            Err(failed("trial_already_active"))
                        } else {
                            Ok(s)
                        }
                    }) {
                    Ok(s) => s,
                    Err(issue) => {
                        self.start_fan_cleanup_or_finish(state, Err(issue));
                        return;
                    }
                };
                self.request_fan_query(state, FanPhase::GuardBeforeFans, snap);
            }
            FanPhase::GuardBeforeFans => {
                let snap = state.last_snapshot.take().expect("fan snapshot");
                let before = match result
                    .map_err(|e| map_rpc_error(&e))
                    .and_then(|v| parse_fans_reply(v, &snap, &caps))
                {
                    Ok(f) => f,
                    Err(issue) => {
                        self.start_fan_cleanup_or_finish(state, Err(issue));
                        return;
                    }
                };
                if !before.available(state.index)
                    || before.setting(state.index) != Some(&state.external)
                {
                    self.start_fan_cleanup_or_finish(state, Err(failed("fan_state_changed")));
                    return;
                }
                let index = state.index;
                state.phase = FanPhase::GuardAuto;
                self.stage = Stage::NvFanGuard(Box::new(state));
                self.current_call = Some(AcceptNextCall::Legacy {
                    select_device: Some(bdf.clone()),
                    method: "fan",
                    params: json!(FanRequest::Auto { device: bdf, index }),
                    write: true,
                });
            }
            FanPhase::GuardAuto => {
                let guard_ok = match result {
                    Err(e)
                        if e.code == -32009
                            && e.message == "fan is under external manual control" =>
                    {
                        Ok(())
                    }
                    Err(e) => Err(map_rpc_error(&e)),
                    Ok(_) => Err(failed("external_fan_guard_not_observed")),
                };
                if let Err(issue) = guard_ok {
                    self.start_fan_cleanup_or_finish(state, Err(issue));
                    return;
                }
                self.request_fan_status_snap(state, FanPhase::GuardAfterStatus);
            }
            FanPhase::GuardAfterStatus => {
                let snap = match result
                    .map_err(|e| map_rpc_error(&e))
                    .and_then(|v| parse_snapshot(v, &caps, self.config.mode))
                    .and_then(|s| {
                        if s.pending.is_some() {
                            Err(failed("trial_already_active"))
                        } else {
                            Ok(s)
                        }
                    }) {
                    Ok(s) => s,
                    Err(issue) => {
                        self.start_fan_cleanup_or_finish(state, Err(issue));
                        return;
                    }
                };
                self.request_fan_query(state, FanPhase::GuardAfterFans, snap);
            }
            FanPhase::GuardAfterFans => {
                let snap = state.last_snapshot.take().expect("fan snapshot");
                let after = match result
                    .map_err(|e| map_rpc_error(&e))
                    .and_then(|v| parse_fans_reply(v, &snap, &caps))
                {
                    Ok(f) => f,
                    Err(issue) => {
                        self.start_fan_cleanup_or_finish(state, Err(issue));
                        return;
                    }
                };
                let tested = if !after.available(state.index)
                    || after.setting(state.index) != Some(&state.external)
                {
                    Err(failed("external_fan_changed"))
                } else {
                    Ok(())
                };
                self.start_fan_cleanup_or_finish(state, tested);
            }
            FanPhase::CleanupCheckStatus => {
                let snap = match result
                    .map_err(|e| map_rpc_error(&e))
                    .and_then(|v| parse_snapshot(v, &caps, self.config.mode))
                    .and_then(|s| {
                        if s.pending.is_some() {
                            Err(failed("trial_already_active"))
                        } else {
                            Ok(s)
                        }
                    }) {
                    Ok(s) => s,
                    Err(issue) => {
                        self.fail_step_and_finish(5, issue);
                        return;
                    }
                };
                self.request_fan_query(state, FanPhase::CleanupCheckFans, snap);
            }
            FanPhase::CleanupCheckFans => {
                let snap = state.last_snapshot.take().expect("fan snapshot");
                let current = match result
                    .map_err(|e| map_rpc_error(&e))
                    .and_then(|v| parse_fans_reply(v, &snap, &caps))
                {
                    Ok(f) => f,
                    Err(issue) => {
                        self.fail_step_and_finish(5, issue);
                        return;
                    }
                };
                if !current.available(state.index) {
                    self.fail_step_and_finish(5, failed("sim_fan_fixture_changed"));
                    return;
                }
                if current.setting(state.index) != Some(&state.baseline) {
                    if current.setting(state.index) != Some(&state.external) {
                        self.fail_step_and_finish(5, failed("sim_fan_fixture_changed"));
                        return;
                    }
                    let restore = state.baseline.clone();
                    state.phase = FanPhase::CleanupRestoreInject;
                    self.stage = Stage::NvFanGuard(Box::new(state));
                    self.current_call = Some(AcceptNextCall::Legacy {
                        select_device: Some(bdf.clone()),
                        method: "sim-inject",
                        params: json!(InjectParams {
                            device: bdf,
                            fault: SimFault::ExternalWrite { setting: restore },
                        }),
                        write: true,
                    });
                    return;
                }
                match state.tested_result.unwrap_or(Ok(())) {
                    Ok(()) => {
                        self.set_step(5, StepOutcome::Passed, "external_target_preserved");
                        self.finish();
                    }
                    Err(issue) => self.fail_step_and_finish(5, issue),
                }
            }
            FanPhase::CleanupRestoreInject => {
                let ok = match result {
                    Ok(v) => match serde_json::from_value::<Injection>(v) {
                        Ok(ack) if ack.injected => Ok(()),
                        Ok(_) => Err(failed("simulation_event_unverified")),
                        Err(_) => Err(failed("invalid_daemon_reply")),
                    },
                    Err(e) => Err(map_rpc_error(&e)),
                };
                if let Err(issue) = ok {
                    self.fail_step_and_finish(5, issue);
                    return;
                }
                self.request_fan_status_snap(state, FanPhase::CleanupVerifyStatus);
            }
            FanPhase::CleanupVerifyStatus => {
                let snap = match result
                    .map_err(|e| map_rpc_error(&e))
                    .and_then(|v| parse_snapshot(v, &caps, self.config.mode))
                    .and_then(|s| {
                        if s.pending.is_some() {
                            Err(failed("trial_already_active"))
                        } else {
                            Ok(s)
                        }
                    }) {
                    Ok(s) => s,
                    Err(issue) => {
                        self.fail_step_and_finish(5, issue);
                        return;
                    }
                };
                self.request_fan_query(state, FanPhase::CleanupVerifyFans, snap);
            }
            FanPhase::CleanupVerifyFans => {
                let snap = state.last_snapshot.take().expect("fan snapshot");
                let final_state = match result
                    .map_err(|e| map_rpc_error(&e))
                    .and_then(|v| parse_fans_reply(v, &snap, &caps))
                {
                    Ok(f) => f,
                    Err(issue) => {
                        self.fail_step_and_finish(5, issue);
                        return;
                    }
                };
                if !final_state.available(state.index)
                    || final_state.setting(state.index) != Some(&state.baseline)
                {
                    self.fail_step_and_finish(5, failed("sim_fan_fixture_not_restored"));
                    return;
                }
                match state.tested_result.unwrap_or(Ok(())) {
                    Ok(()) => {
                        self.set_step(5, StepOutcome::Passed, "external_target_preserved");
                        self.finish();
                    }
                    Err(issue) => self.fail_step_and_finish(5, issue),
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use isg_protocol::{
        BandwidthSample, DeviceIdentity, FanCaps, OffsetApi, OffsetCaps, PowerCaps,
    };

    const NV_PRIMARY: &str = "0000:21:00.0";
    const NV_PEER: &str = "0000:42:00.0";
    const NV_UUID: &str = "GPU-00000000-0000-4000-8000-00000000000a";
    const NV_PEER_UUID: &str = "GPU-00000000-0000-4000-8000-00000000000b";
    const AMD_HW: &str = "0000:03:00.0";
    const AMD_SIM: &str = "0000:7e:00.0";
    const ORIGINAL_MW: u32 = 177_000;

    fn assert_privacy_clean(report: &AcceptanceReport, extras: &[&str]) {
        let json = serde_json::to_string(report).unwrap();
        for forbidden in [
            NV_PRIMARY,
            NV_PEER,
            NV_UUID,
            NV_PEER_UUID,
            AMD_HW,
            AMD_SIM,
            "SIM-AMD-7E00",
            "amdgpu-sysfs",
            "sim-amdgpu",
            "/run",
            "/sys",
            "private-secret-host",
            "private fixture",
        ]
        .iter()
        .chain(extras.iter())
        {
            assert!(
                !json.contains(forbidden),
                "forbidden token {forbidden:?} leaked in {json}"
            );
        }
    }

    fn amd_binding(sim: bool, generation: u64) -> GpuBinding {
        GpuBinding {
            bdf: (if sim { AMD_SIM } else { AMD_HW }).parse().unwrap(),
            uuid: sim.then(|| "SIM-AMD-7E00".into()),
            generation,
            vendor: GpuVendor::Amd,
        }
    }

    fn nv_binding(bdf: &str, uuid: &str, generation: u64) -> GpuBinding {
        GpuBinding {
            bdf: bdf.parse().unwrap(),
            uuid: Some(uuid.into()),
            generation,
            vendor: GpuVendor::Nvidia,
        }
    }

    fn amd_observations(sim: bool, generation: u64, with_readings: bool) -> GpuObservations {
        let binding = amd_binding(sim, generation);
        let prov = if sim { "sim-amdgpu" } else { "amdgpu-sysfs" };
        let readings = if with_readings {
            vec![serde_json::from_value(json!({
                "key": {
                    "provider": prov,
                    "device_id": binding.bdf.as_str(),
                    "channel_id": "hwmon/hwmon1/temp1_input",
                    "metric": "gpu_temperature",
                    "unit": "C"
                },
                "bus_epoch": 1,
                "provider_epoch": generation.to_string(),
                "sample_seq": 1,
                "value": 45.0,
                "collected_at_mono_ns": 1_000,
                "time_basis": "direct_read",
                "status": "ok",
                "ttl_ns": 1_000_000_000u64
            }))
            .unwrap()]
        } else {
            Vec::new()
        };
        GpuObservations {
            simulated: sim,
            devices: vec![GpuObservation {
                binding,
                provider: prov.into(),
                readings,
            }],
        }
    }

    fn nv_observations(sim: bool, with_readings: bool) -> GpuObservations {
        let binding = nv_binding(NV_PRIMARY, NV_UUID, 2);
        let prov = if sim { "sim.nvml" } else { "nvml" };
        let readings = if with_readings {
            vec![serde_json::from_value(json!({
                "key": {
                    "provider": prov,
                    "device_id": NV_UUID,
                    "channel_id": "gpu",
                    "metric": "gpu_temperature",
                    "unit": "C"
                },
                "bus_epoch": 1,
                "provider_epoch": "1",
                "sample_seq": 1,
                "value": 42.0,
                "collected_at_mono_ns": 1_000,
                "time_basis": "source_sample",
                "status": "ok",
                "ttl_ns": 1_000_000_000u64
            }))
            .unwrap()]
        } else {
            Vec::new()
        };
        GpuObservations {
            simulated: sim,
            devices: vec![GpuObservation {
                binding,
                provider: prov.into(),
                readings,
            }],
        }
    }

    fn sample_amd_tuning(sim: bool, generation: u64) -> AmdTuningState {
        AmdTuningState {
            binding: amd_binding(sim, generation),
            simulated: sim,
            capabilities: isg_protocol::AmdTuningCaps {
                core_min_mhz: Some(AmdRange {
                    min: 300,
                    max: 2500,
                    step: Some(5),
                    step_origin: Some(300),
                }),
                core_max_mhz: Some(AmdRange {
                    min: 500,
                    max: 3000,
                    step: Some(5),
                    step_origin: Some(500),
                }),
                voltage_offset_mv: Some(AmdRange {
                    min: -150,
                    max: 50,
                    step: Some(5),
                    step_origin: Some(0),
                }),
                fan_temperature_c: Some(AmdRange {
                    min: 20,
                    max: 100,
                    step: None,
                    step_origin: None,
                }),
                fan_duty_percent: Some(AmdRange {
                    min: 0,
                    max: 100,
                    step: None,
                    step_origin: None,
                }),
            },
            tuning: AmdTuning {
                core_min_mhz: 500,
                core_max_mhz: 2400,
                voltage_offset_mv: 0,
                fan_curve: [(35, 20), (50, 35), (65, 55), (80, 75), (95, 90)].map(
                    |(temperature_c, duty_percent)| AmdFanAnchor {
                        temperature_c,
                        duty_percent,
                    },
                ),
            },
        }
    }

    fn sample_nv_caps(
        bdf: &str,
        uuid: &str,
        power_step: Option<u32>,
        with_power: bool,
        offset_min: i32,
    ) -> DeviceCaps {
        let mut capabilities = BTreeMap::new();
        if with_power {
            capabilities.insert("power.write".into(), "untested".into());
        }
        DeviceCaps {
            identity: DeviceIdentity {
                bdf: bdf.parse().unwrap(),
                uuid: uuid.into(),
                name: "private fixture gpu".into(),
                generation: 8,
            },
            driver: "570.86.16".into(),
            offsets: vec![OffsetCaps {
                domain: ClockDomain::Graphics,
                pstate: 0,
                api: OffsetApi::ClockOffsets,
                min_mhz: offset_min,
                max_mhz: 200,
                current_mhz: 0,
                step_mhz: None,
                write_support: WriteSupport::Untested,
            }],
            power: with_power.then_some(PowerCaps {
                min_mw: 100_000,
                max_mw: 210_000,
                default_mw: 180_000,
                step_mw: power_step,
            }),
            locked_clocks: None,
            fans: vec![FanCaps {
                index: 1,
                min_percent: 20,
                max_percent: 100,
                manual: true,
                restore_auto: true,
            }],
            temperature_limit_c: None,
            locked_clock_step_mhz: None,
            locked_clock_readback: false,
            capabilities,
        }
    }

    fn drive<F>(mut runner: AcceptRunner, mut respond: F) -> AcceptanceReport
    where
        F: FnMut(&AcceptNextCall, &mut AcceptRunner, &mut Instant) -> AcceptReply,
    {
        let mut now = Instant::now();
        let mut steps = 0_u32;
        while let Some(call) = runner.next_call().cloned() {
            steps += 1;
            assert!(steps < 500, "accept runner did not terminate");
            let reply = respond(&call, &mut runner, &mut now);
            runner.on_reply(reply, now);
        }
        assert!(runner.is_finished());
        runner.into_report()
    }

    #[test]
    fn readonly_nvidia_five_steps_pass_with_zero_writes_and_zero_leakage() {
        let cfg = AcceptConfig::new(
            AcceptWorkflow::Readonly,
            AcceptanceMode::Hardware,
            Some(NV_PRIMARY.parse().unwrap()),
            true,
        );
        let caps = sample_nv_caps(NV_PRIMARY, NV_UUID, Some(1000), true, -200);
        let mut write_calls = 0_u32;
        let report = drive(AcceptRunner::start(cfg), |call, _, now| match call {
            AcceptNextCall::Legacy {
                method,
                params,
                write,
                ..
            } => {
                if *write {
                    write_calls += 1;
                }
                match *method {
                    "whoami" => AcceptReply::Legacy(Ok(json!({
                        "sim_mode": false,
                        "can_write": false,
                        "effective_role": "monitor"
                    }))),
                    "probe-caps" => {
                        assert_eq!(params["device"], NV_PRIMARY);
                        AcceptReply::Legacy(Ok(json!({"mode": "nvml", "devices": [caps]})))
                    }
                    "status" => AcceptReply::Legacy(Ok(json!({
                        "mode": "nvml",
                        "sleeping": false,
                        "devices": [{
                            "identity": caps.identity,
                            "settings": [{"kind": "power_limit", "mw": ORIGINAL_MW}],
                            "pending_transaction": null,
                            "maintenance": false,
                            "diagnostics": []
                        }],
                        "telemetry": {"bus_epoch": 1, "frame_seq": 1, "published_at_mono_ns": 1000, "samples": []}
                    }))),
                    "bootguard-status" => AcceptReply::Legacy(Ok(json!({
                        "device": NV_PRIMARY,
                        "startup_profile": null,
                        "maintenance": false,
                        "pending_transaction": null,
                        "inhibited": false
                    }))),
                    "safeguard-detail" => AcceptReply::Legacy(Ok(json!({
                        "device": NV_PRIMARY,
                        "connectors": [],
                        "device_min_mw": 100_000,
                        "default_mw": 180_000,
                        "protection_ceiling_mw": null,
                        "acknowledged": false,
                        "events": []
                    }))),
                    "watchdog-status" => AcceptReply::Legacy(Ok(json!({
                        "device": NV_PRIMARY,
                        "observed_mono_ns": 9_000_000,
                        "transaction": null,
                        "phase": null,
                        "deadline_mono_ns": null,
                        "remaining_ms": null
                    }))),
                    "scan-status" => AcceptReply::Legacy(Ok(json!({
                        "device": NV_PRIMARY,
                        "job_id": null,
                        "phase": "idle",
                        "limits": isg_protocol::ScanLimits::default(),
                        "anchor": null,
                        "voltage_mv": null,
                        "frequency_mhz": null,
                        "quantum_mhz": null,
                        "anchors": [],
                        "confidence_pct": null,
                        "restored": false,
                        "reason": null,
                        "curve": null
                    }))),
                    other => panic!("unexpected legacy method {other}"),
                }
            }
            AcceptNextCall::Gpu { request, .. } => match request {
                GpuRequest::Inventory => AcceptReply::Gpu(Ok(GpuResponse::Observations(
                    nv_observations(false, false),
                    *now,
                ))),
                GpuRequest::Observation(_) => AcceptReply::Gpu(Ok(GpuResponse::Observations(
                    nv_observations(false, true),
                    *now,
                ))),
                other => panic!("unexpected gpu request {other:?}"),
            },
            AcceptNextCall::Wait(at) => {
                *now = *at;
                AcceptReply::TimerElapsed
            }
        });
        assert!(report.passed, "{report:?}");
        assert_eq!(report.profile, Some(AcceptanceProfile::V04Readonly));
        assert_eq!(report.reversible_trial_secs, 0);
        assert_eq!(write_calls, 0);
        let summary: Vec<(&str, StepOutcome, &str)> = report
            .steps
            .iter()
            .map(|s| (s.step.as_str(), s.outcome, s.reason.as_str()))
            .collect();
        assert_eq!(
            summary,
            vec![
                ("connection", StepOutcome::Passed, "mode_verified"),
                (
                    "gpu_inventory",
                    StepOutcome::Passed,
                    "device_binding_verified"
                ),
                (
                    "gpu_observations",
                    StepOutcome::Passed,
                    "telemetry_observed"
                ),
                (
                    "probe_caps",
                    StepOutcome::Passed,
                    "device_identity_verified"
                ),
                ("baseline", StepOutcome::Passed, "baseline_read"),
            ]
        );
        assert_privacy_clean(&report, &[]);
    }

    #[test]
    fn readonly_amd_covers_hardware_admin_sim_admin_and_client_readonly_guard() {
        // 1. Hardware Admin verifies -32004 and unchanged readback.
        let mut amd_writes = 0_u32;
        let hw_admin = drive(
            AcceptRunner::start(AcceptConfig::new(
                AcceptWorkflow::Readonly,
                AcceptanceMode::Hardware,
                Some(AMD_HW.parse().unwrap()),
                false,
            )),
            |call, _, now| match call {
                AcceptNextCall::Legacy {
                    method: "whoami", ..
                } => AcceptReply::Legacy(Ok(json!({
                    "sim_mode": false,
                    "can_write": true,
                    "effective_role": "administrator"
                }))),
                AcceptNextCall::Gpu { request, .. } => match request {
                    GpuRequest::Inventory => AcceptReply::Gpu(Ok(GpuResponse::Observations(
                        amd_observations(false, 4, false),
                        *now,
                    ))),
                    GpuRequest::Observation(_) => AcceptReply::Gpu(Ok(GpuResponse::Observations(
                        amd_observations(false, 4, true),
                        *now,
                    ))),
                    GpuRequest::AmdTuningRead(_) => AcceptReply::Gpu(Ok(GpuResponse::AmdTuning(
                        Box::new(sample_amd_tuning(false, 4)),
                    ))),
                    GpuRequest::AmdTuningWrite(_) => {
                        amd_writes += 1;
                        AcceptReply::Gpu(Err(RpcError::new(
                            -32004,
                            format!("private-secret-host {AMD_HW} unsupported"),
                        )))
                    }
                    other => panic!("unexpected {other:?}"),
                },
                other => panic!("unexpected {other:?}"),
            },
        );
        assert!(hw_admin.passed, "{hw_admin:?}");
        assert_eq!(amd_writes, 1);
        assert_eq!(hw_admin.steps.len(), 5);
        assert_eq!(hw_admin.steps[4].outcome, StepOutcome::Passed);
        assert_eq!(hw_admin.steps[4].reason, "physical_write_rejected");
        assert_privacy_clean(&hw_admin, &[]);

        // 2. Sim Admin reports Unsupported("simulated_amd_write_enabled") with 0 writes.
        let mut sim_writes = 0_u32;
        let sim_admin = drive(
            AcceptRunner::start(AcceptConfig::new(
                AcceptWorkflow::Readonly,
                AcceptanceMode::Sim,
                Some(AMD_SIM.parse().unwrap()),
                false,
            )),
            |call, _, now| match call {
                AcceptNextCall::Legacy {
                    method: "whoami", ..
                } => AcceptReply::Legacy(Ok(json!({
                    "sim_mode": true,
                    "can_write": true,
                    "effective_role": "administrator"
                }))),
                AcceptNextCall::Gpu { request, .. } => match request {
                    GpuRequest::Inventory => AcceptReply::Gpu(Ok(GpuResponse::Observations(
                        amd_observations(true, 4, false),
                        *now,
                    ))),
                    GpuRequest::Observation(_) => AcceptReply::Gpu(Ok(GpuResponse::Observations(
                        amd_observations(true, 4, true),
                        *now,
                    ))),
                    GpuRequest::AmdTuningRead(_) => AcceptReply::Gpu(Ok(GpuResponse::AmdTuning(
                        Box::new(sample_amd_tuning(true, 4)),
                    ))),
                    GpuRequest::AmdTuningWrite(_) => {
                        sim_writes += 1;
                        panic!("sim AMD readonly must never send amd.tuning.write");
                    }
                    other => panic!("unexpected {other:?}"),
                },
                other => panic!("unexpected {other:?}"),
            },
        );
        assert!(!sim_admin.passed);
        assert_eq!(sim_writes, 0);
        assert_eq!(sim_admin.steps[4].outcome, StepOutcome::Unsupported);
        assert_eq!(sim_admin.steps[4].reason, "simulated_amd_write_enabled");
        assert_privacy_clean(&sim_admin, &[]);

        // 3. Monitor and --readonly both report Unsupported("client_readonly_write_guard") with 0 writes.
        for (can_write, role, client_readonly) in
            [(false, "monitor", false), (true, "administrator", true)]
        {
            let mut writes = 0_u32;
            let ro = drive(
                AcceptRunner::start(AcceptConfig::new(
                    AcceptWorkflow::Readonly,
                    AcceptanceMode::Hardware,
                    Some(AMD_HW.parse().unwrap()),
                    client_readonly,
                )),
                |call, _, now| match call {
                    AcceptNextCall::Legacy {
                        method: "whoami", ..
                    } => AcceptReply::Legacy(Ok(json!({
                        "sim_mode": false,
                        "can_write": can_write,
                        "effective_role": role
                    }))),
                    AcceptNextCall::Gpu { request, .. } => match request {
                        GpuRequest::Inventory => AcceptReply::Gpu(Ok(GpuResponse::Observations(
                            amd_observations(false, 4, false),
                            *now,
                        ))),
                        GpuRequest::Observation(_) => AcceptReply::Gpu(Ok(
                            GpuResponse::Observations(amd_observations(false, 4, true), *now),
                        )),
                        GpuRequest::AmdTuningRead(_) => AcceptReply::Gpu(Ok(
                            GpuResponse::AmdTuning(Box::new(sample_amd_tuning(false, 4))),
                        )),
                        GpuRequest::AmdTuningWrite(_) => {
                            writes += 1;
                            panic!("readonly/monitor must preserve client write guard");
                        }
                        other => panic!("unexpected {other:?}"),
                    },
                    other => panic!("unexpected {other:?}"),
                },
            );
            assert!(!ro.passed);
            assert_eq!(writes, 0);
            assert_eq!(ro.steps[4].outcome, StepOutcome::Unsupported);
            assert_eq!(ro.steps[4].reason, "client_readonly_write_guard");
            assert_privacy_clean(&ro, &[]);
        }
    }

    fn completed_stress(
        run_id: u64,
        plan: &StressPlan,
        sim: bool,
        swap_units: bool,
    ) -> StressStatus {
        let mut status = StressStatus::new(run_id, plan, sim);
        status.completed_work = plan.expected_min_work;
        status.termination_reason = Some(TerminationReason::Completed);
        if sim {
            status.backend = Some(ComputeBackend::Simulator);
            return status;
        }
        status.backend = Some(ComputeBackend::VulkanHardware);
        let bytes = plan.workload.bytes_for_work(status.completed_work).unwrap();
        let time_basis = match (plan.workload, swap_units) {
            (StressWorkload::Vram, false) | (StressWorkload::Interconnect, true) => {
                BandwidthTimeBasis::DeviceTimestamp
            }
            (StressWorkload::Interconnect, false) | (StressWorkload::Vram, true) => {
                BandwidthTimeBasis::HostRoundTrip
            }
        };
        let sample = BandwidthSample {
            bytes,
            elapsed_ns: 1_000_000,
            time_basis,
        };
        if swap_units {
            status.measurement = Some(sample);
            match plan.workload {
                StressWorkload::Vram => status.interconnect_gb_s = Some(12.5),
                StressWorkload::Interconnect => status.vram_gib_s = Some(12.5),
            }
        } else {
            let rate = sample.rate(plan.workload).unwrap();
            status.measurement = Some(sample);
            match plan.workload {
                StressWorkload::Vram => status.vram_gib_s = Some(rate),
                StressWorkload::Interconnect => status.interconnect_gb_s = Some(rate),
            }
        }
        status
    }

    #[test]
    fn amd_v04_seven_steps_pass_and_reject_unit_mismatch_and_support_cancel() {
        // 1. Happy 7-step hardware AMD run.
        let mut next_run = 10_u64;
        let mut active_plans: BTreeMap<u64, StressPlan> = BTreeMap::new();
        let pass = drive(
            AcceptRunner::start(AcceptConfig::new(
                AcceptWorkflow::AmdV04,
                AcceptanceMode::Hardware,
                Some(AMD_HW.parse().unwrap()),
                false,
            )),
            |call, _, now| match call {
                AcceptNextCall::Legacy {
                    method: "whoami", ..
                } => AcceptReply::Legacy(Ok(json!({
                    "sim_mode": false,
                    "can_write": true,
                    "effective_role": "administrator"
                }))),
                AcceptNextCall::Gpu { request, .. } => match request {
                    GpuRequest::Inventory => AcceptReply::Gpu(Ok(GpuResponse::Observations(
                        amd_observations(false, 4, false),
                        *now,
                    ))),
                    GpuRequest::Observation(_) => AcceptReply::Gpu(Ok(GpuResponse::Observations(
                        amd_observations(false, 4, true),
                        *now,
                    ))),
                    GpuRequest::AmdTuningRead(_) => AcceptReply::Gpu(Ok(GpuResponse::AmdTuning(
                        Box::new(sample_amd_tuning(false, 4)),
                    ))),
                    GpuRequest::AmdTuningWrite(_) => {
                        AcceptReply::Gpu(Err(RpcError::new(-32004, "unsupported")))
                    }
                    GpuRequest::Start(plan) => {
                        assert_eq!(plan.expected_min_work, DEFAULT_STRESS_WORK);
                        let id = next_run;
                        next_run += 1;
                        active_plans.insert(id, plan.clone());
                        let mut running = StressStatus::new(id, plan, false);
                        running.backend = Some(ComputeBackend::VulkanHardware);
                        AcceptReply::Gpu(Ok(GpuResponse::Stress(running)))
                    }
                    GpuRequest::Status(lookup) => {
                        let plan = &active_plans[&lookup.run_id];
                        AcceptReply::Gpu(Ok(GpuResponse::Stress(completed_stress(
                            lookup.run_id,
                            plan,
                            false,
                            false,
                        ))))
                    }
                    other => panic!("unexpected {other:?}"),
                },
                AcceptNextCall::Wait(at) => {
                    *now = *at;
                    AcceptReply::TimerElapsed
                }
                other => panic!("unexpected {other:?}"),
            },
        );
        assert!(pass.passed, "{pass:?}");
        assert_eq!(pass.profile, Some(AcceptanceProfile::AmdV04));
        assert_eq!(pass.steps.len(), 7);
        assert_eq!(pass.steps[5].reason, "vram_workload_verified");
        assert_eq!(pass.steps[6].reason, "interconnect_workload_verified");
        assert_privacy_clean(&pass, &[]);

        // 2. Unit mismatch (cross-workload interconnect_gb_s / host_round_trip on VRAM) rejected.
        let mut plan_map: BTreeMap<u64, StressPlan> = BTreeMap::new();
        let mismatch = drive(
            AcceptRunner::start(AcceptConfig::new(
                AcceptWorkflow::AmdV04,
                AcceptanceMode::Hardware,
                Some(AMD_HW.parse().unwrap()),
                false,
            )),
            |call, _, now| match call {
                AcceptNextCall::Legacy {
                    method: "whoami", ..
                } => AcceptReply::Legacy(Ok(json!({
                    "sim_mode": false,
                    "can_write": true,
                    "effective_role": "administrator"
                }))),
                AcceptNextCall::Gpu { request, .. } => match request {
                    GpuRequest::Inventory => AcceptReply::Gpu(Ok(GpuResponse::Observations(
                        amd_observations(false, 4, false),
                        *now,
                    ))),
                    GpuRequest::Observation(_) => AcceptReply::Gpu(Ok(GpuResponse::Observations(
                        amd_observations(false, 4, true),
                        *now,
                    ))),
                    GpuRequest::AmdTuningRead(_) => AcceptReply::Gpu(Ok(GpuResponse::AmdTuning(
                        Box::new(sample_amd_tuning(false, 4)),
                    ))),
                    GpuRequest::AmdTuningWrite(_) => {
                        AcceptReply::Gpu(Err(RpcError::new(-32004, "unsupported")))
                    }
                    GpuRequest::Start(plan) => {
                        plan_map.insert(99, plan.clone());
                        let mut running = StressStatus::new(99, plan, false);
                        running.backend = Some(ComputeBackend::VulkanHardware);
                        AcceptReply::Gpu(Ok(GpuResponse::Stress(running)))
                    }
                    GpuRequest::Status(lookup) => {
                        let plan = &plan_map[&lookup.run_id];
                        AcceptReply::Gpu(Ok(GpuResponse::Stress(completed_stress(
                            lookup.run_id,
                            plan,
                            false,
                            true,
                        ))))
                    }
                    other => panic!("unexpected {other:?}"),
                },
                AcceptNextCall::Wait(at) => {
                    *now = *at;
                    AcceptReply::TimerElapsed
                }
                other => panic!("unexpected {other:?}"),
            },
        );
        assert!(!mismatch.passed);
        assert_eq!(mismatch.steps[5].outcome, StepOutcome::Failed);
        assert_eq!(mismatch.steps[5].reason, "bandwidth_unit_mismatch");
        assert_eq!(mismatch.steps[6].outcome, StepOutcome::Skipped);
        assert_privacy_clean(&mismatch, &[]);

        // 3. Cancel during StressWait immediately emits GpuRequest::Cancel!
        let mut cancel_sent = false;
        let mut runner = AcceptRunner::start(AcceptConfig::new(
            AcceptWorkflow::AmdV04,
            AcceptanceMode::Hardware,
            Some(AMD_HW.parse().unwrap()),
            false,
        ));
        let mut now = Instant::now();
        while let Some(call) = runner.next_call().cloned() {
            let reply = match &call {
                AcceptNextCall::Legacy {
                    method: "whoami", ..
                } => AcceptReply::Legacy(Ok(json!({
                    "sim_mode": false,
                    "can_write": true,
                    "effective_role": "administrator"
                }))),
                AcceptNextCall::Gpu { request, .. } => match request {
                    GpuRequest::Inventory => AcceptReply::Gpu(Ok(GpuResponse::Observations(
                        amd_observations(false, 4, false),
                        now,
                    ))),
                    GpuRequest::Observation(_) => AcceptReply::Gpu(Ok(GpuResponse::Observations(
                        amd_observations(false, 4, true),
                        now,
                    ))),
                    GpuRequest::AmdTuningRead(_) => AcceptReply::Gpu(Ok(GpuResponse::AmdTuning(
                        Box::new(sample_amd_tuning(false, 4)),
                    ))),
                    GpuRequest::AmdTuningWrite(_) => {
                        AcceptReply::Gpu(Err(RpcError::new(-32004, "unsupported")))
                    }
                    GpuRequest::Start(plan) => {
                        let mut running = StressStatus::new(42, plan, false);
                        running.backend = Some(ComputeBackend::VulkanHardware);
                        AcceptReply::Gpu(Ok(GpuResponse::Stress(running)))
                    }
                    GpuRequest::Cancel(lookup) => {
                        assert_eq!(lookup.run_id, 42);
                        cancel_sent = true;
                        AcceptReply::Gpu(Err(RpcError::new(-32013, "cancelled")))
                    }
                    other => panic!("unexpected {other:?}"),
                },
                AcceptNextCall::Wait(_) => {
                    runner.request_cancel();
                    assert!(matches!(
                        runner.next_call(),
                        Some(AcceptNextCall::Gpu {
                            request: GpuRequest::Cancel(lookup),
                            ..
                        }) if lookup.run_id == 42
                    ));
                    continue;
                }
                other => panic!("unexpected {other:?}"),
            };
            runner.on_reply(reply, now);
            now += Duration::from_millis(1);
        }
        let cancelled = runner.into_report();
        assert!(cancel_sent);
        assert!(!cancelled.passed);
        assert_eq!(cancelled.steps[5].outcome, StepOutcome::Failed);
        assert_eq!(cancelled.steps[5].reason, "stress_cancelled");
        assert_eq!(cancelled.steps[6].outcome, StepOutcome::Skipped);
        assert_privacy_clean(&cancelled, &[]);
    }

    #[test]
    fn nvidia_full_sim_six_steps_checks_peers_rollback_external_fan_and_cleanup() {
        let primary_caps = sample_nv_caps(NV_PRIMARY, NV_UUID, Some(1000), true, -200);
        let peer_caps = sample_nv_caps(NV_PEER, NV_PEER_UUID, Some(1000), true, -200);
        let mut clock_ns = 9_000_000_u64;
        let mut deadline = 0_u64;
        let mut power = ORIGINAL_MW;
        let mut fan: Option<u8> = None;
        let mut tx: Option<String> = None;
        let mut peer_status_checks = 0_u32;
        let mut injections = 0_u32;

        let report = drive(
            AcceptRunner::start(AcceptConfig::new(
                AcceptWorkflow::NvidiaFull,
                AcceptanceMode::Sim,
                None,
                false,
            )),
            |call, _, now| match call {
                AcceptNextCall::Legacy {
                    select_device,
                    method,
                    params,
                    ..
                } => match *method {
                    "whoami" => AcceptReply::Legacy(Ok(json!({
                        "sim_mode": true,
                        "can_write": true,
                        "effective_role": "administrator"
                    }))),
                    "probe-caps" => AcceptReply::Legacy(Ok(json!({
                        "mode": "sim",
                        "devices": [peer_caps, primary_caps]
                    }))),
                    "status" => {
                        if params.get("device").is_none_or(Value::is_null) {
                            assert!(select_device.is_none());
                            peer_status_checks += 1;
                            AcceptReply::Legacy(Ok(json!({
                                "mode": "sim",
                                "sleeping": false,
                                "devices": [
                                    {
                                        "identity": peer_caps.identity,
                                        "settings": [{"kind": "power_limit", "mw": ORIGINAL_MW}],
                                        "pending_transaction": null,
                                        "maintenance": false,
                                        "diagnostics": []
                                    },
                                    {
                                        "identity": primary_caps.identity,
                                        "settings": [
                                            {"kind": "power_limit", "mw": power},
                                            {"kind": "fan", "index": 1, "percent": fan}
                                        ],
                                        "pending_transaction": tx,
                                        "maintenance": false,
                                        "diagnostics": []
                                    }
                                ],
                                "telemetry": {"bus_epoch": 1, "frame_seq": 1, "published_at_mono_ns": clock_ns, "samples": []}
                            })))
                        } else {
                            assert_eq!(params["device"], NV_PRIMARY);
                            AcceptReply::Legacy(Ok(json!({
                                "mode": "sim",
                                "sleeping": false,
                                "devices": [{
                                    "identity": primary_caps.identity,
                                    "settings": [
                                        {"kind": "power_limit", "mw": power},
                                        {"kind": "fan", "index": 1, "percent": fan}
                                    ],
                                    "pending_transaction": tx,
                                    "maintenance": false,
                                    "diagnostics": []
                                }],
                                "telemetry": {"bus_epoch": 1, "frame_seq": 2, "published_at_mono_ns": clock_ns, "samples": []}
                            })))
                        }
                    }
                    "bootguard-status" => AcceptReply::Legacy(Ok(json!({
                        "device": NV_PRIMARY,
                        "startup_profile": null,
                        "maintenance": false,
                        "pending_transaction": null,
                        "inhibited": false
                    }))),
                    "safeguard-detail" => AcceptReply::Legacy(Ok(json!({
                        "device": NV_PRIMARY,
                        "connectors": [],
                        "device_min_mw": 100_000,
                        "default_mw": 180_000,
                        "protection_ceiling_mw": null,
                        "acknowledged": false,
                        "events": []
                    }))),
                    "watchdog-status" => {
                        assert_eq!(params["device"], NV_PRIMARY);
                        let active = tx.is_some();
                        AcceptReply::Legacy(Ok(json!({
                            "device": NV_PRIMARY,
                            "observed_mono_ns": clock_ns,
                            "transaction": tx,
                            "phase": active.then_some("pending"),
                            "deadline_mono_ns": active.then_some(deadline),
                            "remaining_ms": active.then_some(deadline.saturating_sub(clock_ns).div_ceil(1_000_000))
                        })))
                    }
                    "scan-status" => {
                        assert_eq!(params["device"], NV_PRIMARY);
                        AcceptReply::Legacy(Ok(json!({
                            "device": NV_PRIMARY,
                            "job_id": null,
                            "phase": "idle",
                            "limits": isg_protocol::ScanLimits::default(),
                            "anchor": null,
                            "voltage_mv": null,
                            "frequency_mhz": null,
                            "quantum_mhz": null,
                            "anchors": [],
                            "confidence_pct": null,
                            "restored": false,
                            "reason": null,
                            "curve": null
                        })))
                    }
                    "apply" => {
                        let new_tx = params["transaction"].as_str().unwrap().to_owned();
                        tx = Some(new_tx.clone());
                        deadline = clock_ns + 15_000_000_000;
                        power = ORIGINAL_MW - 1_000;
                        AcceptReply::Legacy(Ok(json!({
                            "transaction": new_tx,
                            "bdf": NV_PRIMARY,
                            "outcome": "applied",
                            "restored": 0,
                            "required": 1,
                            "pending_confirmation": true,
                            "steps": [{
                                "requested": params["settings"][0],
                                "before": {"kind": "power_limit", "mw": ORIGINAL_MW},
                                "readback": params["settings"][0],
                                "restored": false,
                                "attempted": true,
                                "detail": "private-secret-host"
                            }]
                        })))
                    }
                    "sim-inject" => {
                        injections += 1;
                        let fault: SimFault =
                            serde_json::from_value(params["fault"].clone()).unwrap();
                        match fault {
                            SimFault::Advance { ms } => {
                                clock_ns += ms * 1_000_000;
                                if clock_ns >= deadline {
                                    tx = None;
                                    power = ORIGINAL_MW;
                                }
                            }
                            SimFault::ExternalWrite {
                                setting: Setting::Fan { index: 1, percent },
                            } => fan = percent,
                            other => panic!("unexpected fault {other:?}"),
                        }
                        AcceptReply::Legacy(Ok(json!({"injected": true})))
                    }
                    "fan" if params["op"] == "status" => AcceptReply::Legacy(Ok(json!({
                        "device": NV_PRIMARY,
                        "settings": [{"kind": "fan", "index": 1, "percent": fan}],
                        "active": [],
                        "saved": [],
                        "owners": []
                    }))),
                    "fan" if params["op"] == "auto" => {
                        assert_eq!(fan, Some(77));
                        AcceptReply::Legacy(Err(RpcError::new(
                            -32009,
                            "fan is under external manual control",
                        )))
                    }
                    other => panic!("unexpected legacy method {other}"),
                },
                AcceptNextCall::Wait(at) => {
                    *now = *at;
                    AcceptReply::TimerElapsed
                }
                AcceptNextCall::Gpu { .. } => panic!("unexpected v0.4 call in NvidiaFull"),
            },
        );
        assert!(report.passed, "{report:?}");
        assert!(report.profile.is_none());
        assert_eq!(report.reversible_trial_secs, 15);
        assert_eq!(report.steps.len(), 6);
        assert_eq!(power, ORIGINAL_MW);
        assert_eq!(fan, None);
        assert_eq!(injections, 4);
        assert!(peer_status_checks >= 3);
        let serialized = serde_json::to_value(&report).unwrap();
        assert!(serialized.get("profile").is_none());
        assert_privacy_clean(&report, &[]);
    }

    #[test]
    fn nvidia_full_downward_ladder_and_quantized_readback_work_on_hardware() {
        // 1. Power ladder: step_mw=None tries -1W (Restored) then -5W (Applied) -> passes!
        let caps = sample_nv_caps(NV_PRIMARY, NV_UUID, None, true, -200);
        let mut clock_ns = 10_000_000_u64;
        let mut deadline = 0_u64;
        let mut power = 180_000_u32;
        let mut tx: Option<String> = None;
        let mut requested = Vec::new();
        let report = drive(
            AcceptRunner::start(AcceptConfig::new(
                AcceptWorkflow::NvidiaFull,
                AcceptanceMode::Hardware,
                Some(NV_PRIMARY.parse().unwrap()),
                false,
            )),
            |call, _, now| match call {
                AcceptNextCall::Legacy { method, params, .. } => match *method {
                    "whoami" => AcceptReply::Legacy(Ok(json!({
                        "sim_mode": false,
                        "can_write": true,
                        "effective_role": "administrator"
                    }))),
                    "probe-caps" => {
                        AcceptReply::Legacy(Ok(json!({"mode": "nvml", "devices": [caps]})))
                    }
                    "status" => AcceptReply::Legacy(Ok(json!({
                        "mode": "nvml",
                        "sleeping": false,
                        "devices": [{
                            "identity": caps.identity,
                            "settings": [
                                {"kind": "power_limit", "mw": power},
                                {"kind": "fan", "index": 1, "percent": 77}
                            ],
                            "pending_transaction": tx,
                            "maintenance": false,
                            "diagnostics": []
                        }],
                        "telemetry": {"bus_epoch": 1, "frame_seq": 1, "published_at_mono_ns": clock_ns, "samples": []}
                    }))),
                    "bootguard-status" => AcceptReply::Legacy(Ok(json!({
                        "device": NV_PRIMARY,
                        "startup_profile": null,
                        "maintenance": false,
                        "pending_transaction": null,
                        "inhibited": false
                    }))),
                    "safeguard-detail" => AcceptReply::Legacy(Ok(json!({
                        "device": NV_PRIMARY,
                        "connectors": [],
                        "device_min_mw": 100_000,
                        "default_mw": 180_000,
                        "protection_ceiling_mw": null,
                        "acknowledged": false,
                        "events": []
                    }))),
                    "watchdog-status" => {
                        if tx.is_some() {
                            clock_ns += 5_000_000_000;
                            if clock_ns >= deadline {
                                power = 180_000;
                                tx = None;
                            }
                        }
                        let active = tx.is_some();
                        AcceptReply::Legacy(Ok(json!({
                            "device": NV_PRIMARY,
                            "observed_mono_ns": clock_ns,
                            "transaction": tx,
                            "phase": active.then_some("pending"),
                            "deadline_mono_ns": active.then_some(deadline),
                            "remaining_ms": active.then_some(deadline.saturating_sub(clock_ns).div_ceil(1_000_000))
                        })))
                    }
                    "scan-status" => AcceptReply::Legacy(Ok(json!({
                        "device": NV_PRIMARY,
                        "job_id": null,
                        "phase": "idle",
                        "limits": isg_protocol::ScanLimits::default(),
                        "anchor": null,
                        "voltage_mv": null,
                        "frequency_mhz": null,
                        "quantum_mhz": null,
                        "anchors": [],
                        "confidence_pct": null,
                        "restored": false,
                        "reason": null,
                        "curve": null
                    }))),
                    "apply" => {
                        let req: Setting =
                            serde_json::from_value(params["settings"][0].clone()).unwrap();
                        requested.push(req.clone());
                        let new_tx = params["transaction"].as_str().unwrap().to_owned();
                        match req {
                            Setting::PowerLimit { mw: 179_000 } => AcceptReply::Legacy(Ok(json!({
                                "transaction": new_tx,
                                "bdf": NV_PRIMARY,
                                "outcome": "restored",
                                "restored": 1,
                                "required": 1,
                                "pending_confirmation": false,
                                "steps": [{
                                    "requested": params["settings"][0],
                                    "before": {"kind": "power_limit", "mw": 180_000},
                                    "readback": {"kind": "power_limit", "mw": 180_000},
                                    "restored": true,
                                    "attempted": true,
                                    "detail": "quantized"
                                }]
                            }))),
                            Setting::PowerLimit { mw: 175_000 } => {
                                tx = Some(new_tx.clone());
                                deadline = clock_ns + 15_000_000_000;
                                power = 175_000;
                                AcceptReply::Legacy(Ok(json!({
                                    "transaction": new_tx,
                                    "bdf": NV_PRIMARY,
                                    "outcome": "applied",
                                    "restored": 0,
                                    "required": 1,
                                    "pending_confirmation": true,
                                    "steps": [{
                                        "requested": params["settings"][0],
                                        "before": {"kind": "power_limit", "mw": 180_000},
                                        "readback": params["settings"][0],
                                        "restored": false,
                                        "attempted": true,
                                        "detail": "applied"
                                    }]
                                })))
                            }
                            other => panic!("unexpected setting {other:?}"),
                        }
                    }
                    "fan" if params["op"] == "status" => AcceptReply::Legacy(Ok(json!({
                        "device": NV_PRIMARY,
                        "settings": [{"kind": "fan", "index": 1, "percent": 77}],
                        "active": [],
                        "saved": [],
                        "owners": []
                    }))),
                    "fan" if params["op"] == "auto" => AcceptReply::Legacy(Err(RpcError::new(
                        -32009,
                        "fan is under external manual control",
                    ))),
                    other => panic!("unexpected {other}"),
                },
                AcceptNextCall::Wait(at) => {
                    *now = *at;
                    AcceptReply::TimerElapsed
                }
                AcceptNextCall::Gpu { .. } => panic!("unexpected v0.4 call"),
            },
        );
        assert!(report.passed, "{report:?}");
        assert_eq!(
            requested,
            vec![
                Setting::PowerLimit { mw: 179_000 },
                Setting::PowerLimit { mw: 175_000 },
            ]
        );
        assert_privacy_clean(&report, &[]);

        // 2. Clock offset tight headroom falls back from [15, 30] to [1] MHz.
        let tight_caps = sample_nv_caps(NV_PRIMARY, NV_UUID, None, false, -10);
        let mut settings = BTreeMap::new();
        settings.insert(
            Field::ClockOffset {
                domain: ClockDomain::Graphics,
                pstate: 0,
            },
            Setting::ClockOffset {
                domain: ClockDomain::Graphics,
                pstate: 0,
                mhz: 0,
            },
        );
        let list = candidates(&tight_caps, &settings).unwrap();
        assert_eq!(
            list,
            vec![(
                Setting::ClockOffset {
                    domain: ClockDomain::Graphics,
                    pstate: 0,
                    mhz: 0
                },
                Setting::ClockOffset {
                    domain: ClockDomain::Graphics,
                    pstate: 0,
                    mhz: -1
                }
            )]
        );
    }

    #[test]
    fn amd_v04_tuning_read_unsupported_and_rpc_decode_unit_mismatch_and_timeout() {
        // 1. amd.tuning.read -32004 marks step 3 Unsupported and continues steps 4, 5, 6 without false pass.
        let mut next_run = 70_u64;
        let mut plans: BTreeMap<u64, StressPlan> = BTreeMap::new();
        let report = drive(
            AcceptRunner::start(AcceptConfig::new(
                AcceptWorkflow::AmdV04,
                AcceptanceMode::Hardware,
                Some(AMD_HW.parse().unwrap()),
                false,
            )),
            |call, _, now| match call {
                AcceptNextCall::Legacy {
                    method: "whoami", ..
                } => AcceptReply::Legacy(Ok(json!({
                    "sim_mode": false,
                    "can_write": true,
                    "effective_role": "administrator"
                }))),
                AcceptNextCall::Gpu { request, .. } => match request {
                    GpuRequest::Inventory => AcceptReply::Gpu(Ok(GpuResponse::Observations(
                        amd_observations(false, 4, false),
                        *now,
                    ))),
                    GpuRequest::Observation(_) => AcceptReply::Gpu(Ok(GpuResponse::Observations(
                        amd_observations(false, 4, true),
                        *now,
                    ))),
                    GpuRequest::AmdTuningRead(_) => {
                        AcceptReply::Gpu(Err(RpcError::new(-32004, "overdrive unavailable")))
                    }
                    GpuRequest::AmdTuningWrite(_) => {
                        AcceptReply::Gpu(Err(RpcError::new(-32004, "physical write disabled")))
                    }
                    GpuRequest::Start(plan) => {
                        let id = next_run;
                        next_run += 1;
                        plans.insert(id, plan.clone());
                        let mut running = StressStatus::new(id, plan, false);
                        running.backend = Some(ComputeBackend::VulkanHardware);
                        AcceptReply::Gpu(Ok(GpuResponse::Stress(running)))
                    }
                    GpuRequest::Status(lookup) => {
                        let plan = &plans[&lookup.run_id];
                        AcceptReply::Gpu(Ok(GpuResponse::Stress(completed_stress(
                            lookup.run_id,
                            plan,
                            false,
                            false,
                        ))))
                    }
                    other => panic!("unexpected {other:?}"),
                },
                AcceptNextCall::Wait(at) => {
                    *now = *at;
                    AcceptReply::TimerElapsed
                }
                other => panic!("unexpected {other:?}"),
            },
        );
        assert!(!report.passed);
        assert_eq!(report.steps[3].outcome, StepOutcome::Unsupported);
        assert_eq!(report.steps[3].reason, "amd_tuning_read_unsupported");
        assert_eq!(report.steps[4].outcome, StepOutcome::Passed);
        assert_eq!(report.steps[5].outcome, StepOutcome::Passed);
        assert_eq!(report.steps[6].outcome, StepOutcome::Passed);
        assert_privacy_clean(&report, &[]);

        // 2. Wire-level GpuRoute::decode -32603 bandwidth mismatch error maps to bandwidth_unit_mismatch.
        let decode_mismatch = drive(
            AcceptRunner::start(AcceptConfig::new(
                AcceptWorkflow::AmdV04,
                AcceptanceMode::Hardware,
                Some(AMD_HW.parse().unwrap()),
                false,
            )),
            |call, _, now| match call {
                AcceptNextCall::Legacy {
                    method: "whoami", ..
                } => AcceptReply::Legacy(Ok(json!({
                    "sim_mode": false,
                    "can_write": true,
                    "effective_role": "administrator"
                }))),
                AcceptNextCall::Gpu { request, .. } => match request {
                    GpuRequest::Inventory => AcceptReply::Gpu(Ok(GpuResponse::Observations(
                        amd_observations(false, 4, false),
                        *now,
                    ))),
                    GpuRequest::Observation(_) => AcceptReply::Gpu(Ok(GpuResponse::Observations(
                        amd_observations(false, 4, true),
                        *now,
                    ))),
                    GpuRequest::AmdTuningRead(_) => AcceptReply::Gpu(Ok(GpuResponse::AmdTuning(
                        Box::new(sample_amd_tuning(false, 4)),
                    ))),
                    GpuRequest::AmdTuningWrite(_) => {
                        AcceptReply::Gpu(Err(RpcError::new(-32004, "unsupported")))
                    }
                    GpuRequest::Start(plan) => {
                        let mut running = StressStatus::new(88, plan, false);
                        running.backend = Some(ComputeBackend::VulkanHardware);
                        AcceptReply::Gpu(Ok(GpuResponse::Stress(running)))
                    }
                    GpuRequest::Status(_) => AcceptReply::Gpu(Err(RpcError::new(
                        -32603,
                        "stress bandwidth disagrees with measurement or workload",
                    ))),
                    other => panic!("unexpected {other:?}"),
                },
                AcceptNextCall::Wait(at) => {
                    *now = *at;
                    AcceptReply::TimerElapsed
                }
                other => panic!("unexpected {other:?}"),
            },
        );
        assert!(!decode_mismatch.passed);
        assert_eq!(decode_mismatch.steps[5].outcome, StepOutcome::Failed);
        assert_eq!(decode_mismatch.steps[5].reason, "bandwidth_unit_mismatch");
        assert_eq!(decode_mismatch.steps[6].outcome, StepOutcome::Skipped);
        assert_privacy_clean(&decode_mismatch, &[]);
    }

    #[test]
    fn nvidia_full_quantized_readback_and_rollback_after_step3_failure() {
        let caps = sample_nv_caps(NV_PRIMARY, NV_UUID, Some(5_000), true, -200);
        // Quantized readback within half step (236_000 for 235_000 with step 5_000) succeeds;
        // hardware with no external fan finishes step 4 Passed and step 5 Unsupported.
        let mut clock_ns = 10_000_000_u64;
        let mut deadline = 0_u64;
        let mut power = 180_000_u32;
        let mut tx: Option<String> = None;
        let report = drive(
            AcceptRunner::start(AcceptConfig::new(
                AcceptWorkflow::NvidiaFull,
                AcceptanceMode::Hardware,
                Some(NV_PRIMARY.parse().unwrap()),
                false,
            )),
            |call, _, now| match call {
                AcceptNextCall::Legacy { method, params, .. } => match *method {
                    "whoami" => AcceptReply::Legacy(Ok(json!({
                        "sim_mode": false,
                        "can_write": true,
                        "effective_role": "administrator"
                    }))),
                    "probe-caps" => {
                        AcceptReply::Legacy(Ok(json!({"mode": "nvml", "devices": [caps]})))
                    }
                    "status" => AcceptReply::Legacy(Ok(json!({
                        "mode": "nvml",
                        "sleeping": false,
                        "devices": [{
                            "identity": caps.identity,
                            "settings": [
                                {"kind": "power_limit", "mw": power},
                                {"kind": "fan", "index": 1, "percent": null}
                            ],
                            "pending_transaction": tx,
                            "maintenance": false,
                            "diagnostics": []
                        }],
                        "telemetry": {"bus_epoch": 1, "frame_seq": 1, "published_at_mono_ns": clock_ns, "samples": []}
                    }))),
                    "bootguard-status" => AcceptReply::Legacy(Ok(json!({
                        "device": NV_PRIMARY,
                        "startup_profile": null,
                        "maintenance": false,
                        "pending_transaction": null,
                        "inhibited": false
                    }))),
                    "safeguard-detail" => AcceptReply::Legacy(Ok(json!({
                        "device": NV_PRIMARY,
                        "connectors": [],
                        "device_min_mw": 100_000,
                        "default_mw": 180_000,
                        "protection_ceiling_mw": null,
                        "acknowledged": false,
                        "events": []
                    }))),
                    "watchdog-status" => {
                        if tx.is_some() {
                            clock_ns += 5_000_000_000;
                            if clock_ns >= deadline {
                                power = 180_000;
                                tx = None;
                            }
                        }
                        let active = tx.is_some();
                        AcceptReply::Legacy(Ok(json!({
                            "device": NV_PRIMARY,
                            "observed_mono_ns": clock_ns,
                            "transaction": tx,
                            "phase": active.then_some("pending"),
                            "deadline_mono_ns": active.then_some(deadline),
                            "remaining_ms": active.then_some(deadline.saturating_sub(clock_ns).div_ceil(1_000_000))
                        })))
                    }
                    "scan-status" => AcceptReply::Legacy(Ok(json!({
                        "device": NV_PRIMARY,
                        "job_id": null,
                        "phase": "idle",
                        "limits": isg_protocol::ScanLimits::default(),
                        "anchor": null,
                        "voltage_mv": null,
                        "frequency_mhz": null,
                        "quantum_mhz": null,
                        "anchors": [],
                        "confidence_pct": null,
                        "restored": false,
                        "reason": null,
                        "curve": null
                    }))),
                    "apply" => {
                        let new_tx = params["transaction"].as_str().unwrap().to_owned();
                        tx = Some(new_tx.clone());
                        deadline = clock_ns + 15_000_000_000;
                        // Requested 175_000, quantized readback 176_000 (diff 1_000 <= 5_000/2).
                        power = 176_000;
                        AcceptReply::Legacy(Ok(json!({
                            "transaction": new_tx,
                            "bdf": NV_PRIMARY,
                            "outcome": "applied",
                            "restored": 0,
                            "required": 1,
                            "pending_confirmation": true,
                            "steps": [{
                                "requested": params["settings"][0],
                                "before": {"kind": "power_limit", "mw": 180_000},
                                "readback": {"kind": "power_limit", "mw": 176_000},
                                "restored": false,
                                "attempted": true,
                                "detail": "quantized"
                            }]
                        })))
                    }
                    "fan" if params["op"] == "status" => AcceptReply::Legacy(Ok(json!({
                        "device": NV_PRIMARY,
                        "settings": [{"kind": "fan", "index": 1, "percent": null}],
                        "active": [],
                        "saved": [],
                        "owners": []
                    }))),
                    other => panic!("unexpected {other}"),
                },
                AcceptNextCall::Wait(at) => {
                    *now = *at;
                    AcceptReply::TimerElapsed
                }
                AcceptNextCall::Gpu { .. } => panic!("unexpected v0.4 call"),
            },
        );
        assert!(!report.passed);
        assert_eq!(report.steps[3].outcome, StepOutcome::Passed);
        assert_eq!(report.steps[4].outcome, StepOutcome::Passed);
        assert_eq!(report.steps[5].outcome, StepOutcome::Unsupported);
        assert_eq!(report.steps[5].reason, "external_fan_not_observed");
        assert_privacy_clean(&report, &[]);
    }

    #[test]
    fn connection_loss_during_failed_watchdog_check_preserves_step3_failure() {
        let caps = sample_nv_caps(NV_PRIMARY, NV_UUID, Some(1_000), true, -200);
        let mut runner = AcceptRunner::start(AcceptConfig::new(
            AcceptWorkflow::NvidiaFull,
            AcceptanceMode::Hardware,
            Some(NV_PRIMARY.parse().unwrap()),
            false,
        ));
        let now = Instant::now();
        let mut saw_failed_watchdog_check = false;
        while let Some(call) = runner.next_call().cloned() {
            if runner.active_step_name() == Some("watchdog_rollback") {
                saw_failed_watchdog_check = true;
                runner.abort_connection_lost();
                break;
            }
            let reply = match &call {
                AcceptNextCall::Legacy { method, params, .. } => match *method {
                    "whoami" => AcceptReply::Legacy(Ok(json!({
                        "sim_mode": false,
                        "can_write": true,
                        "effective_role": "administrator"
                    }))),
                    "probe-caps" => {
                        AcceptReply::Legacy(Ok(json!({"mode": "nvml", "devices": [caps]})))
                    }
                    "status" => AcceptReply::Legacy(Ok(json!({
                        "mode": "nvml",
                        "sleeping": false,
                        "devices": [{
                            "identity": caps.identity,
                            "settings": [{"kind": "power_limit", "mw": ORIGINAL_MW}],
                            "pending_transaction": null,
                            "maintenance": false,
                            "diagnostics": []
                        }],
                        "telemetry": {"bus_epoch": 1, "frame_seq": 1, "published_at_mono_ns": 10_000_000, "samples": []}
                    }))),
                    "bootguard-status" => AcceptReply::Legacy(Ok(json!({
                        "device": NV_PRIMARY,
                        "startup_profile": null,
                        "maintenance": false,
                        "pending_transaction": null,
                        "inhibited": false
                    }))),
                    "safeguard-detail" => AcceptReply::Legacy(Ok(json!({
                        "device": NV_PRIMARY,
                        "connectors": [],
                        "device_min_mw": 100_000,
                        "default_mw": 180_000,
                        "protection_ceiling_mw": null,
                        "acknowledged": false,
                        "events": []
                    }))),
                    "watchdog-status" => AcceptReply::Legacy(Ok(json!({
                        "device": NV_PRIMARY,
                        "observed_mono_ns": 10_000_000,
                        "transaction": null,
                        "phase": null,
                        "deadline_mono_ns": null,
                        "remaining_ms": null
                    }))),
                    "scan-status" => AcceptReply::Legacy(Ok(json!({
                        "device": NV_PRIMARY,
                        "job_id": null,
                        "phase": "idle",
                        "limits": isg_protocol::ScanLimits::default(),
                        "anchor": null,
                        "voltage_mv": null,
                        "frequency_mhz": null,
                        "quantum_mhz": null,
                        "anchors": [],
                        "confidence_pct": null,
                        "restored": false,
                        "reason": null,
                        "curve": null
                    }))),
                    "apply" => {
                        // Return unchanged readback (== before) to fail step 3 and enter FailedWatchdogCheck.
                        let new_tx = params["transaction"].as_str().unwrap().to_owned();
                        AcceptReply::Legacy(Ok(json!({
                            "transaction": new_tx,
                            "bdf": NV_PRIMARY,
                            "outcome": "applied",
                            "restored": 0,
                            "required": 1,
                            "pending_confirmation": true,
                            "steps": [{
                                "requested": params["settings"][0],
                                "before": {"kind": "power_limit", "mw": ORIGINAL_MW},
                                "readback": {"kind": "power_limit", "mw": ORIGINAL_MW},
                                "restored": false,
                                "attempted": true,
                                "detail": "noop"
                            }]
                        })))
                    }
                    other => panic!("unexpected {other}"),
                },
                other => panic!("unexpected {other:?}"),
            };
            runner.on_reply(reply, now);
        }
        assert!(saw_failed_watchdog_check);
        let report = runner.into_report();
        assert!(!report.passed);
        assert_eq!(report.steps[3].outcome, StepOutcome::Failed);
        assert_eq!(report.steps[3].reason, "trial_readback_mismatch");
        assert_eq!(report.steps[4].outcome, StepOutcome::Failed);
        assert_eq!(report.steps[4].reason, "connection_unavailable");
        assert_privacy_clean(&report, &[]);
    }
}
