use super::*;
use serde_json::json;

const PRIMARY: &str = "0000:21:00.0";
const SECONDARY: &str = "0000:42:00.0";
const AMD_HW: &str = "0000:03:00.0";
const AMD_SIM: &str = "0000:7e:00.0";
const ABSENT: &str = "0000:99:00.0";
const UUID: &str = "GPU-00000000-0000-4000-8000-00000000000a";
const ORIGINAL: u32 = 177_000;

fn default_opts(mode: AcceptanceMode, device: Option<PciBdf>) -> Options {
    Options {
        mode,
        device,
        seconds: 15,
        readonly: false,
        stress_work: DEFAULT_STRESS_WORK,
        stress_timeout_ms: DEFAULT_STRESS_TIMEOUT_MS,
    }
}

fn assert_redacted(report: &AcceptanceReport, extras: &[&str]) {
    let bytes = serde_json::to_string(report).unwrap();
    for forbidden in [
        PRIMARY,
        SECONDARY,
        AMD_HW,
        AMD_SIM,
        UUID,
        "SIM-AMD-7E00",
        "private",
        "/run",
        "/sys",
        "amdgpu-sysfs",
        "sim-amdgpu",
        "pci",
        "daemon_error_message",
    ]
    .iter()
    .chain(extras.iter())
    {
        assert!(!bytes.contains(forbidden), "{forbidden} leaked in {bytes}");
    }
}

fn assert_legacy_five_keys(report: &AcceptanceReport) {
    assert!(report.profile.is_none(), "{report:?}");
    let value = serde_json::to_value(report).unwrap();
    let keys: BTreeSet<&str> = value
        .as_object()
        .unwrap()
        .keys()
        .map(String::as_str)
        .collect();
    let expected: BTreeSet<&str> = [
        "version",
        "mode",
        "reversible_trial_secs",
        "passed",
        "steps",
    ]
    .into_iter()
    .collect();
    assert_eq!(keys, expected);
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Fault {
    None,
    Monitor,
    WrongMode,
    WrongProbeMode,
    Unrestored,
    WrongReadback,
    EarlyRollback,
    PrivateError,
    PhysicalPair,
    PhysicalSingle,
    PhysicalExternalFan,
}

struct Fixture {
    fault: Fault,
    now: u64,
    deadline: u64,
    power: u32,
    fan: Option<u8>,
    tx: Option<String>,
    writes: u32,
    injections: u32,
    checked_external: bool,
}

impl Fixture {
    fn new(fault: Fault) -> Self {
        Self {
            fault,
            now: 9_000_000,
            deadline: 0,
            power: ORIGINAL,
            fan: (fault == Fault::PhysicalExternalFan).then_some(77),
            tx: None,
            writes: 0,
            injections: 0,
            checked_external: false,
        }
    }
    fn sim(&self) -> bool {
        !matches!(
            self.fault,
            Fault::WrongMode
                | Fault::PhysicalPair
                | Fault::PhysicalSingle
                | Fault::PhysicalExternalFan
        )
    }
    fn cap(&self, bdf: &str, uuid: &str) -> Value {
        json!({
            "identity":{"bdf":bdf,"uuid":uuid,"name":"private fixture name","generation":8},
            "driver":"private driver detail","offsets":[],"power":{"min_mw":100000,"max_mw":210000,"default_mw":180000,"step_mw":1000},
            "locked_clocks":null,"locked_clock_step_mhz":null,"locked_clock_readback":false,
            "fans":[{"index":1,"min_percent":20,"max_percent":100,"manual":true,"restore_auto":true}],
            "temperature_limit_c":null,"capabilities":{"power.write":"untested"}
        })
    }
    fn setting(&self) -> Value {
        json!({"kind":"fan","index":1,"percent":self.fan})
    }
    fn reply(&mut self, request: &Request) -> Result<Value, RpcError> {
        let p = &request.params;
        let mode = if self.sim() { "sim" } else { "nvml" };
        match request.method.as_str() {
            "whoami" => Ok(
                json!({"sim_mode":self.sim(),"can_write":self.fault!=Fault::Monitor,
                "effective_role":if self.fault==Fault::Monitor {"monitor"} else {"administrator"}}),
            ),
            "gpu.inventory" => Err(RpcError::new(-32601, "unknown method")),
            "probe-caps" => {
                if self.fault == Fault::PrivateError {
                    return Err(RpcError::new(
                        -32005,
                        format!("private identifier {UUID} with /run/private/example"),
                    ));
                }
                // Reverse enumeration order. The first element is not the primary fixture.
                let mut cards = vec![self.cap(PRIMARY, UUID)];
                if !matches!(
                    self.fault,
                    Fault::PhysicalSingle | Fault::PhysicalExternalFan
                ) {
                    cards.insert(0, self.cap(SECONDARY, "private-secondary"));
                }
                Ok(
                    json!({"mode":if self.fault==Fault::WrongProbeMode {"nvml"} else {mode},"devices":cards}),
                )
            }
            "status" => {
                assert_eq!(p["device"], PRIMARY);
                Ok(
                    json!({"mode":mode,"sleeping":false,"devices":[{"identity":self.cap(PRIMARY,UUID)["identity"],
                    "settings":[{"kind":"power_limit","mw":self.power},self.setting()],
                    "pending_transaction":self.tx,"maintenance":false,"diagnostics":[]}],
                    "telemetry":{"bus_epoch":1,"frame_seq":12,"published_at_mono_ns":self.now,"samples":[]}}),
                )
            }
            "watchdog-status" => {
                if p["device"] == PRIMARY
                    && matches!(
                        self.fault,
                        Fault::PhysicalSingle | Fault::PhysicalExternalFan
                    )
                    && self.tx.is_some()
                {
                    self.now += 5_000_000_000;
                    if self.now >= self.deadline {
                        self.power = ORIGINAL;
                        self.tx = None;
                    }
                }
                let active = self.tx.is_some() && p["device"] == PRIMARY;
                Ok(
                    json!({"device":p["device"],"observed_mono_ns":self.now,"transaction":if active {self.tx.clone()} else {None},
                    "phase":active.then_some("pending"),"deadline_mono_ns":active.then_some(self.deadline),
                    "remaining_ms":active.then_some(self.deadline.saturating_sub(self.now).div_ceil(1_000_000))}),
                )
            }
            "scan-status" => Ok(
                json!({"device":p["device"],"job_id":null,"phase":"idle","limits":ScanLimits::default(),
                "anchor":null,"voltage_mv":null,"frequency_mhz":null,"quantum_mhz":null,"anchors":[],"confidence_pct":null,
                "restored":false,"reason":null,"curve":null}),
            ),
            "bootguard-status" => Ok(
                json!({"device":PRIMARY,"startup_profile":null,"maintenance":false,"pending_transaction":null,"inhibited":false}),
            ),
            "safeguard-detail" => Ok(
                json!({"device":PRIMARY,"connectors":[],"device_min_mw":100000,"default_mw":180000,"protection_ceiling_mw":null,"acknowledged":false,"events":[]}),
            ),
            "apply" => {
                assert_eq!(p["device"], PRIMARY);
                assert_eq!(
                    p["settings"],
                    json!([{"kind":"power_limit","mw":ORIGINAL-1000}])
                );
                assert_eq!(p["timeout_s"], 15);
                self.writes += 1;
                self.tx = Some(p["transaction"].as_str().unwrap().to_owned());
                self.deadline = self.now + 15_000_000_000;
                self.power = ORIGINAL - 1000;
                let report = json!({"transaction":self.tx,"bdf":PRIMARY,"outcome":"applied","restored":0,"required":1,"pending_confirmation":true,"steps":[
                    {"requested":p["settings"][0],"before":{"kind":"power_limit","mw":ORIGINAL},"readback":p["settings"][0],"restored":false,"attempted":true,"detail":"private repository output"}]});
                if self.fault == Fault::WrongReadback {
                    self.power -= 1;
                }
                Ok(report)
            }
            "sim-inject" => {
                assert!(self.sim());
                self.injections += 1;
                let fault: SimFault = serde_json::from_value(p["fault"].clone()).unwrap();
                match fault {
                    SimFault::Advance { ms } => {
                        self.now += ms * 1_000_000;
                        if self.now >= self.deadline || self.fault == Fault::EarlyRollback {
                            self.tx = None;
                            if self.fault != Fault::Unrestored {
                                self.power = ORIGINAL;
                            }
                        }
                    }
                    SimFault::ExternalWrite {
                        setting: Setting::Fan { index: 1, percent },
                    } => self.fan = percent,
                    _ => panic!("unexpected simulation fault {fault:?}"),
                }
                Ok(json!({"injected":true}))
            }
            "fan" if p["op"] == "status" => Ok(
                json!({"device":PRIMARY,"settings":[self.setting()],"active":[],"saved":[],"owners":[]}),
            ),
            "fan" if p["op"] == "auto" => {
                assert_eq!(p["index"], 1);
                assert_eq!(self.fan, Some(77));
                self.checked_external = true;
                Err(RpcError::new(
                    -32009,
                    "fan is under external manual control",
                ))
            }
            other => panic!("unexpected method {other}"),
        }
    }
}

#[tokio::test]
async fn a_large_physical_inventory_can_probe_one_explicit_address_without_writes() {
    let (mut session, mut peer) = Session::pair();
    let selected: PciBdf = PRIMARY.parse().unwrap();
    let opts = default_opts(AcceptanceMode::Hardware, Some(selected.clone()));
    let serve = async {
        let bytes = read_frame(&mut peer).await.unwrap().unwrap();
        let request: Request = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(request.method, "probe-caps");
        assert!(request.params["device"].is_null());
        write_frame(
            &mut peer,
            &Response::error(
                Some(request.id),
                RpcError::new(-32603, "result exceeds frame limit; select a device"),
            ),
        )
        .await
        .unwrap();
        let bytes = read_frame(&mut peer).await.unwrap().unwrap();
        let request: Request = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(request.method, "probe-caps");
        assert_eq!(request.params["device"], PRIMARY);
        write_frame(
            &mut peer,
            &Response::ok(
                request.id,
                json!({"mode":"nvml","devices":[Fixture::new(Fault::PhysicalSingle).cap(PRIMARY,UUID)]}),
            ),
        )
        .await
        .unwrap();
    };
    let (result, ()) = tokio::join!(probe(&mut session, &opts, None), serve);
    let (cap, peers) = result.unwrap();
    assert_eq!(cap.identity.bdf, selected);
    assert!(peers.is_empty());
}

async fn exercise(fault: Fault, mode: AcceptanceMode) -> (AcceptanceReport, Fixture) {
    let (session, mut peer) = Session::pair();
    let server = async {
        let mut fixture = Fixture::new(fault);
        let mut prior_id = 0;
        while let Some(bytes) = read_frame(&mut peer).await.unwrap() {
            let request: Request = serde_json::from_slice(&bytes).unwrap();
            assert!(request.id > prior_id);
            prior_id = request.id;
            let response = match fixture.reply(&request) {
                Ok(v) => Response::ok(request.id, v),
                Err(e) => Response::error(Some(request.id), e),
            };
            write_frame(&mut peer, &response).await.unwrap();
        }
        fixture
    };
    let opts = default_opts(mode, None);
    let (report, fixture) = tokio::join!(evaluate(&opts, Ok(session)), server);
    assert_redacted(&report, &[]);
    (report, fixture)
}

#[tokio::test]
async fn sim_verifies_live_journal_write_expiry_and_external_owner_and_restores_both_settings() {
    let (report, f) = exercise(Fault::None, AcceptanceMode::Sim).await;
    assert!(report.passed, "{report:?}");
    assert_legacy_five_keys(&report);
    assert_eq!(f.writes, 1);
    assert_eq!(f.injections, 4);
    assert_eq!(f.power, ORIGINAL);
    assert_eq!(f.fan, None);
    assert!(f.checked_external);
}

#[tokio::test]
async fn refuses_mode_mismatch_unauthorized_or_ambiguous_targets_without_writing() {
    for (fault, mode, step, reason) in [
        (Fault::WrongMode, AcceptanceMode::Sim, 0, "mode_mismatch"),
        (Fault::None, AcceptanceMode::Hardware, 0, "mode_mismatch"),
        (
            Fault::WrongProbeMode,
            AcceptanceMode::Sim,
            1,
            "mode_mismatch",
        ),
        (Fault::Monitor, AcceptanceMode::Sim, 3, "permission_denied"),
        (
            Fault::PhysicalPair,
            AcceptanceMode::Hardware,
            1,
            "device_selection_required",
        ),
        (Fault::PrivateError, AcceptanceMode::Sim, 1, "device_lost"),
    ] {
        let (r, f) = exercise(fault, mode).await;
        assert!(!r.passed);
        assert_legacy_five_keys(&r);
        assert_eq!(r.steps[step].reason, reason);
        assert_eq!(f.writes, 0);
        assert_eq!(f.injections, 0);
    }
}

#[tokio::test]
async fn never_passes_wrong_independent_readbacks_early_withdrawal_or_missing_external_controller()
{
    for (fault, step, reason) in [
        (Fault::WrongReadback, 3, "trial_readback_mismatch"),
        (Fault::EarlyRollback, 4, "watchdog_withdrew_early"),
        (Fault::Unrestored, 4, "baseline_not_restored"),
    ] {
        let (r, f) = exercise(fault, AcceptanceMode::Sim).await;
        assert!(!r.passed);
        assert_legacy_five_keys(&r);
        assert_eq!(r.steps[step].reason, reason);
        assert!(f.tx.is_none());
        assert!(!f.checked_external);
    }
    let (r, f) = exercise(Fault::PhysicalSingle, AcceptanceMode::Hardware).await;
    assert!(!r.passed);
    assert_legacy_five_keys(&r);
    assert_eq!(r.steps[4].outcome, StepOutcome::Passed);
    assert_eq!(r.steps[5].outcome, StepOutcome::Unsupported);
    assert_eq!(r.steps[5].reason, "external_fan_not_observed");
    assert_eq!(f.injections, 0);
    let (r, f) = exercise(Fault::PhysicalExternalFan, AcceptanceMode::Hardware).await;
    assert!(r.passed, "{r:?}");
    assert_legacy_five_keys(&r);
    assert!(f.checked_external);
    assert_eq!(f.fan, Some(77));
    assert_eq!(f.injections, 0);
}

// ---------------------------------------------------------------------------
// Section 2.2 (3) NVIDIA ladder, verified-prefix, and tx-ID plumbing tests
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, PartialEq, Eq)]
enum LadderCase {
    Power5W,
    Offset15Mhz,
    OffsetTightHeadroom,
    PartialAbort,
    UnknownAbort,
    QuantizedObservedOk,
    QuantizedNoopRejected,
    QuantizedSnapshotMismatch,
    VerifiedPrefixCandidate2Rollback,
}

struct LadderFixture {
    case: LadderCase,
    now: u64,
    deadline: u64,
    power: u32,
    offset: i32,
    tx: Option<String>,
    phase: Option<&'static str>,
    requested: Vec<Setting>,
    tx_ids: Vec<String>,
    watchdog_observed_tx: Vec<Option<String>>,
    writes: u32,
}

impl LadderFixture {
    fn new(case: LadderCase) -> Self {
        Self {
            case,
            now: 10_000_000,
            deadline: 0,
            power: 240_000,
            offset: 0,
            tx: None,
            phase: None,
            requested: Vec::new(),
            tx_ids: Vec::new(),
            watchdog_observed_tx: Vec::new(),
            writes: 0,
        }
    }

    fn has_power(&self) -> bool {
        !matches!(
            self.case,
            LadderCase::Offset15Mhz | LadderCase::OffsetTightHeadroom
        )
    }

    fn cap(&self) -> Value {
        let power = if self.has_power() {
            let step_mw = match self.case {
                LadderCase::QuantizedObservedOk
                | LadderCase::QuantizedNoopRejected
                | LadderCase::QuantizedSnapshotMismatch => json!(5000),
                _ => Value::Null,
            };
            json!({
                "min_mw": 100_000,
                "max_mw": 300_000,
                "default_mw": 240_000,
                "step_mw": step_mw
            })
        } else {
            Value::Null
        };
        let offsets = match self.case {
            LadderCase::Offset15Mhz => json!([{
                "domain": "graphics",
                "pstate": 0,
                "api": "clock_offsets",
                "min_mhz": -200,
                "max_mhz": 200,
                "current_mhz": 0,
                "step_mhz": null,
                "write_support": "untested"
            }]),
            LadderCase::OffsetTightHeadroom => json!([{
                "domain": "graphics",
                "pstate": 0,
                "api": "clock_offsets",
                "min_mhz": -10,
                "max_mhz": 100,
                "current_mhz": 0,
                "step_mhz": null,
                "write_support": "untested"
            }]),
            LadderCase::VerifiedPrefixCandidate2Rollback => json!([{
                "domain": "graphics",
                "pstate": 0,
                "api": "clock_offsets",
                "min_mhz": -200,
                "max_mhz": 200,
                "current_mhz": 0,
                "step_mhz": null,
                "write_support": "untested"
            }]),
            _ => json!([]),
        };
        let power_write = if self.case == LadderCase::VerifiedPrefixCandidate2Rollback {
            "verified: PowerLimit { mw: 239000 }"
        } else {
            "untested"
        };
        json!({
            "identity":{"bdf":PRIMARY,"uuid":UUID,"name":"private card","generation":3},
            "driver":"570.86.16",
            "offsets":offsets,
            "power":power,
            "locked_clocks":null,
            "locked_clock_step_mhz":null,
            "locked_clock_readback":false,
            "fans":[{"index":1,"min_percent":20,"max_percent":100,"manual":true,"restore_auto":true}],
            "temperature_limit_c":null,
            "capabilities":{"power.write":power_write}
        })
    }

    fn settings(&self) -> Value {
        let mut items = Vec::new();
        if self.has_power() {
            items.push(json!({"kind":"power_limit","mw":self.power}));
        }
        if matches!(
            self.case,
            LadderCase::Offset15Mhz
                | LadderCase::OffsetTightHeadroom
                | LadderCase::VerifiedPrefixCandidate2Rollback
        ) {
            items.push(
                json!({"kind":"clock_offset","domain":"graphics","pstate":0,"mhz":self.offset}),
            );
        }
        items.push(json!({"kind":"fan","index":1,"percent":77}));
        Value::Array(items)
    }

    fn reply(&mut self, request: &Request) -> Result<Value, RpcError> {
        let p = &request.params;
        match request.method.as_str() {
            "whoami" => Ok(json!({
                "sim_mode": false,
                "can_write": true,
                "effective_role": "administrator"
            })),
            "gpu.inventory" => Err(RpcError::new(-32601, "unknown method")),
            "probe-caps" => Ok(json!({"mode":"nvml","devices":[self.cap()]})),
            "status" => Ok(json!({
                "mode":"nvml",
                "sleeping":false,
                "devices":[{
                    "identity":self.cap()["identity"],
                    "settings":self.settings(),
                    "pending_transaction":self.tx,
                    "maintenance":false,
                    "diagnostics":[]
                }],
                "telemetry":{"bus_epoch":1,"frame_seq":1,"published_at_mono_ns":self.now,"samples":[]}
            })),
            "watchdog-status" => {
                if self.tx.is_some() && self.phase == Some("pending") {
                    self.now += 5_000_000_000;
                    if self.now >= self.deadline {
                        self.power = 240_000;
                        self.offset = 0;
                        self.tx = None;
                        self.phase = None;
                    }
                }
                self.watchdog_observed_tx.push(self.tx.clone());
                let pending = self.phase == Some("pending");
                Ok(json!({
                    "device": p["device"],
                    "observed_mono_ns": self.now,
                    "transaction": self.tx,
                    "phase": self.phase,
                    "deadline_mono_ns": pending.then_some(self.deadline),
                    "remaining_ms": pending.then_some(self.deadline.saturating_sub(self.now).div_ceil(1_000_000))
                }))
            }
            "scan-status" => Ok(json!({
                "device":p["device"],"job_id":null,"phase":"idle","limits":ScanLimits::default(),
                "anchor":null,"voltage_mv":null,"frequency_mhz":null,"quantum_mhz":null,"anchors":[],
                "confidence_pct":null,"restored":false,"reason":null,"curve":null
            })),
            "bootguard-status" => Ok(json!({
                "device":PRIMARY,"startup_profile":null,"maintenance":false,
                "pending_transaction":null,"inhibited":false
            })),
            "safeguard-detail" => Ok(json!({
                "device":PRIMARY,"connectors":[],"device_min_mw":100000,"default_mw":240000,
                "protection_ceiling_mw":null,"acknowledged":false,"events":[]
            })),
            "apply" => {
                self.writes += 1;
                let tx = p["transaction"].as_str().unwrap().to_owned();
                self.tx_ids.push(tx.clone());
                let req_setting: Setting =
                    serde_json::from_value(p["settings"][0].clone()).unwrap();
                self.requested.push(req_setting.clone());
                match (self.case, req_setting) {
                    (LadderCase::Power5W, Setting::PowerLimit { mw: 239_000 }) => Ok(json!({
                        "transaction": tx,
                        "bdf": PRIMARY,
                        "outcome": "restored",
                        "restored": 1,
                        "required": 1,
                        "pending_confirmation": false,
                        "steps": [{
                            "requested": p["settings"][0],
                            "before": {"kind":"power_limit","mw":240_000},
                            "readback": {"kind":"power_limit","mw":240_000},
                            "restored": true,
                            "attempted": true,
                            "detail": "quantized to 5W grid"
                        }]
                    })),
                    (LadderCase::Power5W, Setting::PowerLimit { mw }) if mw == 235_000 => {
                        self.tx = Some(tx.clone());
                        self.phase = Some("pending");
                        self.deadline = self.now + 15_000_000_000;
                        self.power = mw;
                        Ok(json!({
                            "transaction": tx,
                            "bdf": PRIMARY,
                            "outcome": "applied",
                            "restored": 0,
                            "required": 1,
                            "pending_confirmation": true,
                            "steps": [{
                                "requested": p["settings"][0],
                                "before": {"kind":"power_limit","mw":240_000},
                                "readback": p["settings"][0],
                                "restored": false,
                                "attempted": true,
                                "detail": "applied"
                            }]
                        }))
                    }
                    (
                        LadderCase::Offset15Mhz | LadderCase::OffsetTightHeadroom,
                        Setting::ClockOffset { mhz, .. },
                    ) => {
                        self.tx = Some(tx.clone());
                        self.phase = Some("pending");
                        self.deadline = self.now + 15_000_000_000;
                        self.offset = mhz;
                        Ok(json!({
                            "transaction": tx,
                            "bdf": PRIMARY,
                            "outcome": "applied",
                            "restored": 0,
                            "required": 1,
                            "pending_confirmation": true,
                            "steps": [{
                                "requested": p["settings"][0],
                                "before": {"kind":"clock_offset","domain":"graphics","pstate":0,"mhz":0},
                                "readback": p["settings"][0],
                                "restored": false,
                                "attempted": true,
                                "detail": "applied"
                            }]
                        }))
                    }
                    (LadderCase::PartialAbort, _) => {
                        self.tx = Some(tx.clone());
                        self.phase = Some("needs_recovery");
                        self.power = 235_000;
                        Ok(json!({
                            "transaction": tx,
                            "bdf": PRIMARY,
                            "outcome": "partial",
                            "restored": 0,
                            "required": 1,
                            "pending_confirmation": false,
                            "steps": [{
                                "requested": p["settings"][0],
                                "before": {"kind":"power_limit","mw":240_000},
                                "readback": {"kind":"power_limit","mw":235_000},
                                "restored": false,
                                "attempted": true,
                                "detail": "external change"
                            }]
                        }))
                    }
                    (LadderCase::UnknownAbort, _) => Ok(json!({
                        "transaction": tx,
                        "bdf": PRIMARY,
                        "outcome": "unknown",
                        "restored": 0,
                        "required": 1,
                        "pending_confirmation": false,
                        "steps": [{
                            "requested": p["settings"][0],
                            "before": {"kind":"power_limit","mw":240_000},
                            "readback": null,
                            "restored": false,
                            "attempted": true,
                            "detail": "timeout"
                        }]
                    })),
                    (LadderCase::QuantizedObservedOk, Setting::PowerLimit { .. }) => {
                        let observed = 236_000;
                        self.tx = Some(tx.clone());
                        self.phase = Some("pending");
                        self.deadline = self.now + 15_000_000_000;
                        self.power = observed;
                        Ok(json!({
                            "transaction": tx,
                            "bdf": PRIMARY,
                            "outcome": "applied",
                            "restored": 0,
                            "required": 1,
                            "pending_confirmation": true,
                            "steps": [{
                                "requested": p["settings"][0],
                                "before": {"kind":"power_limit","mw":240_000},
                                "readback": {"kind":"power_limit","mw":observed},
                                "restored": false,
                                "attempted": true,
                                "detail": "quantized"
                            }]
                        }))
                    }
                    (LadderCase::QuantizedNoopRejected, Setting::PowerLimit { .. }) => {
                        self.tx = Some(tx.clone());
                        self.phase = Some("pending");
                        self.deadline = self.now + 15_000_000_000;
                        self.power = 240_000;
                        Ok(json!({
                            "transaction": tx,
                            "bdf": PRIMARY,
                            "outcome": "applied",
                            "restored": 0,
                            "required": 1,
                            "pending_confirmation": true,
                            "steps": [{
                                "requested": p["settings"][0],
                                "before": {"kind":"power_limit","mw":240_000},
                                "readback": {"kind":"power_limit","mw":240_000},
                                "restored": false,
                                "attempted": true,
                                "detail": "noop"
                            }]
                        }))
                    }
                    (LadderCase::QuantizedSnapshotMismatch, Setting::PowerLimit { .. }) => {
                        self.tx = Some(tx.clone());
                        self.phase = Some("pending");
                        self.deadline = self.now + 15_000_000_000;
                        // Snapshot reads requested (235_000) instead of observed (236_000).
                        self.power = 235_000;
                        Ok(json!({
                            "transaction": tx,
                            "bdf": PRIMARY,
                            "outcome": "applied",
                            "restored": 0,
                            "required": 1,
                            "pending_confirmation": true,
                            "steps": [{
                                "requested": p["settings"][0],
                                "before": {"kind":"power_limit","mw":240_000},
                                "readback": {"kind":"power_limit","mw":236_000},
                                "restored": false,
                                "attempted": true,
                                "detail": "quantized"
                            }]
                        }))
                    }
                    (
                        LadderCase::VerifiedPrefixCandidate2Rollback,
                        Setting::PowerLimit { mw: 239_000 },
                    ) => Ok(json!({
                        "transaction": tx,
                        "bdf": PRIMARY,
                        "outcome": "restored",
                        "restored": 1,
                        "required": 1,
                        "pending_confirmation": false,
                        "steps": [{
                            "requested": p["settings"][0],
                            "before": {"kind":"power_limit","mw":240_000},
                            "readback": {"kind":"power_limit","mw":240_000},
                            "restored": true,
                            "attempted": true,
                            "detail": "reverted candidate 1"
                        }]
                    })),
                    (
                        LadderCase::VerifiedPrefixCandidate2Rollback,
                        Setting::PowerLimit { mw: 235_000 },
                    ) => {
                        self.tx = Some(tx.clone());
                        self.phase = Some("pending");
                        self.deadline = self.now + 15_000_000_000;
                        // Independent status snapshot drifts by 1 mW so Step 3 fails while
                        // candidate #2 stays armed for Step 4 watchdog/rollback tracking.
                        self.power = 234_999;
                        Ok(json!({
                            "transaction": tx,
                            "bdf": PRIMARY,
                            "outcome": "applied",
                            "restored": 0,
                            "required": 1,
                            "pending_confirmation": true,
                            "steps": [{
                                "requested": p["settings"][0],
                                "before": {"kind":"power_limit","mw":240_000},
                                "readback": p["settings"][0],
                                "restored": false,
                                "attempted": true,
                                "detail": "applied candidate 2"
                            }]
                        }))
                    }
                    (_, other) => panic!("unexpected apply setting {other:?}"),
                }
            }
            "fan" if p["op"] == "status" => Ok(json!({
                "device":PRIMARY,
                "settings":[{"kind":"fan","index":1,"percent":77}],
                "active":[],"saved":[],"owners":[]
            })),
            "fan" if p["op"] == "auto" => Err(RpcError::new(
                -32009,
                "fan is under external manual control",
            )),
            other => panic!("unexpected method {other}"),
        }
    }
}

async fn run_ladder(case: LadderCase) -> (AcceptanceReport, LadderFixture) {
    let (session, mut peer) = Session::pair();
    let server = async {
        let mut fixture = LadderFixture::new(case);
        while let Some(bytes) = read_frame(&mut peer).await.unwrap() {
            let request: Request = serde_json::from_slice(&bytes).unwrap();
            let response = match fixture.reply(&request) {
                Ok(v) => Response::ok(request.id, v),
                Err(e) => Response::error(Some(request.id), e),
            };
            write_frame(&mut peer, &response).await.unwrap();
        }
        fixture
    };
    let opts = default_opts(AcceptanceMode::Hardware, None);
    let (report, fixture) = tokio::join!(evaluate(&opts, Ok(session)), server);
    assert_redacted(&report, &[]);
    assert_legacy_five_keys(&report);
    (report, fixture)
}

#[tokio::test]
async fn hardware_step_none_uses_bounded_downward_ladder() {
    let (report, f) = run_ladder(LadderCase::Power5W).await;
    assert!(report.passed, "{report:?}");
    assert_eq!(f.writes, 2);
    assert_eq!(
        f.requested,
        vec![
            Setting::PowerLimit { mw: 239_000 },
            Setting::PowerLimit { mw: 235_000 },
        ]
    );
    assert_ne!(f.tx_ids[0], f.tx_ids[1]);
    assert_eq!(f.power, 240_000);

    let (report, f) = run_ladder(LadderCase::Offset15Mhz).await;
    assert!(report.passed, "{report:?}");
    assert_eq!(f.writes, 1);
    assert_eq!(
        f.requested,
        vec![Setting::ClockOffset {
            domain: ClockDomain::Graphics,
            pstate: 0,
            mhz: -15,
        }]
    );
    assert_eq!(f.offset, 0);

    let (report, f) = run_ladder(LadderCase::OffsetTightHeadroom).await;
    assert!(report.passed, "{report:?}");
    assert_eq!(f.writes, 1);
    assert_eq!(
        f.requested,
        vec![Setting::ClockOffset {
            domain: ClockDomain::Graphics,
            pstate: 0,
            mhz: -1,
        }]
    );
    assert_eq!(f.offset, 0);
}

#[tokio::test]
async fn hardware_ladder_aborts_immediately_on_partial_or_unknown() {
    let (report, f) = run_ladder(LadderCase::PartialAbort).await;
    assert!(!report.passed);
    assert_eq!(f.writes, 1);
    assert_eq!(report.steps[3].outcome, StepOutcome::Failed);
    assert_eq!(report.steps[3].reason, "trial_recovery_incomplete");
    assert_eq!(report.steps[4].outcome, StepOutcome::Failed);
    assert_eq!(report.steps[4].reason, "watchdog_recovery_incomplete");

    let (report, f) = run_ladder(LadderCase::UnknownAbort).await;
    assert!(!report.passed);
    assert_eq!(f.writes, 1);
    assert_eq!(report.steps[3].outcome, StepOutcome::Failed);
    assert_eq!(report.steps[3].reason, "trial_outcome_unknown");
    assert_eq!(report.steps[4].outcome, StepOutcome::Skipped);
}

#[tokio::test]
async fn start_trial_verifies_independent_snapshot_against_observed_readback() {
    let (report, f) = run_ladder(LadderCase::QuantizedObservedOk).await;
    assert!(report.passed, "{report:?}");
    assert_eq!(f.writes, 1);
    assert_eq!(f.power, 240_000);

    let (report, _) = run_ladder(LadderCase::QuantizedNoopRejected).await;
    assert!(!report.passed);
    assert_eq!(report.steps[3].outcome, StepOutcome::Failed);
    assert_eq!(report.steps[3].reason, "trial_readback_mismatch");

    let (report, _) = run_ladder(LadderCase::QuantizedSnapshotMismatch).await;
    assert!(!report.passed);
    assert_eq!(report.steps[3].outcome, StepOutcome::Failed);
    assert_eq!(report.steps[3].reason, "trial_readback_mismatch");
}

#[tokio::test]
async fn target_accepts_verified_detail_prefix_and_verify_tracks_active_ladder_tx() {
    let (report, f) = run_ladder(LadderCase::VerifiedPrefixCandidate2Rollback).await;
    assert!(!report.passed);
    assert_eq!(f.writes, 2);
    // Selected PowerLimit despite "verified: PowerLimit { ... }" prefix (did not fall back to offset).
    assert_eq!(
        f.requested,
        vec![
            Setting::PowerLimit { mw: 239_000 },
            Setting::PowerLimit { mw: 235_000 },
        ]
    );
    assert_eq!(report.steps[3].outcome, StepOutcome::Failed);
    assert_eq!(report.steps[3].reason, "trial_readback_mismatch");
    // Step 4 tracked candidate #2's transaction ID through withdrawal and verified restoration.
    assert_eq!(report.steps[4].outcome, StepOutcome::Passed);
    assert_eq!(report.steps[4].reason, "deadline_and_baseline_verified");
    assert!(f
        .watchdog_observed_tx
        .iter()
        .any(|tx| tx.as_deref() == Some(f.tx_ids[1].as_str())));
    assert!(!f
        .watchdog_observed_tx
        .iter()
        .any(|tx| tx.as_deref() == Some(f.tx_ids[0].as_str())));
    assert_eq!(f.power, 240_000);
}

// ---------------------------------------------------------------------------
// Section 5.1 AMD v0.4, readonly, mixed-vendor, and sim-AMD tests
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, PartialEq, Eq)]
enum AmdWriteMode {
    RejectUnsupported,
    AcceptUnexpectedOk,
    RejectInvalidParams,
    RejectPermission,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum StressFault {
    None,
    BackendSimulator,
    BackendVulkanSoftware,
    DataErrors,
    InsufficientWork,
    CrossWorkloadUnit,
    PostStressGenerationDrift,
    PollTimeout,
}

#[derive(Clone)]
struct V04Fixture {
    sim: bool,
    can_write: bool,
    include_nv: bool,
    include_second_nv: bool,
    include_amd: bool,
    amd_generation: u64,
    amd_tuning_read_unsupported: bool,
    amd_write_mode: AmdWriteMode,
    stress_fault: StressFault,
    probe_caps_calls: u32,
    amd_write_calls: u32,
    stress_start_calls: u32,
    stress_cancel_calls: u32,
    nv_apply_calls: u32,
    now: u64,
    deadline: u64,
    nv_power: u32,
    nv_fan: Option<u8>,
    nv_tx: Option<String>,
    next_run_id: u64,
    runs: BTreeMap<u64, (StressWorkload, u64, u32)>,
}

impl V04Fixture {
    fn amd_hardware() -> Self {
        Self {
            sim: false,
            can_write: true,
            include_nv: false,
            include_second_nv: false,
            include_amd: true,
            amd_generation: 4,
            amd_tuning_read_unsupported: false,
            amd_write_mode: AmdWriteMode::RejectUnsupported,
            stress_fault: StressFault::None,
            probe_caps_calls: 0,
            amd_write_calls: 0,
            stress_start_calls: 0,
            stress_cancel_calls: 0,
            nv_apply_calls: 0,
            now: 9_000_000,
            deadline: 0,
            nv_power: ORIGINAL,
            nv_fan: Some(77),
            nv_tx: None,
            next_run_id: 1,
            runs: BTreeMap::new(),
        }
    }

    fn mixed_hardware() -> Self {
        Self {
            include_nv: true,
            ..Self::amd_hardware()
        }
    }

    fn full_sim() -> Self {
        Self {
            sim: true,
            include_nv: true,
            include_second_nv: true,
            include_amd: true,
            nv_fan: None,
            ..Self::amd_hardware()
        }
    }

    fn amd_bdf(&self) -> &'static str {
        if self.sim {
            AMD_SIM
        } else {
            AMD_HW
        }
    }

    fn amd_provider(&self) -> &'static str {
        if self.sim {
            "sim-amdgpu"
        } else {
            "amdgpu-sysfs"
        }
    }

    fn nv_provider(&self) -> &'static str {
        if self.sim {
            "sim.nvml"
        } else {
            "nvml"
        }
    }

    fn amd_binding(&self) -> Value {
        json!({
            "bdf": self.amd_bdf(),
            "uuid": if self.sim { json!("SIM-AMD-7E00") } else { Value::Null },
            "generation": self.amd_generation,
            "vendor": "amd"
        })
    }

    fn nv_binding(&self, bdf: &str, uuid: &str, generation: u64) -> Value {
        json!({
            "bdf": bdf,
            "uuid": uuid,
            "generation": generation,
            "vendor": "nvidia"
        })
    }

    fn amd_readings(&self) -> Value {
        let bdf = self.amd_bdf();
        let prov = self.amd_provider();
        let mut list = vec![
            json!({
                "key": {"provider": prov, "device_id": bdf, "channel_id": "hwmon/hwmon1/temp1_input", "metric": "gpu_temperature", "unit": "C"},
                "bus_epoch": 1,
                "provider_epoch": self.amd_generation.to_string(),
                "sample_seq": 1,
                "value": 44.0,
                "collected_at_mono_ns": 1000,
                "time_basis": "direct_read",
                "status": "ok",
                "ttl_ns": 1_000_000_000u64
            }),
            json!({
                "key": {"provider": prov, "device_id": bdf, "channel_id": "hwmon/hwmon1/fan1_input", "metric": "fan_speed", "unit": "RPM"},
                "bus_epoch": 1,
                "provider_epoch": self.amd_generation.to_string(),
                "sample_seq": null,
                "value": null,
                "collected_at_mono_ns": null,
                "time_basis": "direct_read",
                "status": "unsupported",
                "ttl_ns": 1_000_000_000u64
            }),
        ];
        if !self.sim {
            list.push(json!({
                "key": {"provider": "drm-sysfs", "device_id": bdf, "channel_id": "card0-DP-1", "metric": "connector_status", "unit": "state"},
                "bus_epoch": 1,
                "provider_epoch": self.amd_generation.to_string(),
                "sample_seq": 1,
                "value": 1.0,
                "collected_at_mono_ns": 1000,
                "time_basis": "direct_read",
                "status": "ok",
                "ttl_ns": 1_000_000_000u64
            }));
        }
        Value::Array(list)
    }

    fn nv_readings(&self, bdf: &str, uuid: &str) -> Value {
        json!([{
            "key": {"provider": self.nv_provider(), "device_id": uuid, "channel_id": "gpu", "metric": "gpu_temperature", "unit": "C"},
            "bus_epoch": 1,
            "provider_epoch": "1",
            "sample_seq": 1,
            "value": 42.0,
            "collected_at_mono_ns": 1000,
            "time_basis": "source_sample",
            "status": "ok",
            "ttl_ns": 1_000_000_000u64
        }, {
            "key": {"provider": self.nv_provider(), "device_id": bdf, "channel_id": "gpu", "metric": "power_average", "unit": "W"},
            "bus_epoch": 1,
            "provider_epoch": "1",
            "sample_seq": 1,
            "value": 177.0,
            "collected_at_mono_ns": 1000,
            "time_basis": "direct_read",
            "status": "ok",
            "ttl_ns": 1_000_000_000u64
        }])
    }

    fn amd_tuning_state(&self) -> Value {
        json!({
            "binding": self.amd_binding(),
            "simulated": self.sim,
            "capabilities": {
                "core_min_mhz": {"min": 300, "max": 2500, "step": null, "step_origin": null},
                "core_max_mhz": {"min": 500, "max": 3000, "step": null, "step_origin": null},
                "voltage_offset_mv": {"min": -150, "max": 50, "step": null, "step_origin": null},
                "fan_temperature_c": {"min": 20, "max": 100, "step": null, "step_origin": null},
                "fan_duty_percent": {"min": 0, "max": 100, "step": null, "step_origin": null}
            },
            "tuning": {
                "core_min_mhz": 500,
                "core_max_mhz": 2400,
                "voltage_offset_mv": 0,
                "fan_curve": [
                    {"temperature_c": 35, "duty_percent": 20},
                    {"temperature_c": 50, "duty_percent": 35},
                    {"temperature_c": 65, "duty_percent": 55},
                    {"temperature_c": 80, "duty_percent": 75},
                    {"temperature_c": 95, "duty_percent": 90}
                ]
            }
        })
    }

    fn nv_cap(&self, bdf: &str, uuid: &str) -> Value {
        json!({
            "identity":{"bdf":bdf,"uuid":uuid,"name":"private nv card","generation":8},
            "driver":"570.86.16",
            "offsets":[],
            "power":{"min_mw":100000,"max_mw":210000,"default_mw":180000,"step_mw":1000},
            "locked_clocks":null,
            "locked_clock_step_mhz":null,
            "locked_clock_readback":false,
            "fans":[{"index":1,"min_percent":20,"max_percent":100,"manual":true,"restore_auto":true}],
            "temperature_limit_c":null,
            "capabilities":{"power.write":"untested"}
        })
    }

    fn stress_reply(&mut self, run_id: u64, terminal: bool) -> Value {
        let (workload, expected_min_work, _) = *self.runs.get(&run_id).unwrap();
        let binding = self.amd_binding();
        if !terminal {
            return json!({
                "run_id": run_id,
                "binding": binding,
                "simulated": self.sim,
                "workload": workload,
                "expected_min_work": expected_min_work,
                "completed_work": 0,
                "data_errors": 0,
                "termination_reason": null,
                "vram_gib_s": null,
                "interconnect_gb_s": null,
                "backend": if self.sim { "simulator" } else { "vulkan_hardware" },
                "measurement": null,
                "passed": false
            });
        }
        let completed_work = if self.stress_fault == StressFault::InsufficientWork {
            expected_min_work.saturating_sub(1).max(1)
        } else {
            expected_min_work
        };
        let bytes = completed_work * 8;
        let elapsed_ns = 1_000_000u64;
        let (backend, data_errors, vram_gib_s, interconnect_gb_s, measurement, passed) = match self
            .stress_fault
        {
            StressFault::BackendSimulator => ("simulator", 0, None, None, Value::Null, true),
            StressFault::BackendVulkanSoftware => {
                let sample = BandwidthSample {
                    bytes,
                    elapsed_ns,
                    time_basis: match workload {
                        StressWorkload::Vram => BandwidthTimeBasis::DeviceTimestamp,
                        StressWorkload::Interconnect => BandwidthTimeBasis::HostRoundTrip,
                    },
                };
                let rate = sample.rate(workload);
                (
                    "vulkan_software",
                    0,
                    (workload == StressWorkload::Vram).then_some(rate.unwrap()),
                    (workload == StressWorkload::Interconnect).then_some(rate.unwrap()),
                    serde_json::to_value(sample).unwrap(),
                    true,
                )
            }
            StressFault::DataErrors => ("vulkan_hardware", 1, None, None, Value::Null, false),
            StressFault::InsufficientWork => ("vulkan_hardware", 0, None, None, Value::Null, false),
            StressFault::CrossWorkloadUnit => {
                ("vulkan_hardware", 0, None, Some(12.5), Value::Null, true)
            }
            StressFault::None | StressFault::PostStressGenerationDrift => {
                if self.stress_fault == StressFault::PostStressGenerationDrift {
                    self.amd_generation += 1;
                }
                if self.sim {
                    ("simulator", 0, None, None, Value::Null, true)
                } else {
                    let sample = BandwidthSample {
                        bytes,
                        elapsed_ns,
                        time_basis: match workload {
                            StressWorkload::Vram => BandwidthTimeBasis::DeviceTimestamp,
                            StressWorkload::Interconnect => BandwidthTimeBasis::HostRoundTrip,
                        },
                    };
                    let rate = sample.rate(workload).unwrap();
                    (
                        "vulkan_hardware",
                        0,
                        (workload == StressWorkload::Vram).then_some(rate),
                        (workload == StressWorkload::Interconnect).then_some(rate),
                        serde_json::to_value(sample).unwrap(),
                        true,
                    )
                }
            }
            StressFault::PollTimeout => unreachable!("timeout stays non-terminal"),
        };
        json!({
            "run_id": run_id,
            "binding": binding,
            "simulated": self.sim,
            "workload": workload,
            "expected_min_work": expected_min_work,
            "completed_work": completed_work,
            "data_errors": data_errors,
            "termination_reason": "completed",
            "vram_gib_s": vram_gib_s,
            "interconnect_gb_s": interconnect_gb_s,
            "backend": backend,
            "measurement": measurement,
            "passed": passed
        })
    }

    fn reply(&mut self, request: &Request) -> Result<Value, RpcError> {
        let p = &request.params;
        let mode = if self.sim { "sim" } else { "nvml" };
        match request.method.as_str() {
            "whoami" => Ok(json!({
                "sim_mode": self.sim,
                "can_write": self.can_write,
                "effective_role": if self.can_write { "administrator" } else { "monitor" }
            })),
            "gpu.inventory" | "gpu.observations" => {
                let with_readings = request.method == "gpu.observations";
                let filter = p.get("device").and_then(Value::as_str);
                let mut devices = Vec::new();
                if self.include_nv && filter.is_none_or(|d| d == PRIMARY) {
                    devices.push(json!({
                        "binding": self.nv_binding(PRIMARY, UUID, 1),
                        "provider": self.nv_provider(),
                        "readings": if with_readings { self.nv_readings(PRIMARY, UUID) } else { json!([]) }
                    }));
                }
                if self.include_second_nv && filter.is_none_or(|d| d == SECONDARY) {
                    devices.push(json!({
                        "binding": self.nv_binding(SECONDARY, "GPU-00000000-0000-4000-8000-00000000000b", 2),
                        "provider": self.nv_provider(),
                        "readings": if with_readings { self.nv_readings(SECONDARY, "GPU-00000000-0000-4000-8000-00000000000b") } else { json!([]) }
                    }));
                }
                if self.include_amd && filter.is_none_or(|d| d == self.amd_bdf()) {
                    devices.push(json!({
                        "binding": self.amd_binding(),
                        "provider": self.amd_provider(),
                        "readings": if with_readings { self.amd_readings() } else { json!([]) }
                    }));
                }
                if devices.is_empty() {
                    if let Some(bdf) = filter {
                        return Err(RpcError::new(-32005, format!("GPU {bdf} is absent")));
                    }
                }
                Ok(json!({"simulated": self.sim, "devices": devices}))
            }
            "probe-caps" => {
                self.probe_caps_calls += 1;
                if !self.include_nv {
                    return Err(RpcError::new(-32001, "NVML backend unavailable"));
                }
                let filter = p.get("device").and_then(Value::as_str);
                let mut cards = Vec::new();
                if filter.is_none_or(|d| d == PRIMARY) {
                    cards.push(self.nv_cap(PRIMARY, UUID));
                }
                if self.include_second_nv && filter.is_none_or(|d| d == SECONDARY) {
                    cards.push(self.nv_cap(SECONDARY, "GPU-00000000-0000-4000-8000-00000000000b"));
                }
                Ok(json!({"mode": mode, "devices": cards}))
            }
            "amd.tuning.read" => {
                if self.amd_tuning_read_unsupported {
                    return Err(RpcError::new(
                        -32004,
                        "physical AMD tuning read is unavailable",
                    ));
                }
                Ok(self.amd_tuning_state())
            }
            "amd.tuning.write" => {
                self.amd_write_calls += 1;
                let parsed: AmdTuningWrite = serde_json::from_value(p.clone()).unwrap();
                parsed.validate().unwrap();
                match self.amd_write_mode {
                    AmdWriteMode::RejectUnsupported => Err(RpcError::new(
                        -32004,
                        "physical AMD tuning writes are unavailable",
                    )),
                    AmdWriteMode::AcceptUnexpectedOk => Ok(self.amd_tuning_state()),
                    AmdWriteMode::RejectInvalidParams => {
                        Err(RpcError::new(-32602, "invalid params"))
                    }
                    AmdWriteMode::RejectPermission => {
                        Err(RpcError::new(-32003, "write requires administrator"))
                    }
                }
            }
            "stress.start" => {
                self.stress_start_calls += 1;
                let plan: StressPlan = serde_json::from_value(p.clone()).unwrap();
                plan.validate().unwrap();
                let id = self.next_run_id;
                self.next_run_id += 1;
                self.runs
                    .insert(id, (plan.workload, plan.expected_min_work, 0));
                Ok(self.stress_reply(id, false))
            }
            "stress.status" => {
                let run_id = p["run_id"].as_u64().unwrap();
                let polls = &mut self.runs.get_mut(&run_id).unwrap().2;
                *polls += 1;
                let terminal = self.stress_fault != StressFault::PollTimeout;
                Ok(self.stress_reply(run_id, terminal))
            }
            "stress.cancel" => {
                self.stress_cancel_calls += 1;
                let run_id = p["run_id"].as_u64().unwrap();
                Ok(self.stress_reply(run_id, false))
            }
            "status" => {
                assert_eq!(p["device"], PRIMARY);
                Ok(json!({
                    "mode": mode,
                    "sleeping": false,
                    "devices": [{
                        "identity": self.nv_cap(PRIMARY, UUID)["identity"],
                        "settings": [
                            {"kind":"power_limit","mw":self.nv_power},
                            {"kind":"fan","index":1,"percent":self.nv_fan}
                        ],
                        "pending_transaction": self.nv_tx,
                        "maintenance": false,
                        "diagnostics": []
                    }],
                    "telemetry":{"bus_epoch":1,"frame_seq":12,"published_at_mono_ns":self.now,"samples":[]}
                }))
            }
            "watchdog-status" => {
                if !self.sim && p["device"] == PRIMARY && self.nv_tx.is_some() {
                    self.now += 5_000_000_000;
                    if self.now >= self.deadline {
                        self.nv_power = ORIGINAL;
                        self.nv_tx = None;
                    }
                }
                let active = self.nv_tx.is_some() && p["device"] == PRIMARY;
                Ok(json!({
                    "device": p["device"],
                    "observed_mono_ns": self.now,
                    "transaction": if active { self.nv_tx.clone() } else { None },
                    "phase": active.then_some("pending"),
                    "deadline_mono_ns": active.then_some(self.deadline),
                    "remaining_ms": active.then_some(self.deadline.saturating_sub(self.now).div_ceil(1_000_000))
                }))
            }
            "scan-status" => Ok(json!({
                "device":p["device"],"job_id":null,"phase":"idle","limits":ScanLimits::default(),
                "anchor":null,"voltage_mv":null,"frequency_mhz":null,"quantum_mhz":null,"anchors":[],
                "confidence_pct":null,"restored":false,"reason":null,"curve":null
            })),
            "bootguard-status" => Ok(json!({
                "device":PRIMARY,"startup_profile":null,"maintenance":false,
                "pending_transaction":null,"inhibited":false
            })),
            "safeguard-detail" => Ok(json!({
                "device":PRIMARY,"connectors":[],"device_min_mw":100000,"default_mw":180000,
                "protection_ceiling_mw":null,"acknowledged":false,"events":[]
            })),
            "apply" => {
                self.nv_apply_calls += 1;
                self.nv_tx = Some(p["transaction"].as_str().unwrap().to_owned());
                self.deadline = self.now + 15_000_000_000;
                self.nv_power = ORIGINAL - 1000;
                Ok(json!({
                    "transaction": self.nv_tx,
                    "bdf": PRIMARY,
                    "outcome": "applied",
                    "restored": 0,
                    "required": 1,
                    "pending_confirmation": true,
                    "steps": [{
                        "requested": p["settings"][0],
                        "before": {"kind":"power_limit","mw":ORIGINAL},
                        "readback": p["settings"][0],
                        "restored": false,
                        "attempted": true,
                        "detail": "applied"
                    }]
                }))
            }
            "sim-inject" => {
                let fault: SimFault = serde_json::from_value(p["fault"].clone()).unwrap();
                match fault {
                    SimFault::Advance { ms } => {
                        self.now += ms * 1_000_000;
                        if self.now >= self.deadline {
                            self.nv_tx = None;
                            self.nv_power = ORIGINAL;
                        }
                    }
                    SimFault::ExternalWrite {
                        setting: Setting::Fan { index: 1, percent },
                    } => self.nv_fan = percent,
                    _ => panic!("unexpected sim fault {fault:?}"),
                }
                Ok(json!({"injected":true}))
            }
            "fan" if p["op"] == "status" => Ok(json!({
                "device": PRIMARY,
                "settings": [{"kind":"fan","index":1,"percent":self.nv_fan}],
                "active": [],
                "saved": [],
                "owners": []
            })),
            "fan" if p["op"] == "auto" => Err(RpcError::new(
                -32009,
                "fan is under external manual control",
            )),
            other => panic!("unexpected method {other}"),
        }
    }
}

async fn run_v04(mut fixture: V04Fixture, opts: Options) -> (AcceptanceReport, V04Fixture) {
    let (session, mut peer) = Session::pair();
    let server = async {
        while let Some(bytes) = read_frame(&mut peer).await.unwrap() {
            let request: Request = serde_json::from_slice(&bytes).unwrap();
            let response = match fixture.reply(&request) {
                Ok(v) => Response::ok(request.id, v),
                Err(e) => Response::error(Some(request.id), e),
            };
            write_frame(&mut peer, &response).await.unwrap();
        }
        fixture
    };
    let (report, fixture) = tokio::join!(evaluate(&opts, Ok(session)), server);
    assert_redacted(&report, &[]);
    (report, fixture)
}

#[tokio::test]
async fn amd_hardware_passes_all_seven_steps_without_nvml_or_uuid() {
    let (report, f) = run_v04(
        V04Fixture::amd_hardware(),
        default_opts(AcceptanceMode::Hardware, None),
    )
    .await;
    assert!(report.passed, "{report:?}");
    assert_eq!(report.profile, Some(AcceptanceProfile::AmdV04));
    assert_eq!(report.reversible_trial_secs, 0);
    assert_eq!(f.probe_caps_calls, 0);
    assert_eq!(f.amd_write_calls, 1);
    assert_eq!(f.stress_start_calls, 2);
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
                "amd_tuning_read",
                StepOutcome::Passed,
                "tuning_read_verified"
            ),
            (
                "amd_write_rejection",
                StepOutcome::Passed,
                "physical_write_rejected"
            ),
            ("stress_vram", StepOutcome::Passed, "vram_workload_verified"),
            (
                "stress_interconnect",
                StepOutcome::Passed,
                "interconnect_workload_verified"
            ),
        ]
    );
}

#[tokio::test]
async fn amd_tuning_read_unsupported_continues_steps_4_to_6_without_false_pass() {
    let mut fixture = V04Fixture::amd_hardware();
    fixture.amd_tuning_read_unsupported = true;
    let (report, f) = run_v04(fixture, default_opts(AcceptanceMode::Hardware, None)).await;
    assert!(!report.passed);
    assert_eq!(report.profile, Some(AcceptanceProfile::AmdV04));
    assert_eq!(report.steps[3].outcome, StepOutcome::Unsupported);
    assert_eq!(report.steps[3].reason, "amd_tuning_read_unsupported");
    assert_eq!(report.steps[4].outcome, StepOutcome::Passed);
    assert_eq!(report.steps[4].reason, "physical_write_rejected");
    assert_eq!(report.steps[5].outcome, StepOutcome::Passed);
    assert_eq!(report.steps[6].outcome, StepOutcome::Passed);
    assert_eq!(f.amd_write_calls, 1);
    assert_eq!(f.stress_start_calls, 2);
}

#[tokio::test]
async fn amd_write_rejection_rejects_unexpected_ok_and_invalid_params_code() {
    let mut ok_fixture = V04Fixture::amd_hardware();
    ok_fixture.amd_write_mode = AmdWriteMode::AcceptUnexpectedOk;
    let (report, f) = run_v04(ok_fixture, default_opts(AcceptanceMode::Hardware, None)).await;
    assert!(!report.passed);
    assert_eq!(report.steps[4].outcome, StepOutcome::Failed);
    assert_eq!(report.steps[4].reason, "unexpected_physical_write_accepted");
    assert_eq!(report.steps[5].outcome, StepOutcome::Skipped);
    assert_eq!(f.stress_start_calls, 0);

    let mut invalid_fixture = V04Fixture::amd_hardware();
    invalid_fixture.amd_write_mode = AmdWriteMode::RejectInvalidParams;
    let (report, f) = run_v04(
        invalid_fixture,
        default_opts(AcceptanceMode::Hardware, None),
    )
    .await;
    assert!(!report.passed);
    assert_eq!(report.steps[4].outcome, StepOutcome::Failed);
    assert_eq!(report.steps[4].reason, "unexpected_write_rejection_code");
    assert_eq!(report.steps[5].outcome, StepOutcome::Skipped);
    assert_eq!(f.stress_start_calls, 0);

    let mut monitor_ro = V04Fixture::amd_hardware();
    monitor_ro.can_write = false;
    monitor_ro.amd_write_mode = AmdWriteMode::RejectPermission;
    let mut ro_opts = default_opts(AcceptanceMode::Hardware, None);
    ro_opts.readonly = true;
    let (report, f) = run_v04(monitor_ro, ro_opts).await;
    assert!(report.passed, "{report:?}");
    assert_eq!(report.profile, Some(AcceptanceProfile::V04Readonly));
    assert_eq!(report.reversible_trial_secs, 0);
    assert_eq!(report.steps.len(), 5);
    assert_eq!(report.steps[4].outcome, StepOutcome::Passed);
    assert_eq!(report.steps[4].reason, "monitor_write_denied");
    assert_eq!(f.stress_start_calls, 0);

    let mut monitor_full = V04Fixture::amd_hardware();
    monitor_full.can_write = false;
    let (report, f) = run_v04(monitor_full, default_opts(AcceptanceMode::Hardware, None)).await;
    assert!(!report.passed);
    assert_eq!(report.steps[4].outcome, StepOutcome::Failed);
    assert_eq!(report.steps[4].reason, "permission_denied");
    assert_eq!(f.amd_write_calls, 0);
    assert_eq!(f.stress_start_calls, 0);
}

#[tokio::test]
async fn amd_stress_enforces_hardware_backend_zero_errors_work_floor_and_units() {
    for (fault, expected_reason) in [
        (StressFault::BackendSimulator, "unexpected_compute_backend"),
        (
            StressFault::BackendVulkanSoftware,
            "unexpected_compute_backend",
        ),
        (StressFault::DataErrors, "stress_data_mismatch"),
        (StressFault::InsufficientWork, "insufficient_work"),
        (StressFault::CrossWorkloadUnit, "bandwidth_unit_mismatch"),
        (
            StressFault::PostStressGenerationDrift,
            "device_identity_changed",
        ),
    ] {
        let mut fixture = V04Fixture::amd_hardware();
        fixture.stress_fault = fault;
        let (report, f) = run_v04(fixture, default_opts(AcceptanceMode::Hardware, None)).await;
        assert!(!report.passed);
        assert_eq!(report.steps[5].outcome, StepOutcome::Failed);
        assert_eq!(report.steps[5].reason, expected_reason);
        assert_eq!(report.steps[6].outcome, StepOutcome::Skipped);
        assert_eq!(f.stress_start_calls, 1);
    }

    let mut timeout_fixture = V04Fixture::amd_hardware();
    timeout_fixture.stress_fault = StressFault::PollTimeout;
    let mut opts = default_opts(AcceptanceMode::Hardware, None);
    opts.stress_timeout_ms = 10;
    let (report, f) = run_v04(timeout_fixture, opts).await;
    assert!(!report.passed);
    assert_eq!(report.steps[5].outcome, StepOutcome::Failed);
    assert_eq!(report.steps[5].reason, "stress_timed_out");
    assert_eq!(report.steps[6].outcome, StepOutcome::Skipped);
    assert_eq!(f.stress_cancel_calls, 1);
}

#[tokio::test]
async fn mixed_nv_and_amd_hardware_requires_explicit_device_and_routes_by_vendor() {
    let (report, f) = run_v04(
        V04Fixture::mixed_hardware(),
        default_opts(AcceptanceMode::Hardware, None),
    )
    .await;
    assert!(!report.passed);
    assert_legacy_five_keys(&report);
    assert_eq!(report.steps[1].outcome, StepOutcome::Failed);
    assert_eq!(report.steps[1].reason, "device_selection_required");
    assert_eq!(f.nv_apply_calls, 0);
    assert_eq!(f.amd_write_calls, 0);

    let (report, f) = run_v04(
        V04Fixture::mixed_hardware(),
        default_opts(AcceptanceMode::Hardware, Some(AMD_HW.parse().unwrap())),
    )
    .await;
    assert!(report.passed, "{report:?}");
    assert_eq!(report.profile, Some(AcceptanceProfile::AmdV04));
    assert_eq!(report.steps.len(), 7);
    assert_eq!(f.probe_caps_calls, 0);

    let (report, f) = run_v04(
        V04Fixture::mixed_hardware(),
        default_opts(AcceptanceMode::Hardware, Some(PRIMARY.parse().unwrap())),
    )
    .await;
    assert!(report.passed, "{report:?}");
    assert_legacy_five_keys(&report);
    assert_eq!(report.steps.len(), 6);
    assert_eq!(f.nv_apply_calls, 1);

    let mut ro_nv = default_opts(AcceptanceMode::Hardware, Some(PRIMARY.parse().unwrap()));
    ro_nv.readonly = true;
    let (report, f) = run_v04(V04Fixture::mixed_hardware(), ro_nv).await;
    assert!(report.passed, "{report:?}");
    assert_eq!(report.profile, Some(AcceptanceProfile::V04Readonly));
    assert_eq!(report.reversible_trial_secs, 0);
    assert_eq!(report.steps.len(), 5);
    assert_eq!(f.nv_apply_calls, 0);
    assert_eq!(f.amd_write_calls, 0);

    let (report, f) = run_v04(
        V04Fixture::mixed_hardware(),
        default_opts(AcceptanceMode::Hardware, Some(ABSENT.parse().unwrap())),
    )
    .await;
    assert!(!report.passed);
    assert_eq!(report.steps[1].outcome, StepOutcome::Failed);
    assert_eq!(report.steps[1].reason, "selected_device_missing");
    assert_eq!(f.nv_apply_calls, 0);
    assert_eq!(f.amd_write_calls, 0);
}

#[tokio::test]
async fn sim_mode_amd_never_mutates_sim_amd_and_default_sim_keeps_primary_nv() {
    let (report, f) = run_v04(
        V04Fixture::full_sim(),
        default_opts(AcceptanceMode::Sim, None),
    )
    .await;
    assert!(report.passed, "{report:?}");
    assert_legacy_five_keys(&report);
    assert_eq!(report.steps.len(), 6);
    assert_eq!(f.nv_apply_calls, 1);
    assert_eq!(f.amd_write_calls, 0);

    let (report, f) = run_v04(
        V04Fixture::full_sim(),
        default_opts(AcceptanceMode::Sim, Some(AMD_SIM.parse().unwrap())),
    )
    .await;
    assert!(!report.passed);
    assert_eq!(report.profile, Some(AcceptanceProfile::AmdV04));
    assert_eq!(report.steps.len(), 7);
    assert_eq!(report.steps[3].outcome, StepOutcome::Passed);
    assert_eq!(report.steps[4].outcome, StepOutcome::Unsupported);
    assert_eq!(report.steps[4].reason, "simulated_amd_write_enabled");
    assert_eq!(report.steps[5].outcome, StepOutcome::Passed);
    assert_eq!(report.steps[6].outcome, StepOutcome::Passed);
    assert_eq!(f.amd_write_calls, 0);

    let mut ro_sim_amd = default_opts(AcceptanceMode::Sim, Some(AMD_SIM.parse().unwrap()));
    ro_sim_amd.readonly = true;
    let (report, f) = run_v04(V04Fixture::full_sim(), ro_sim_amd).await;
    assert!(!report.passed);
    assert_eq!(report.profile, Some(AcceptanceProfile::V04Readonly));
    assert_eq!(report.steps.len(), 5);
    assert_eq!(report.steps[3].outcome, StepOutcome::Passed);
    assert_eq!(report.steps[4].outcome, StepOutcome::Unsupported);
    assert_eq!(report.steps[4].reason, "simulated_amd_write_enabled");
    assert_eq!(f.amd_write_calls, 0);
    assert_eq!(f.stress_start_calls, 0);
}
