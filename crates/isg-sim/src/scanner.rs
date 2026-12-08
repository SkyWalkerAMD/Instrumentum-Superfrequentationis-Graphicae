//! Deterministic offline scanner fixtures. These inputs never call a GPU provider.
use isg_protocol::{ErrorKind, IsgError, IsgResult};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::BTreeMap;

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LibraryInput {
    pub base_index: usize,
    pub upper_lock_index: usize,
    pub voltage_mv: Vec<i32>,
    pub initial_offset_mhz: i32,
    pub readback_step_mhz: u32,
    pub pass_through_mhz: [i32; 4],
    #[serde(default)]
    pub initial_offsets_mhz: Option<Vec<i32>>,
    #[serde(default = "budget")]
    pub per_offset_ms: u64,
    #[serde(default = "probe_limit")]
    pub max_probe_requests: u32,
    #[serde(default)]
    pub faults: LibraryFaults,
    #[serde(default)]
    pub power_samples_mw: Vec<u32>,
    #[serde(default)]
    pub limit_counts: [u32; 5],
}
fn budget() -> u64 {
    5000
}
fn probe_limit() -> u32 {
    20000
}
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct LibraryFaults {
    pub stuck_readback: bool,
    pub read_failure_at: Option<u32>,
    pub load_faults: Vec<RoundFault>,
    pub restore_refused: bool,
    pub restore_readback_failure: bool,
    pub duplicate_start: bool,
}
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RoundFault {
    pub anchor: usize,
    pub round: u32,
    pub outcome: LoadOutcome,
}
#[derive(Debug, Clone, Copy, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LoadOutcome {
    Pass,
    Fail,
    Disconnected,
    InvalidResult,
    DriverTimeout,
    Cancel,
}
#[derive(Debug, Clone, Serialize)]
pub struct LibraryReport {
    pub status: String,
    pub phase: String,
    pub first_two_jump_requests_mhz: Vec<i32>,
    pub quantum_mhz: Option<i32>,
    pub anchor_indices: Vec<usize>,
    pub anchor_offsets_mhz: Vec<i32>,
    pub result_offsets_mhz: Vec<i32>,
    pub restored_initial_offsets: bool,
    pub restore_ack: bool,
    pub restore_readback_status: String,
    pub last_readable_offsets_mhz: Vec<i32>,
    pub load_rounds: u32,
    pub power_samples_mw: Vec<u32>,
    pub limiting_factors: Vec<String>,
    pub events: Vec<String>,
}
#[derive(Default)]
pub struct LibraryModel {
    active: bool,
    quantum: BTreeMap<String, ([i32; 2], i32)>,
}
impl LibraryModel {
    pub fn begin(&mut self) -> IsgResult<()> {
        if self.active {
            return Err(IsgError::new(ErrorKind::Conflict, "scanner already active"));
        }
        self.active = true;
        Ok(())
    }
    pub fn run(&mut self, device: &str, input: &LibraryInput) -> IsgResult<LibraryReport> {
        let lower = input
            .base_index
            .checked_add(2)
            .ok_or_else(|| IsgError::invalid("base index overflow"))?;
        if input.voltage_mv.len() > 65536
            || input.upper_lock_index >= input.voltage_mv.len()
            || lower >= input.upper_lock_index
            || !input.voltage_mv.windows(2).all(|w| w[0] < w[1])
            || input.per_offset_ms < 5000
            || input.readback_step_mhz == 0
            || input.readback_step_mhz > i32::MAX as u32
            || !(1..=1_000_000).contains(&input.max_probe_requests)
        {
            return Err(IsgError::invalid(
                "invalid scanner bounds, quantizer, request budget or per-offset duration",
            ));
        }
        let top_mv = i64::from(input.voltage_mv[input.upper_lock_index]) - 30;
        let hi = (lower..=input.upper_lock_index)
            .rev()
            .find(|&i| i64::from(input.voltage_mv[i]) <= top_mv)
            .ok_or_else(|| IsgError::invalid("no anchor below upper voltage lock"))?;
        let stride = (hi - lower) / 3;
        if stride == 0 {
            return Err(IsgError::invalid("four distinct anchors required"));
        }
        let initial = input
            .initial_offsets_mhz
            .clone()
            .unwrap_or_else(|| vec![input.initial_offset_mhz; input.voltage_mv.len()]);
        if initial.len() != input.voltage_mv.len() {
            return Err(IsgError::invalid("wrong initial curve length"));
        }
        self.begin()?;
        let mut chip = CurveDevice {
            offsets: initial.clone(),
            last_observed: initial.clone(),
            step: input.readback_step_mhz as i32,
            reads: 0,
            faults: &input.faults,
        };
        let mut report = LibraryReport {
            status: "completed".into(),
            phase: "complete".into(),
            first_two_jump_requests_mhz: vec![],
            quantum_mhz: None,
            anchor_indices: vec![lower, lower + stride, lower + 2 * stride, hi],
            anchor_offsets_mhz: vec![],
            result_offsets_mhz: vec![],
            restored_initial_offsets: false,
            restore_ack: false,
            restore_readback_status: "unobserved".into(),
            last_readable_offsets_mhz: initial.clone(),
            load_rounds: 0,
            power_samples_mw: input.power_samples_mw.clone(),
            limiting_factors: major_factors(input.limit_counts),
            events: vec!["started".into()],
        };
        if input.faults.duplicate_start && self.begin().is_err() {
            report.events.push("duplicate_start_rejected".into())
        }
        let fit = (|| -> Result<(), (&'static str, &'static str)> {
            let (jumps, q) = if let Some(cache) = self.quantum.get(device) {
                *cache
            } else {
                chip.offsets.fill(0);
                let mut jumps = Vec::new();
                let mut previous = 0;
                for request in 1..=input.max_probe_requests as i32 {
                    let read = chip
                        .write_read(0, request)
                        .map_err(|s| ("measure_quantum", s))?;
                    if read != previous {
                        jumps.push(request);
                        previous = read;
                        if jumps.len() == 2 {
                            break;
                        }
                    }
                }
                if jumps.len() != 2 {
                    return Err(("measure_quantum", "quantum_unknown"));
                }
                let q = jumps[1] - jumps[0];
                self.quantum
                    .insert(device.to_owned(), ([jumps[0], jumps[1]], q));
                chip.offsets.clone_from(&initial);
                ([jumps[0], jumps[1]], q)
            };
            report.first_two_jump_requests_mhz = jumps.to_vec();
            report.quantum_mhz = Some(q);
            for (a, &idx) in report.anchor_indices.iter().enumerate() {
                let mut round = 0;
                let mut test = |req: i32| -> Result<bool, (&'static str, &'static str)> {
                    round += 1;
                    report.load_rounds += 1;
                    let outcome = input
                        .faults
                        .load_faults
                        .iter()
                        .find(|r| r.anchor == a && r.round == round)
                        .map(|r| r.outcome);
                    match outcome {
                        Some(LoadOutcome::Pass) => Ok(true),
                        Some(LoadOutcome::Fail) => Ok(false),
                        None => Ok(req <= input.pass_through_mhz[a]),
                        Some(LoadOutcome::Cancel) => {
                            report.events.push("cancel_acknowledged".into());
                            Err(("load", "cancelled"))
                        }
                        Some(LoadOutcome::Disconnected) => Err(("load", "load_disconnected")),
                        Some(LoadOutcome::InvalidResult) => Err(("load", "invalid_result")),
                        Some(LoadOutcome::DriverTimeout) => Err(("load", "driver_timeout")),
                    }
                };
                let mut request = 7 * q;
                let mut current = chip
                    .write_read(idx, request)
                    .map_err(|s| ("anchor_readback", s))?;
                let mut candidate = 0;
                if !test(request)? {
                    chip.write_read(idx, 0)
                        .map_err(|s| ("anchor_readback", s))?;
                    if !test(0)? {
                        return Err((
                            "load",
                            if a == 0 {
                                "load_unavailable"
                            } else {
                                "zero_offset_failed"
                            },
                        ));
                    }
                } else {
                    let mut failed = false;
                    let mut previous_request = request;
                    for _ in 0..input.max_probe_requests {
                        request = request
                            .checked_add(1)
                            .ok_or(("anchor_search", "request_overflow"))?;
                        let read = chip
                            .write_read(idx, request)
                            .map_err(|s| ("anchor_readback", s))?;
                        if read == current {
                            continue;
                        }
                        let last_jump = request - previous_request;
                        if !test(request)? {
                            candidate = request - last_jump;
                            failed = true;
                            break;
                        }
                        previous_request = request;
                        current = read;
                    }
                    if !failed {
                        return Err(("anchor_search", "search_limit"));
                    }
                }
                report.anchor_offsets_mhz.push((candidate - 4 * q).max(0));
            }
            let a = &report.anchor_indices;
            let o = &report.anchor_offsets_mhz;
            for (i, &mv) in input.voltage_mv.iter().enumerate() {
                let value = if i <= a[0] {
                    o[0]
                } else if i >= a[3] {
                    o[3]
                } else {
                    let seg = (0..3).find(|&j| i <= a[j + 1]).unwrap();
                    let (left, right) = (a[seg], a[seg + 1]);
                    let dx = i64::from(input.voltage_mv[right]) - i64::from(input.voltage_mv[left]);
                    let t = i64::from(mv) - i64::from(input.voltage_mv[left]);
                    ((i64::from(o[seg]) * (dx - t) + i64::from(o[seg + 1]) * t) / dx) as i32
                };
                report.result_offsets_mhz.push(value)
            }
            Ok(())
        })();
        if let Err((phase, status)) = fit {
            report.phase = phase.into();
            report.status = status.into()
        }
        report.events.push("restore_requested".into());
        if !input.faults.restore_refused {
            chip.offsets = initial.clone();
            report.restore_ack = true;
            report.events.push("restore_accepted".into());
        } else {
            report.events.push("restore_rejected".into());
            if report.status == "completed" {
                report.status = "restore_rejected".into();
                report.phase = "restore".into()
            }
        }
        match chip.read_restored_curve() {
            Ok(readback) => {
                report.last_readable_offsets_mhz = readback;
                report.restore_readback_status = "ok".into();
                report.restored_initial_offsets =
                    report.restore_ack && report.last_readable_offsets_mhz == initial;
            }
            Err(()) => {
                report.last_readable_offsets_mhz = chip.last_observed;
                report.restore_readback_status = "failed".into();
                if report.status == "completed" {
                    report.status = "restore_readback_failed".into();
                    report.phase = "restore".into();
                }
            }
        }
        report.events.push("finished".into());
        self.active = false;
        Ok(report)
    }
}
struct CurveDevice<'a> {
    offsets: Vec<i32>,
    last_observed: Vec<i32>,
    step: i32,
    reads: u32,
    faults: &'a LibraryFaults,
}
impl CurveDevice<'_> {
    fn read_restored_curve(&self) -> Result<Vec<i32>, ()> {
        if self.faults.restore_readback_failure {
            Err(())
        } else {
            Ok(self.offsets.clone())
        }
    }
    fn write_read(&mut self, index: usize, mhz: i32) -> Result<i32, &'static str> {
        self.reads += 1;
        if !self.faults.stuck_readback {
            self.offsets[index] = mhz.div_euclid(self.step) * self.step
        }
        if self.faults.read_failure_at == Some(self.reads) {
            return Err("readback_failed");
        }
        self.last_observed[index] = self.offsets[index];
        Ok(self.offsets[index])
    }
}
fn major_factors(counts: [u32; 5]) -> Vec<String> {
    let total: u64 = counts.iter().copied().map(u64::from).sum();
    [
        "power",
        "temperature",
        "voltage",
        "no_load",
        "synchronization",
    ]
    .into_iter()
    .zip(counts)
    .filter(|(_, n)| u64::from(*n) * 4 > total)
    .map(|(name, _)| name.into())
    .collect()
}
pub fn stress(rounds: &[bool]) -> Option<u32> {
    if rounds.is_empty() {
        return None;
    }
    let successes = rounds.iter().filter(|ok| **ok).count() as u128;
    Some(((100 * successes / rounds.len() as u128).min(90)) as u32)
}
#[derive(Deserialize)]
#[serde(tag = "event", rename_all = "snake_case", deny_unknown_fields)]
pub enum DriverEvent {
    Start { accepted: bool },
    Callback { registered: bool },
    Progress { percent: u8 },
    Cancel { accepted: bool },
    Complete { status: String, summary: Value },
}
pub fn driver_blackbox(script: &[DriverEvent]) -> IsgResult<Value> {
    let mut active = false;
    let mut done = false;
    let mut events = vec![];
    let mut progress = vec![];
    let mut status = "idle";
    let mut summary = Value::Null;
    for e in script {
        match e {
            DriverEvent::Start { accepted } if !active && !done => {
                active = *accepted;
                done = !*accepted;
                status = if active { "running" } else { "start_rejected" };
                events.push(if active { "started" } else { "start_rejected" })
            }
            DriverEvent::Start { .. } if active => events.push("duplicate_start_rejected"),
            DriverEvent::Callback { registered } if active => events.push(if *registered {
                "callback_registered"
            } else {
                "callback_failed"
            }),
            DriverEvent::Progress { percent } if active && *percent <= 100 => {
                progress.push(*percent)
            }
            DriverEvent::Cancel { accepted } if active => events.push(if *accepted {
                "cancel_acknowledged"
            } else {
                "cancel_rejected"
            }),
            DriverEvent::Complete {
                status: result,
                summary: value,
            } if active => {
                active = false;
                done = true;
                status = result;
                summary = value.clone();
                events.push("finished")
            }
            _ => {
                return Err(IsgError::invalid(
                    "invalid driver scanner callback order or progress",
                ))
            }
        }
    }
    Ok(
        json!({"status":status,"active":active,"progress":progress,"events":events,"driver_summary":summary}),
    )
}
#[derive(Deserialize)]
#[serde(tag = "mode", rename_all = "snake_case", deny_unknown_fields)]
pub enum ScannerInput {
    /// Exercise the same GPU model and incremental engine as the daemon's equipment socket.
    DeviceModel {
        device: String,
        #[serde(default)]
        model: crate::ScanModel,
        #[serde(default)]
        limits: isg_protocol::ScanLimits,
    },
    LibraryModel {
        device: String,
        input: LibraryInput,
    },
    DriverBlackbox {
        events: Vec<DriverEvent>,
    },
    Stress {
        rounds: Vec<bool>,
    },
}
pub fn run(input: ScannerInput) -> IsgResult<Value> {
    match input {
        ScannerInput::DeviceModel {
            device,
            model,
            limits,
        } => crate::scan_device::run_offline(&device, &model, limits),
        ScannerInput::LibraryModel { device, input } => {
            Ok(json!(LibraryModel::default().run(&device, &input)?))
        }
        ScannerInput::DriverBlackbox { events } => driver_blackbox(&events),
        ScannerInput::Stress { rounds } => Ok(json!({"percent":stress(&rounds)})),
    }
}
