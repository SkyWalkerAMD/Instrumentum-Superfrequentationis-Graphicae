use super::*;
use serde_json::json;

const PRIMARY: &str = "0000:21:00.0";
const UUID: &str = "GPU-00000000-0000-4000-8000-00000000000a";
const ORIGINAL: u32 = 177_000;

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
                    cards.insert(0, self.cap("0000:42:00.0", "private-secondary"));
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
    let opts = Options {
        mode: AcceptanceMode::Hardware,
        device: Some(selected.clone()),
        seconds: 15,
    };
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
        write_frame(&mut peer, &Response::ok(request.id, json!({"mode":"nvml","devices":[Fixture::new(Fault::PhysicalSingle).cap(PRIMARY,UUID)]}))).await.unwrap();
    };
    let (result, ()) = tokio::join!(probe(&mut session, &opts), serve);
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
    let opts = Options {
        mode,
        device: None,
        seconds: 15,
    };
    let (report, fixture) = tokio::join!(evaluate(&opts, Ok(session)), server);
    let bytes = serde_json::to_string(&report).unwrap();
    for forbidden in [
        PRIMARY,
        UUID,
        "private",
        "/run",
        "pci",
        "daemon_error_message",
    ] {
        assert!(!bytes.contains(forbidden), "{bytes}");
    }
    (report, fixture)
}

#[tokio::test]
async fn sim_verifies_live_journal_write_expiry_and_external_owner_and_restores_both_settings() {
    let (report, f) = exercise(Fault::None, AcceptanceMode::Sim).await;
    assert!(report.passed, "{report:?}");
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
        assert_eq!(r.steps[step].reason, reason);
        assert!(f.tx.is_none());
        assert!(!f.checked_external);
    }
    let (r, f) = exercise(Fault::PhysicalSingle, AcceptanceMode::Hardware).await;
    assert!(!r.passed);
    assert_eq!(r.steps[4].outcome, StepOutcome::Passed);
    assert_eq!(r.steps[5].outcome, StepOutcome::Unsupported);
    assert_eq!(r.steps[5].reason, "external_fan_not_observed");
    assert_eq!(f.injections, 0);
    let (r, f) = exercise(Fault::PhysicalExternalFan, AcceptanceMode::Hardware).await;
    assert!(r.passed, "{r:?}");
    assert!(f.checked_external);
    assert_eq!(f.fan, Some(77));
    assert_eq!(f.injections, 0);
}
