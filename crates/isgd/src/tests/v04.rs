use super::desktop::{call, open_connection, worker_poll};
use super::*;
use serde::de::DeserializeOwned;
use serde_json::json;
use std::sync::Arc;
use tokio::{
    net::UnixStream,
    sync::{mpsc, oneshot, watch},
};

#[path = "sim_amd.rs"]
mod sim_amd;

const LARGE_GENERATION: u64 = (1 << 53) + 1;

struct RpcWorker {
    tx: ipc::Control,
    frames: watch::Receiver<Option<Arc<ipc::Publication>>>,
    worker: thread::JoinHandle<()>,
}

impl RpcWorker {
    async fn start(service: service::Service) -> Self {
        let (tx, rx) = mpsc::channel(32);
        let (publish, frames) = watch::channel(None);
        let (state, _) = watch::channel((service.bus.epoch(), false));
        let (ready, initialized) = oneshot::channel();
        let worker = thread::spawn(move || ipc::worker(service, rx, publish, state, ready));
        initialized.await.unwrap();
        Self { tx, frames, worker }
    }

    fn monitor(&self) -> UnixStream {
        open_connection(&self.tx, &self.frames, None)
    }

    fn admin(&self) -> UnixStream {
        open_connection(
            &self.tx,
            &self.frames,
            Some(nix::unistd::getegid().as_raw()),
        )
    }

    fn admin_with_handle(&self) -> (UnixStream, tokio::task::JoinHandle<std::io::Result<()>>) {
        let (client, peer) = UnixStream::pair().unwrap();
        let handle = tokio::spawn(ipc::connection(
            peer,
            Some(nix::unistd::getegid().as_raw()),
            self.tx.clone(),
            self.frames.clone(),
        ));
        (client, handle)
    }

    async fn queued_monitor(&self, method: &str, params: Value) -> IsgResult<Value> {
        let (reply, answer) = oneshot::channel();
        self.tx
            .send(ipc::Work::Request(
                Box::new(ipc::Method::V04(decode(method, params))),
                false,
                reply,
            ))
            .await
            .unwrap();
        answer.await.unwrap().map(|answer| match answer {
            ipc::Answer::Json(value) => value,
            ipc::Answer::Snapshot(_) => panic!("unexpected snapshot from {method}"),
        })
    }

    async fn stop(self) {
        let (reply, stopped) = oneshot::channel();
        self.tx.send(ipc::Work::Shutdown(reply)).await.unwrap();
        assert!(stopped.await.unwrap().unwrap());
        self.worker.join().unwrap();
    }
}

fn offline_service(root: &Path, sim: bool) -> service::Service {
    let mut opts = Options::try_parse_from(["isgd"]).unwrap();
    opts.state_dir = root.join("state");
    opts.sim = sim;
    opts.sim_socket = root.join("absent-equipment.sock");
    let store = ConfigStore::open(&opts.state_dir).unwrap();
    service::Service::new(opts, store).unwrap()
}

fn decode(method: &str, params: Value) -> V04Command {
    V04Command::decode(&Request {
        jsonrpc: "2.0".into(),
        id: 7,
        method: method.into(),
        params,
    })
    .unwrap()
    .unwrap()
}

async fn result<T: DeserializeOwned>(s: &mut UnixStream, method: &str, params: Value) -> T {
    let mut reply = call(s, method, params).await;
    assert!(reply.get("result").is_some(), "{method}: {reply}");
    serde_json::from_value(reply["result"].take()).unwrap()
}

async fn error(s: &mut UnixStream, method: &str, params: Value, code: i32) {
    let reply = call(s, method, params).await;
    assert_eq!(reply["error"]["code"], code, "{method}: {reply}");
}

async fn observations(s: &mut UnixStream, device: Option<PciBdf>) -> GpuObservations {
    let query = GpuQuery {
        device,
        require_sim: true,
    };
    let mut inventory: GpuObservations = result(s, "gpu.inventory", json!(query)).await;
    query.validate_response(&inventory).unwrap();
    for row in &mut inventory.devices {
        assert!(row.readings.is_empty());
        let selected = GpuQuery {
            device: Some(row.binding.bdf.clone()),
            require_sim: true,
        };
        let observed: GpuObservations = result(s, "gpu.observations", json!(selected)).await;
        selected.validate_response(&observed).unwrap();
        let [gpu]: [GpuObservation; 1] = observed.devices.try_into().expect("one selected GPU");
        assert_eq!(gpu.binding, row.binding);
        assert_eq!(gpu.provider, row.provider);
        row.readings = gpu.readings;
    }
    inventory
}

fn binding_query(binding: &GpuBinding) -> Value {
    json!({"binding":binding,"require_sim":true})
}

fn vf_edit(binding: &GpuBinding) -> Value {
    json!({"binding":binding,"domain":"graphics","points":[{"index":7,"offset_mhz":15}],"require_sim":true})
}

fn stress_plan(binding: &GpuBinding) -> Value {
    json!({"binding":binding,"workload":"vram","expected_min_work":65536,"timeout_ms":3000,"seed":19,"require_sim":true})
}

fn lookup(binding: &GpuBinding, id: u64) -> Value {
    json!({"binding":binding,"run_id":id,"require_sim":true})
}

fn write_requests(
    nv: &GpuBinding,
    amd: &GpuBinding,
    tuning: &AmdTuning,
    id: u64,
) -> [(&'static str, Value); 4] {
    [
        ("stress.start", stress_plan(nv)),
        ("stress.cancel", lookup(nv, id)),
        ("vf.write", vf_edit(nv)),
        (
            "amd.tuning.write",
            json!({"binding":amd,"tuning":tuning,"require_sim":true}),
        ),
    ]
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn nvidia_framed_vf_read_write_readback_and_replacement() {
    let rig = Rig::new();
    let rpc = RpcWorker::start(rig.open()).await;
    let mut monitor = rpc.monitor();
    let mut admin = rpc.admin();
    let inventory = observations(&mut monitor, Some(a())).await;
    assert_eq!(inventory.devices.len(), 1);
    let device = &inventory.devices[0];
    assert_eq!(device.binding.vendor, GpuVendor::Nvidia);
    assert!(!device.readings.is_empty());
    let nv = &device.binding;
    let before: VfResult = result(&mut monitor, "vf.read", binding_query(nv)).await;
    assert!(before.simulated);
    assert_eq!(before.binding, *nv);
    assert_eq!(
        (before.domain, before.table),
        (VfDomain::Graphics, VfTable::Current)
    );
    let cached: VfResult = result(&mut monitor, "vf.read", binding_query(nv)).await;
    assert!(cached.cached);
    assert_eq!(cached.curve, before.curve);

    let mut expected = before.curve;
    assert_ne!(expected.points[7].offset_mhz, 15.0);
    expected.points[7].offset_mhz = 15.0;
    let verified: VfResult = result(&mut admin, "vf.write", vf_edit(nv)).await;
    assert_eq!(verified.binding, *nv);
    assert!(verified.simulated && !verified.cached);
    assert_eq!(verified.curve, expected);
    let _: Value = result(
        &mut admin,
        "sim-inject",
        json!({"device":a(),"fault":{"kind":"advance","ms":2001}}),
    )
    .await;
    let fresh: VfResult = result(&mut monitor, "vf.read", binding_query(nv)).await;
    assert!(!fresh.cached);
    assert!(fresh.sampled_at_ns > verified.sampled_at_ns);
    assert_eq!(fresh.curve, expected);

    let _: Value = result(
        &mut admin,
        "sim-inject",
        json!({"device":a(),"fault":{"kind":"replace_device","uuid":"SIM-NV-REPLACEMENT"}}),
    )
    .await;
    let next = observations(&mut monitor, Some(a())).await;
    assert_eq!(next.devices.len(), 1);
    let replacement = &next.devices[0].binding;
    assert_eq!(replacement.bdf, nv.bdf);
    assert_eq!(replacement.uuid.as_deref(), Some("SIM-NV-REPLACEMENT"));
    assert_ne!(replacement.generation, nv.generation);
    error(&mut monitor, "vf.read", binding_query(nv), -32010).await;
    error(&mut admin, "vf.write", vf_edit(nv), -32010).await;
    let current: VfResult = result(&mut monitor, "vf.read", binding_query(replacement)).await;
    assert_eq!(current.binding, *replacement);
    rpc.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn amd_framed_tuning_without_nv_equipment_rejects_retired_generation() {
    let dir = tempfile::tempdir().unwrap();
    let mut service = offline_service(dir.path(), true);
    service.gpu04.new_epoch(LARGE_GENERATION);
    let rpc = RpcWorker::start(service).await;
    let mut monitor = rpc.monitor();
    let mut admin = rpc.admin();
    let inventory: GpuObservations = result(
        &mut monitor,
        "gpu.observations",
        json!({"require_sim":true}),
    )
    .await;
    inventory.validate().unwrap();
    assert!(inventory.simulated);
    assert_eq!(inventory.devices.len(), 1);
    let device = &inventory.devices[0];
    let amd = &device.binding;
    assert_eq!(amd.vendor, GpuVendor::Amd);
    assert_eq!(amd.generation, LARGE_GENERATION);
    assert!(device
        .readings
        .iter()
        .any(|r| r.status == SampleStatus::Ok && r.value == Some(0.0)));
    assert!(device
        .readings
        .iter()
        .any(|r| r.status == SampleStatus::Unsupported && r.value.is_none()));
    let before: AmdTuningState = result(&mut monitor, "amd.tuning.read", binding_query(amd)).await;
    assert_eq!(before.binding, *amd);
    assert!(before.simulated);
    let mut tuning = before.tuning;
    tuning.core_min_mhz = 800;
    tuning.core_max_mhz = 2200;
    tuning.voltage_offset_mv = -35;
    tuning.fan_curve[1].duty_percent = 30;
    let candidate = json!({"binding":amd,"require_sim":true,"tuning":tuning});
    let written: AmdTuningState = result(&mut admin, "amd.tuning.write", candidate.clone()).await;
    assert_eq!(written.tuning, tuning);
    assert_eq!(written.capabilities, before.capabilities);
    let mut invalid = candidate.clone();
    invalid["tuning"]["voltage_offset_mv"] = json!(-34);
    error(&mut admin, "amd.tuning.write", invalid, -32602).await;
    let readback: AmdTuningState =
        result(&mut monitor, "amd.tuning.read", binding_query(amd)).await;
    assert_eq!(readback, written);
    let selected = observations(&mut monitor, Some(amd.bdf.clone())).await;
    assert_eq!(selected.devices[0].binding, *amd);
    assert!(selected.devices[0]
        .readings
        .iter()
        .any(|r| r.key.metric == "configured_voltage_offset"
            && r.key.unit == "mV"
            && r.value == Some(-35.0)));
    rpc.stop().await;

    // These adjacent generations would compare equal if decoded through binary64.
    let mut service = offline_service(dir.path(), true);
    service.gpu04.new_epoch(LARGE_GENERATION - 1);
    let next = RpcWorker::start(service).await;
    let mut monitor = next.monitor();
    let mut admin = next.admin();
    let inventory = observations(&mut monitor, Some(amd.bdf.clone())).await;
    let replacement = &inventory.devices[0].binding;
    assert_eq!(replacement.uuid, amd.uuid);
    assert_eq!(replacement.generation, LARGE_GENERATION - 1);
    error(&mut monitor, "amd.tuning.read", binding_query(amd), -32010).await;
    error(&mut admin, "amd.tuning.write", candidate, -32010).await;
    let current: AmdTuningState =
        result(&mut monitor, "amd.tuning.read", binding_query(replacement)).await;
    assert_eq!(current.binding, *replacement);
    assert_ne!(current.tuning, tuning);
    next.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn framed_stress_authorization_validation_large_ids_and_legacy_isolation() {
    let rig = Rig::new();
    let rpc = RpcWorker::start(rig.open()).await;
    let mut monitor = rpc.monitor();
    let inventory = observations(&mut monitor, None).await;
    let nv = &inventory
        .devices
        .iter()
        .find(|d| d.binding.bdf == a())
        .unwrap()
        .binding;
    let amd = &inventory
        .devices
        .iter()
        .find(|d| d.binding.vendor == GpuVendor::Amd)
        .unwrap()
        .binding;
    let baseline: VfResult = result(&mut monitor, "vf.read", binding_query(nv)).await;
    let state: AmdTuningState = result(&mut monitor, "amd.tuning.read", binding_query(amd)).await;
    let settings: StatusResult = result(&mut monitor, "status", json!({"device":a()})).await;
    let writes = rig.observed()["writes"].clone();
    for (method, params) in write_requests(nv, amd, &state.tuning, u64::MAX) {
        assert_eq!(
            rpc.queued_monitor(method, params.clone())
                .await
                .unwrap_err()
                .kind,
            ErrorKind::Permission,
            "{method}"
        );
        if !nix::unistd::geteuid().is_root() {
            error(&mut monitor, method, params, -32003).await;
        }
    }
    for (method, params) in [
        ("gpu.inventory", json!({"device":a(),"require_sim":true})),
        ("gpu.observations", json!({"device":a(),"require_sim":true})),
        ("vf.read", binding_query(nv)),
        ("amd.tuning.read", binding_query(amd)),
    ] {
        assert!(rpc.queued_monitor(method, params).await.is_ok(), "{method}");
    }
    let mut admin = rpc.admin();
    for (field, value) in [
        ("passed", json!(true)),
        ("worker_path", json!("fixture-worker")),
        ("executable", json!("fixture-worker")),
        ("expected_min_work", json!(0)),
        ("expected_min_work", json!(MAX_EXPECTED_WORK + 1)),
        ("timeout_ms", json!(0)),
    ] {
        let mut params = stress_plan(nv);
        params[field] = value;
        error(&mut admin, "stress.start", params, -32602).await;
    }
    error(&mut monitor, "stress.status", lookup(nv, 0), -32602).await;
    error(&mut monitor, "stress.status", lookup(nv, u64::MAX), -32010).await;

    let started: StressStatus = result(&mut admin, "stress.start", stress_plan(nv)).await;
    drop(admin);
    assert!(started.simulated && started.run_id != 0);
    assert_eq!(started.binding, *nv);
    assert_eq!(started.expected_min_work, 65536);
    let job = lookup(nv, started.run_id);
    let request = Request {
        jsonrpc: "2.0".into(),
        id: u64::MAX - 2,
        method: "stress.status".into(),
        params: job.clone(),
    };
    write_frame(&mut monitor, &request).await.unwrap();
    let bytes = tokio::time::timeout(Duration::from_secs(5), read_frame(&mut monitor))
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    let reply: SuccessResponse = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(reply.id, request.id);
    let status: StressStatus = serde_json::from_value(reply.result).unwrap();
    assert_eq!(status.run_id, started.run_id);
    assert_eq!(status.binding, *nv);
    let visible = rpc
        .queued_monitor("stress.status", job.clone())
        .await
        .unwrap();
    assert_eq!(visible["run_id"].as_u64(), Some(started.run_id));
    assert_eq!(
        rpc.queued_monitor("stress.cancel", job.clone())
            .await
            .unwrap_err()
            .kind,
        ErrorKind::Permission
    );
    let mut admin = rpc.admin();
    error(
        &mut admin,
        "stress.cancel",
        lookup(amd, started.run_id),
        -32010,
    )
    .await;
    let stopped: StressStatus = result(&mut admin, "stress.cancel", job.clone()).await;
    assert_eq!(stopped.binding, *nv);
    assert_eq!(stopped.run_id, started.run_id);
    assert!(stopped.termination_reason.is_some());
    if let Some(reason) = status.termination_reason {
        assert_eq!(stopped.termination_reason, Some(reason));
    }
    let final_status: StressStatus = result(&mut monitor, "stress.status", job).await;
    assert_eq!(final_status, stopped);
    let after: VfResult = result(&mut monitor, "vf.read", binding_query(nv)).await;
    assert_eq!(after.curve, baseline.curve);
    assert_eq!(rig.observed()["writes"], writes);
    worker_poll(&rpc.tx).await;
    let legacy: StatusResult = result(&mut monitor, "status", json!({"device":a()})).await;
    assert_eq!(legacy.devices[0].settings, settings.devices[0].settings);
    assert!(!legacy.telemetry.samples.is_empty());
    let scan: ScanProgress = result(&mut monitor, "scan-status", json!({"device":a()})).await;
    assert_eq!(scan.phase, ScanPhase::Idle);
    assert!(scan.job_id.is_none());
    rpc.stop().await;
}

#[test]
fn hardware_service_rechecks_require_sim_on_every_gpu_request_before_backend_access() {
    let dir = tempfile::tempdir().unwrap();
    let mut service = offline_service(dir.path(), false);
    assert!(service.caps.is_empty() && service.gpu().is_err());
    let nv = GpuBinding {
        bdf: a(),
        uuid: Some("SIM-NV".into()),
        generation: LARGE_GENERATION,
        vendor: GpuVendor::Nvidia,
    };
    let fixture = isg_amdgpu::SimAmd::new(LARGE_GENERATION);
    let amd = fixture.binding();
    let state = fixture
        .read(&AmdTuningRead {
            binding: amd.clone(),
            require_sim: true,
        })
        .unwrap();
    let reads = [
        ("gpu.inventory", json!({"require_sim":true})),
        ("gpu.observations", json!({"require_sim":true})),
        ("vf.read", binding_query(&nv)),
        ("amd.tuning.read", binding_query(amd)),
        ("stress.status", lookup(&nv, u64::MAX)),
    ];
    for (method, params) in
        reads
            .into_iter()
            .chain(write_requests(&nv, amd, &state.tuning, u64::MAX))
    {
        let denial = service.dispatch_v04(decode(method, params)).unwrap_err();
        assert_eq!(denial.kind, ErrorKind::Permission, "{method}: {denial}");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn stress_status_and_cancel_remain_accessible_after_gpu_replacement_and_loss() {
    let rig = Rig::new();
    let mut service = rig.open();
    let (launch_tx, launch_rx) = std::sync::mpsc::channel();
    service
        .gpu04
        .stress
        .set_test_launcher(move |run_id, plan, simulated, run| {
            launch_tx.send((run_id, plan, simulated, run)).unwrap();
            Ok(())
        });
    let rpc = RpcWorker::start(service).await;
    let mut monitor = rpc.monitor();
    let mut admin = rpc.admin();
    let inventory = observations(&mut monitor, Some(a())).await;
    assert_eq!(inventory.devices.len(), 1);
    let nv = &inventory.devices[0].binding;

    // Post-poll GPU replacement preserves DeviceLost evidence on the original binding.
    let mut plan = stress_plan(nv);
    plan["timeout_ms"] = json!(10_000);
    let started: StressStatus = result(&mut admin, "stress.start", plan).await;
    let (run_id, launched_plan, simulated, run) = launch_rx.try_recv().unwrap();
    assert!(simulated);
    assert_eq!(run_id, started.run_id);
    assert_eq!(launched_plan.binding, *nv);
    run.event(WorkerEvent::Ready {
        run_id,
        binding: nv.clone(),
        backend: ComputeBackend::Simulator,
    });
    run.event(WorkerEvent::Progress {
        run_id,
        binding: nv.clone(),
        completed_work: 4096,
        data_errors: 0,
    });
    let running: StressStatus = result(&mut monitor, "stress.status", lookup(nv, run_id)).await;
    assert_eq!(running.termination_reason, None);
    assert_eq!(running.completed_work, 4096);
    assert!(!running.passed());

    let _: Value = result(
        &mut admin,
        "sim-inject",
        json!({"device": a(), "fault": {"kind": "replace_device", "uuid": "SIM-NV-REPLACEMENT"}}),
    )
    .await;
    worker_poll(&rpc.tx).await;

    let lost: StressStatus = result(&mut monitor, "stress.status", lookup(nv, run_id)).await;
    assert_eq!(lost.binding, *nv);
    assert_eq!(lost.run_id, run_id);
    assert_eq!(lost.termination_reason, Some(TerminationReason::DeviceLost));
    assert_eq!(lost.completed_work, 4096);
    assert_eq!(lost.data_errors, 0);
    assert!(!lost.passed());
    assert_eq!(run.stop_reason(), Some(TerminationReason::DeviceLost));
    let cancel_after_loss: StressStatus =
        result(&mut admin, "stress.cancel", lookup(nv, run_id)).await;
    assert_eq!(cancel_after_loss, lost);

    let next = observations(&mut monitor, Some(a())).await;
    assert_eq!(next.devices.len(), 1);
    let replacement = &next.devices[0].binding;
    assert_eq!(replacement.bdf, nv.bdf);
    assert_eq!(replacement.uuid.as_deref(), Some("SIM-NV-REPLACEMENT"));
    assert_ne!(replacement.generation, nv.generation);
    error(
        &mut monitor,
        "stress.status",
        lookup(replacement, run_id),
        -32010,
    )
    .await;
    error(
        &mut admin,
        "stress.cancel",
        lookup(replacement, run_id),
        -32010,
    )
    .await;
    error(&mut admin, "stress.start", stress_plan(nv), -32010).await;

    run.cleaned(false);
    let lost_after_cleanup: StressStatus =
        result(&mut monitor, "stress.status", lookup(nv, run_id)).await;
    assert_eq!(lost_after_cleanup, lost);

    // Pre-poll GPU bus loss still allows immediate stress.status and stress.cancel.
    let mut second_plan = stress_plan(replacement);
    second_plan["timeout_ms"] = json!(10_000);
    let second_started: StressStatus = result(&mut admin, "stress.start", second_plan).await;
    let (second_id, second_launched, second_sim, second_run) = launch_rx.try_recv().unwrap();
    assert!(second_sim);
    assert_eq!(second_id, second_started.run_id);
    assert_eq!(second_launched.binding, *replacement);
    second_run.event(WorkerEvent::Ready {
        run_id: second_id,
        binding: replacement.clone(),
        backend: ComputeBackend::Simulator,
    });
    second_run.event(WorkerEvent::Progress {
        run_id: second_id,
        binding: replacement.clone(),
        completed_work: 2048,
        data_errors: 0,
    });

    isg_sim::program_socket(
        &rig.socket(),
        &a(),
        isg_sim::Program::Inject {
            fault: SimFault::LoseDevice,
        },
    )
    .unwrap();
    error(&mut admin, "stress.start", stress_plan(replacement), -32005).await;
    let pre_poll_status: StressStatus = result(
        &mut monitor,
        "stress.status",
        lookup(replacement, second_id),
    )
    .await;
    assert_eq!(pre_poll_status.binding, *replacement);
    assert_eq!(pre_poll_status.run_id, second_id);
    assert_eq!(pre_poll_status.termination_reason, None);
    assert_eq!(pre_poll_status.completed_work, 2048);
    assert!(!pre_poll_status.passed());

    let cancelled: StressStatus =
        result(&mut admin, "stress.cancel", lookup(replacement, second_id)).await;
    assert_eq!(cancelled.binding, *replacement);
    assert_eq!(cancelled.run_id, second_id);
    assert_eq!(
        cancelled.termination_reason,
        Some(TerminationReason::Cancelled)
    );
    assert_eq!(cancelled.completed_work, 2048);
    assert_eq!(cancelled.data_errors, 0);
    assert!(!cancelled.passed());
    assert_eq!(second_run.stop_reason(), Some(TerminationReason::Cancelled));

    worker_poll(&rpc.tx).await;
    second_run.cleaned(false);
    let final_cancelled: StressStatus = result(
        &mut monitor,
        "stress.status",
        lookup(replacement, second_id),
    )
    .await;
    assert_eq!(final_cancelled, cancelled);

    rpc.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn stress_run_completes_and_passes_after_starting_client_disconnects_mid_run() {
    let rig = Rig::new();
    let mut service = rig.open();
    let (mid_run_tx, mid_run_rx) = oneshot::channel();
    let (release_tx, release_rx) = oneshot::channel();
    let (done_tx, done_rx) = oneshot::channel();
    let (join_tx, join_rx) = oneshot::channel();
    let mut channels = Some((mid_run_tx, release_rx, done_tx, join_tx));
    service
        .gpu04
        .stress
        .set_test_launcher(move |run_id, plan, simulated, run| {
            let (mid_run_tx, release_rx, done_tx, join_tx) = channels
                .take()
                .expect("test launcher called more than once");
            assert!(simulated);
            let handle = thread::spawn(move || {
                run.event(WorkerEvent::Ready {
                    run_id,
                    binding: plan.binding.clone(),
                    backend: ComputeBackend::Simulator,
                });
                run.event(WorkerEvent::Progress {
                    run_id,
                    binding: plan.binding.clone(),
                    completed_work: 4096,
                    data_errors: 0,
                });
                let _ = mid_run_tx.send(());
                if release_rx.blocking_recv().is_ok() {
                    run.event(WorkerEvent::Progress {
                        run_id,
                        binding: plan.binding.clone(),
                        completed_work: plan.expected_min_work,
                        data_errors: 0,
                    });
                    run.event(WorkerEvent::Final {
                        run_id,
                        binding: plan.binding,
                        completed_work: plan.expected_min_work,
                        data_errors: 0,
                        reason: TerminationReason::Completed,
                        measurement: None,
                    });
                    run.cleaned(true);
                    let _ = done_tx.send(());
                } else {
                    run.cleaned(false);
                }
            });
            let _ = join_tx.send(handle);
            Ok(())
        });

    let rpc = RpcWorker::start(service).await;
    let mut monitor = rpc.monitor();
    let inventory = observations(&mut monitor, Some(a())).await;
    assert_eq!(inventory.devices.len(), 1);
    let nv = &inventory.devices[0].binding;
    let writes_before = rig.observed()["writes"].clone();

    let (mut starter, conn_task) = rpc.admin_with_handle();
    let mut plan = stress_plan(nv);
    plan["expected_min_work"] = json!(12_288);
    plan["timeout_ms"] = json!(10_000);
    let started: StressStatus = result(&mut starter, "stress.start", plan).await;
    assert!(started.simulated && started.run_id != 0);
    assert_eq!(started.binding, *nv);
    assert_eq!(started.expected_min_work, 12_288);
    assert_eq!(started.termination_reason, None);
    assert!(!started.passed());

    tokio::time::timeout(Duration::from_secs(5), mid_run_rx)
        .await
        .unwrap()
        .unwrap();
    let job = lookup(nv, started.run_id);
    let mid: StressStatus = result(&mut monitor, "stress.status", job.clone()).await;
    assert_eq!(mid.binding, *nv);
    assert_eq!(mid.run_id, started.run_id);
    assert_eq!(mid.completed_work, 4096);
    assert_eq!(mid.data_errors, 0);
    assert_eq!(mid.termination_reason, None);
    assert!(!mid.passed());

    // Prove the starting client's server connection task saw EOF and exited mid-run.
    drop(starter);
    tokio::time::timeout(Duration::from_secs(5), conn_task)
        .await
        .unwrap()
        .unwrap()
        .unwrap();

    let still_running: StressStatus = result(&mut monitor, "stress.status", job.clone()).await;
    assert_eq!(still_running.binding, *nv);
    assert_eq!(still_running.run_id, started.run_id);
    assert_eq!(still_running.termination_reason, None);
    assert_eq!(still_running.completed_work, 4096);
    assert!(!still_running.passed());

    release_tx.send(()).unwrap();
    tokio::time::timeout(Duration::from_secs(5), done_rx)
        .await
        .unwrap()
        .unwrap();
    join_rx.await.unwrap().join().unwrap();

    let reply = call(&mut monitor, "stress.status", job).await;
    assert_eq!(reply["result"]["passed"], json!(true), "reply: {reply}");
    let completed: StressStatus = serde_json::from_value(reply["result"].clone()).unwrap();
    assert_eq!(completed.binding, *nv);
    assert_eq!(completed.run_id, started.run_id);
    assert_eq!(
        completed.termination_reason,
        Some(TerminationReason::Completed)
    );
    assert!(completed.passed());
    assert_eq!(completed.completed_work, 12_288);
    assert_eq!(completed.data_errors, 0);
    completed.validate().unwrap();
    assert_eq!(rig.observed()["writes"], writes_before);

    rpc.stop().await;
}

async fn download_recording(s: &mut UnixStream, id: u64, expected_bytes: u64) -> Vec<u8> {
    let mut payload = Vec::new();
    loop {
        let page: RecordPage = result(
            s,
            "record-read",
            json!({"recording_id": id, "offset": payload.len(), "limit": 4096}),
        )
        .await;
        payload.extend(page.data);
        assert_eq!(page.next_offset, payload.len() as u64);
        if page.eof {
            break;
        }
    }
    assert_eq!(payload.len() as u64, expected_bytes);
    payload
}

fn parse_recording_lines(payload: &[u8]) -> Vec<RecordingLine> {
    std::str::from_utf8(payload)
        .unwrap()
        .lines()
        .map(|line| {
            let parsed: RecordingLine = serde_json::from_str(line).unwrap();
            parsed.validate().unwrap();
            parsed
        })
        .collect()
}

fn open_replay(dir: &Path, name: &str, payload: &[u8]) -> isg_telemetry_bus::Replay {
    let path = dir.join(name);
    std::fs::write(&path, payload).unwrap();
    isg_telemetry_bus::Replay::open(&path).unwrap()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn v2_recording_captures_multivendor_observations_and_full_stress_lifecycles() {
    let rig = Rig::new();
    let mut service = rig.open();
    let (launch_tx, launch_rx) = std::sync::mpsc::channel();
    service
        .gpu04
        .stress
        .set_test_launcher(move |run_id, plan, simulated, run| {
            launch_tx.send((run_id, plan, simulated, run)).unwrap();
            Ok(())
        });
    let rpc = RpcWorker::start(service).await;
    let mut monitor = rpc.monitor();
    let mut admin = rpc.admin();

    let inv = observations(&mut monitor, None).await;
    let nv = inv
        .devices
        .iter()
        .find(|d| d.binding.vendor == GpuVendor::Nvidia)
        .unwrap()
        .binding
        .clone();
    let amd = inv
        .devices
        .iter()
        .find(|d| d.binding.vendor == GpuVendor::Amd)
        .unwrap()
        .binding
        .clone();

    // Invalid recording versions are rejected before starting storage.
    error(&mut admin, "record-start", json!({"version": 0}), -32602).await;
    error(&mut admin, "record-start", json!({"version": 3}), -32602).await;

    // A historical stress run completed before record-start must not be re-emitted into v2.
    let pre_started: StressStatus = result(&mut admin, "stress.start", stress_plan(&nv)).await;
    let (pre_id, pre_plan, _, pre_run) = launch_rx.try_recv().unwrap();
    assert_eq!(pre_id, pre_started.run_id);
    pre_run.event(WorkerEvent::Ready {
        run_id: pre_id,
        binding: nv.clone(),
        backend: ComputeBackend::Simulator,
    });
    pre_run.event(WorkerEvent::Progress {
        run_id: pre_id,
        binding: nv.clone(),
        completed_work: pre_plan.expected_min_work,
        data_errors: 0,
    });
    pre_run.event(WorkerEvent::Final {
        run_id: pre_id,
        binding: nv.clone(),
        completed_work: pre_plan.expected_min_work,
        data_errors: 0,
        reason: TerminationReason::Completed,
        measurement: None,
    });
    pre_run.cleaned(true);

    let started_rec: RecordStatus = result(&mut admin, "record-start", json!({"version": 2})).await;
    assert!(started_rec.active);
    assert_eq!(started_rec.version, Some(RECORDING_VERSION_V2));
    let status_rec: RecordStatus = result(&mut monitor, "record-status", json!({})).await;
    assert!(status_rec.active);
    assert_eq!(status_rec.version, Some(RECORDING_VERSION_V2));

    worker_poll(&rpc.tx).await;

    // 1. NVIDIA VRAM run: start -> intermediate progress -> terminal Completed (passed).
    let mut nv_plan = stress_plan(&nv);
    nv_plan["timeout_ms"] = json!(10_000);
    let nv_started: StressStatus = result(&mut admin, "stress.start", nv_plan).await;
    let (nv_run_id, nv_launched, _, nv_run) = launch_rx.try_recv().unwrap();
    assert_eq!(nv_run_id, nv_started.run_id);
    nv_run.event(WorkerEvent::Ready {
        run_id: nv_run_id,
        binding: nv.clone(),
        backend: ComputeBackend::Simulator,
    });
    nv_run.event(WorkerEvent::Progress {
        run_id: nv_run_id,
        binding: nv.clone(),
        completed_work: 4096,
        data_errors: 0,
    });
    worker_poll(&rpc.tx).await;
    nv_run.event(WorkerEvent::Progress {
        run_id: nv_run_id,
        binding: nv.clone(),
        completed_work: nv_launched.expected_min_work,
        data_errors: 0,
    });
    nv_run.event(WorkerEvent::Final {
        run_id: nv_run_id,
        binding: nv.clone(),
        completed_work: nv_launched.expected_min_work,
        data_errors: 0,
        reason: TerminationReason::Completed,
        measurement: None,
    });
    nv_run.cleaned(true);
    worker_poll(&rpc.tx).await;

    // 2. AMD Interconnect run: start -> progress -> stress.cancel -> Cancelled.
    let amd_cancel_plan = json!({
        "binding": amd,
        "workload": "interconnect",
        "expected_min_work": 65536,
        "timeout_ms": 10_000,
        "seed": 23,
        "require_sim": true,
    });
    let amd_cancel_started: StressStatus =
        result(&mut admin, "stress.start", amd_cancel_plan).await;
    let (amd_cancel_id, _, _, amd_cancel_run) = launch_rx.try_recv().unwrap();
    assert_eq!(amd_cancel_id, amd_cancel_started.run_id);
    amd_cancel_run.event(WorkerEvent::Ready {
        run_id: amd_cancel_id,
        binding: amd.clone(),
        backend: ComputeBackend::Simulator,
    });
    amd_cancel_run.event(WorkerEvent::Progress {
        run_id: amd_cancel_id,
        binding: amd.clone(),
        completed_work: 2048,
        data_errors: 0,
    });
    let _: StressStatus = result(&mut monitor, "stress.status", lookup(&amd, amd_cancel_id)).await;
    let cancelled: StressStatus =
        result(&mut admin, "stress.cancel", lookup(&amd, amd_cancel_id)).await;
    assert_eq!(
        cancelled.termination_reason,
        Some(TerminationReason::Cancelled)
    );
    amd_cancel_run.cleaned(false);

    // 3. AMD VRAM run invalidated to DeviceLost via sim-inject device_loss.
    let mut amd_loss_plan = stress_plan(&amd);
    amd_loss_plan["timeout_ms"] = json!(10_000);
    let amd_loss_started: StressStatus = result(&mut admin, "stress.start", amd_loss_plan).await;
    let (amd_loss_id, _, _, amd_loss_run) = launch_rx.try_recv().unwrap();
    assert_eq!(amd_loss_id, amd_loss_started.run_id);
    amd_loss_run.event(WorkerEvent::Ready {
        run_id: amd_loss_id,
        binding: amd.clone(),
        backend: ComputeBackend::Simulator,
    });
    amd_loss_run.event(WorkerEvent::Progress {
        run_id: amd_loss_id,
        binding: amd.clone(),
        completed_work: 1024,
        data_errors: 0,
    });
    let _: Value = result(
        &mut admin,
        "sim-inject",
        json!({"device": a(), "fault": {"kind": "advance", "ms": 600}}),
    )
    .await;
    let _: Value = result(
        &mut admin,
        "sim-inject",
        json!({"device": amd.bdf, "fault": {"kind": "amd_scenario", "scenario": "device_loss"}}),
    )
    .await;
    amd_loss_run.cleaned(false);

    let stopped: RecordStatus = result(&mut admin, "record-stop", json!({})).await;
    assert!(!stopped.active);
    assert_eq!(stopped.version, Some(RECORDING_VERSION_V2));
    assert_eq!(stopped.dropped, 0);
    assert!(stopped.bytes > 0);

    let payload = download_recording(&mut monitor, started_rec.recording_id, stopped.bytes).await;
    let lines = parse_recording_lines(&payload);
    assert!(lines
        .iter()
        .all(|line| line.version == RECORDING_VERSION_V2));
    assert!(lines
        .windows(2)
        .all(|pair| pair[0].at_mono_ns <= pair[1].at_mono_ns));
    assert!(lines.iter().any(|line| matches!(
        &line.event,
        RecordingEvent::StressStatus { status }
            if status.run_id == nv_run_id
                && status.completed_work == 4096
                && status.termination_reason.is_none()
    )));
    assert!(lines.iter().all(|line| !matches!(
        &line.event,
        RecordingEvent::StressStatus { status } if status.run_id == pre_id
    )));

    let replay_dir = tempfile::tempdir().unwrap();
    let replay = open_replay(replay_dir.path(), "v2-full.jsonl", &payload);
    assert_eq!(replay.version(), RECORDING_VERSION_V2);
    let first_obs_pos = lines
        .iter()
        .find(|line| matches!(line.event, RecordingEvent::GpuObservations { .. }))
        .map(|line| {
            line.at_mono_ns
                .saturating_sub(replay.start_mono_ns().unwrap())
        })
        .expect("v2 observations recorded");
    let obs = replay
        .observations_at(first_obs_pos)
        .expect("v2 observations available at first capture");
    assert!(obs
        .observations
        .devices
        .iter()
        .any(|d| d.binding.vendor == GpuVendor::Nvidia && d.provider == "sim.nvml"));
    assert!(obs
        .observations
        .devices
        .iter()
        .any(|d| d.binding.vendor == GpuVendor::Amd && d.provider == "sim-amdgpu"));

    let runs = replay.stress_runs_at(replay.duration_ns());
    assert_eq!(runs.len(), 3);
    let find_run = |id| runs.iter().find(|r| r.status.run_id == id).unwrap();
    let r_nv = find_run(nv_run_id);
    assert_eq!(
        r_nv.status.termination_reason,
        Some(TerminationReason::Completed)
    );
    assert!(r_nv.status.passed());
    assert_eq!(r_nv.status.completed_work, 65536);
    assert!(!r_nv.gap_after);

    let r_cancel = find_run(amd_cancel_id);
    assert_eq!(
        r_cancel.status.termination_reason,
        Some(TerminationReason::Cancelled)
    );
    assert!(!r_cancel.status.passed());
    assert_eq!(r_cancel.status.completed_work, 2048);

    let r_lost = find_run(amd_loss_id);
    assert_eq!(
        r_lost.status.termination_reason,
        Some(TerminationReason::DeviceLost)
    );
    assert!(!r_lost.status.passed());
    assert_eq!(r_lost.status.completed_work, 1024);

    rpc.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn v2_recording_flushes_fast_sub_100ms_stress_without_nv_equipment() {
    let dir = tempfile::tempdir().unwrap();
    let mut service = offline_service(dir.path(), true);
    let (done_tx, done_rx) = oneshot::channel();
    let mut done_tx = Some(done_tx);
    service
        .gpu04
        .stress
        .set_test_launcher(move |run_id, plan, simulated, run| {
            assert!(simulated);
            let done_tx = done_tx.take().expect("launcher called once");
            thread::spawn(move || {
                run.event(WorkerEvent::Ready {
                    run_id,
                    binding: plan.binding.clone(),
                    backend: ComputeBackend::Simulator,
                });
                run.event(WorkerEvent::Progress {
                    run_id,
                    binding: plan.binding.clone(),
                    completed_work: plan.expected_min_work,
                    data_errors: 0,
                });
                run.event(WorkerEvent::Final {
                    run_id,
                    binding: plan.binding,
                    completed_work: plan.expected_min_work,
                    data_errors: 0,
                    reason: TerminationReason::Completed,
                    measurement: None,
                });
                run.cleaned(true);
                let _ = done_tx.send(());
            });
            Ok(())
        });

    let rpc = RpcWorker::start(service).await;
    let mut monitor = rpc.monitor();
    let mut admin = rpc.admin();
    let inv = observations(&mut monitor, None).await;
    assert_eq!(inv.devices.len(), 1);
    let amd = inv.devices[0].binding.clone();

    let started_rec: RecordStatus = result(&mut admin, "record-start", json!({"version": 2})).await;
    assert_eq!(started_rec.version, Some(RECORDING_VERSION_V2));

    // Complete a sub-100ms stress run with zero intermediate worker_poll or stress.status calls.
    let started: StressStatus = result(&mut admin, "stress.start", stress_plan(&amd)).await;
    tokio::time::timeout(Duration::from_secs(5), done_rx)
        .await
        .unwrap()
        .unwrap();
    let stopped: RecordStatus = result(&mut admin, "record-stop", json!({})).await;
    assert_eq!(stopped.version, Some(RECORDING_VERSION_V2));
    assert_eq!(stopped.dropped, 0);
    assert!(stopped.bytes > 0);

    let payload = download_recording(&mut monitor, started_rec.recording_id, stopped.bytes).await;
    let lines = parse_recording_lines(&payload);
    assert!(lines
        .iter()
        .all(|line| line.version == RECORDING_VERSION_V2));
    assert!(lines
        .windows(2)
        .all(|pair| pair[0].at_mono_ns <= pair[1].at_mono_ns));

    let replay = open_replay(dir.path(), "v2-fast.jsonl", &payload);
    assert_eq!(replay.version(), RECORDING_VERSION_V2);
    let obs = replay
        .observations_at(replay.duration_ns())
        .expect("RecordStop flushed initial observations");
    assert_eq!(obs.observations.devices.len(), 1);
    assert_eq!(obs.observations.devices[0].provider, "sim-amdgpu");
    let runs = replay.stress_runs_at(replay.duration_ns());
    assert_eq!(runs.len(), 1);
    assert_eq!(runs[0].status.run_id, started.run_id);
    assert_eq!(
        runs[0].status.termination_reason,
        Some(TerminationReason::Completed)
    );
    assert!(runs[0].status.passed());

    rpc.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn v1_recording_during_stress_emits_only_v1_lines_with_zero_drops() {
    let rig = Rig::new();
    let mut service = rig.open();
    let (launch_tx, launch_rx) = std::sync::mpsc::channel();
    service
        .gpu04
        .stress
        .set_test_launcher(move |run_id, plan, simulated, run| {
            launch_tx.send((run_id, plan, simulated, run)).unwrap();
            Ok(())
        });
    let rpc = RpcWorker::start(service).await;
    let mut monitor = rpc.monitor();
    let mut admin = rpc.admin();
    let inv = observations(&mut monitor, Some(a())).await;
    let nv = inv.devices[0].binding.clone();

    let start_reply = call(&mut admin, "record-start", json!({})).await;
    assert!(start_reply["result"].get("version").is_none());
    let started_rec: RecordStatus = serde_json::from_value(start_reply["result"].clone()).unwrap();
    assert_eq!(started_rec.version, None);

    worker_poll(&rpc.tx).await;
    let started: StressStatus = result(&mut admin, "stress.start", stress_plan(&nv)).await;
    let (run_id, plan, _, run) = launch_rx.try_recv().unwrap();
    assert_eq!(run_id, started.run_id);
    run.event(WorkerEvent::Ready {
        run_id,
        binding: nv.clone(),
        backend: ComputeBackend::Simulator,
    });
    run.event(WorkerEvent::Progress {
        run_id,
        binding: nv.clone(),
        completed_work: plan.expected_min_work,
        data_errors: 0,
    });
    run.event(WorkerEvent::Final {
        run_id,
        binding: nv.clone(),
        completed_work: plan.expected_min_work,
        data_errors: 0,
        reason: TerminationReason::Completed,
        measurement: None,
    });
    run.cleaned(true);
    let _: StressStatus = result(&mut monitor, "stress.status", lookup(&nv, run_id)).await;
    worker_poll(&rpc.tx).await;

    let stop_reply = call(&mut admin, "record-stop", json!({})).await;
    assert!(stop_reply["result"].get("version").is_none());
    let stopped: RecordStatus = serde_json::from_value(stop_reply["result"].clone()).unwrap();
    assert_eq!(stopped.version, None);
    assert_eq!(stopped.dropped, 0);
    assert!(stopped.bytes > 0);

    let payload = download_recording(&mut monitor, started_rec.recording_id, stopped.bytes).await;
    let lines = parse_recording_lines(&payload);
    assert!(!lines.is_empty());
    assert!(lines
        .iter()
        .all(|line| line.version == RECORDING_VERSION_V1));
    assert!(lines
        .iter()
        .any(|line| matches!(line.event, RecordingEvent::Frame { .. })));
    assert!(lines.iter().all(|line| !matches!(
        line.event,
        RecordingEvent::GpuObservations { .. }
            | RecordingEvent::StressStatus { .. }
            | RecordingEvent::Gap { .. }
    )));

    let replay_dir = tempfile::tempdir().unwrap();
    let replay = open_replay(replay_dir.path(), "v1-only.jsonl", &payload);
    assert_eq!(replay.version(), RECORDING_VERSION_V1);

    rpc.stop().await;
}

fn submit_recording_sync<T: DeserializeOwned>(service: &service::Service, cmd: V03Command) -> T {
    let (tx, rx) = oneshot::channel();
    service.recording.submit(cmd, tx);
    let answer = rx.blocking_recv().unwrap().unwrap();
    match answer {
        ipc::Answer::Json(value) => serde_json::from_value(value).unwrap(),
        ipc::Answer::Snapshot(_) => panic!("unexpected snapshot from recording command"),
    }
}

fn download_recording_sync(service: &service::Service, id: u64, expected_bytes: u64) -> Vec<u8> {
    let mut payload = Vec::new();
    loop {
        let page: RecordPage = submit_recording_sync(
            service,
            V03Command::RecordRead(RecordReadParams {
                recording_id: id,
                offset: payload.len() as u64,
                limit: 4096,
            }),
        );
        payload.extend(page.data);
        assert_eq!(page.next_offset, payload.len() as u64);
        if page.eof {
            break;
        }
    }
    assert_eq!(payload.len() as u64, expected_bytes);
    payload
}

fn open_with_state(rig: &Rig, state_root: &Path) -> service::Service {
    let state_dir = state_root.join("state");
    let store = ConfigStore::open(&state_dir).unwrap();
    let opts = Options::try_parse_from([
        "isgd",
        "--sim",
        "--state-dir",
        state_dir.to_str().unwrap(),
        "--sim-socket",
        rig.socket().to_str().unwrap(),
    ])
    .unwrap();
    let mut service = service::Service::new(opts, store).unwrap();
    service.connect().unwrap();
    service.load_policies().unwrap();
    service
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn v2_recording_resets_clock_across_sessions_after_nvml_disconnect() {
    let rig = Rig::new();
    let state_root = tempfile::tempdir().unwrap();
    let rpc = RpcWorker::start(open_with_state(&rig, state_root.path())).await;
    let mut monitor = rpc.monitor();
    let mut admin = rpc.admin();

    let s1: RecordStatus = result(&mut admin, "record-start", json!({"version": 2})).await;
    assert_eq!(s1.version, Some(RECORDING_VERSION_V2));
    worker_poll(&rpc.tx).await;
    let _: Value = result(
        &mut admin,
        "sim-inject",
        json!({"device": a(), "fault": {"kind": "advance", "ms": 5000}}),
    )
    .await;
    let amd_bdf: PciBdf = "0000:7e:00.0".parse().unwrap();
    let s1_inject: Value = result(
        &mut admin,
        "sim-inject",
        json!({"device": amd_bdf, "fault": {"kind": "temperature", "c": 52}}),
    )
    .await;
    let s1_virtual_ns = s1_inject["now_ns"].as_u64().unwrap();
    let s1_stop: RecordStatus = result(&mut admin, "record-stop", json!({})).await;
    assert_eq!(s1_stop.dropped, 0);

    // Disconnect NVML equipment before starting v2 session #2.
    drop(rig);

    let s2: RecordStatus = result(&mut admin, "record-start", json!({"version": 2})).await;
    assert_eq!(s2.version, Some(RECORDING_VERSION_V2));
    assert_ne!(s2.recording_id, s1.recording_id);
    let boot_before = isg_telemetry_bus::boottime_ns().unwrap();
    let s2_inject: Value = result(
        &mut admin,
        "sim-inject",
        json!({"device": amd_bdf, "fault": {"kind": "temperature", "c": 55}}),
    )
    .await;
    let s2_now_ns = s2_inject["now_ns"].as_u64().unwrap();
    assert!(
        s2_now_ns >= boot_before,
        "session #2 must use fresh boottime_ns ({boot_before}), not stale session #1 virtual clock ({s1_virtual_ns}); got {s2_now_ns}"
    );
    let s2_stop: RecordStatus = result(&mut admin, "record-stop", json!({})).await;
    assert_eq!(s2_stop.dropped, 0);
    assert!(s2_stop.bytes > 0);
    let payload = download_recording(&mut monitor, s2.recording_id, s2_stop.bytes).await;
    let lines = parse_recording_lines(&payload);
    assert!(lines
        .iter()
        .all(|line| line.version == RECORDING_VERSION_V2));
    assert!(lines
        .windows(2)
        .all(|pair| pair[0].at_mono_ns <= pair[1].at_mono_ns));

    rpc.stop().await;
}

#[test]
fn v2_recording_keeps_monotonic_clock_across_offline_online_and_scan_guard_events() {
    // Part 1: v2 starts while NVML is offline (boottime_ns latched), then NVML connects mid-session.
    let rig = Rig::new();
    let state_dir = rig.dir.path().join("late-connect-state");
    let store = ConfigStore::open(&state_dir).unwrap();
    let opts = Options::try_parse_from([
        "isgd",
        "--sim",
        "--state-dir",
        state_dir.to_str().unwrap(),
        "--sim-socket",
        rig.socket().to_str().unwrap(),
    ])
    .unwrap();
    let mut service = service::Service::new(opts, store).unwrap();

    let started: RecordStatus = submit_recording_sync(
        &service,
        V03Command::RecordStart(RecordStartParams {
            version: RECORDING_VERSION_V2,
            ..Default::default()
        }),
    );
    assert_eq!(started.version, Some(RECORDING_VERSION_V2));
    service.record_v2_tick();

    // NVML connects mid-session with a virtual clock far below boottime_ns.
    service.connect().unwrap();
    service.poll().unwrap();
    let frame = service.snapshot().unwrap();
    service.publish_recorded_frame(&frame);
    service.guard_event(
        &a(),
        "12v-2x6",
        frame.published_at_mono_ns,
        Some(200_000),
        "safeguard clamp".into(),
    );
    service.record_v2_observations(true);
    service.flush_v2_recording();

    let stopped: RecordStatus =
        submit_recording_sync(&service, V03Command::RecordStop(EmptyParams {}));
    assert_eq!(stopped.dropped, 0);
    let payload = download_recording_sync(&service, started.recording_id, stopped.bytes);
    let lines = parse_recording_lines(&payload);
    assert!(lines
        .iter()
        .all(|line| line.version == RECORDING_VERSION_V2));
    assert!(lines
        .windows(2)
        .all(|pair| pair[0].at_mono_ns <= pair[1].at_mono_ns));
    assert!(lines
        .iter()
        .any(|l| matches!(l.event, RecordingEvent::GpuObservations { .. })));
    assert!(lines
        .iter()
        .any(|l| matches!(l.event, RecordingEvent::Frame { .. })));
    assert!(lines
        .iter()
        .any(|l| matches!(l.event, RecordingEvent::Safeguard { .. })));
    drop(service);
    drop(rig);

    // Part 2: publish_scan and guard_event advance the v2 clock floor before NVML disconnects.
    let rig = Rig::new();
    let state_root = tempfile::tempdir().unwrap();
    let mut service = open_with_state(&rig, state_root.path());
    let started: RecordStatus = submit_recording_sync(
        &service,
        V03Command::RecordStart(RecordStartParams {
            version: RECORDING_VERSION_V2,
            ..Default::default()
        }),
    );
    service
        .scan_start(ScanStartParams {
            device: a(),
            limits: ScanLimits::default(),
        })
        .unwrap();
    service
        .gpu()
        .unwrap()
        .inject(&a(), &SimFault::Advance { ms: 2000 })
        .unwrap();
    service.step_scans();
    let guard_ts = service.now().unwrap() + 100;
    service.guard_event(&a(), "12v-2x6", guard_ts, None, "post-scan guard".into());

    // Disconnect NVML; subsequent offline v2 emission must not regress below guard_ts.
    drop(rig);
    let post_disconnect_ns = service.recording_now_ns().unwrap();
    assert!(post_disconnect_ns >= guard_ts);
    service.record_v2_observations(true);
    service.flush_v2_recording();

    let stopped: RecordStatus =
        submit_recording_sync(&service, V03Command::RecordStop(EmptyParams {}));
    assert_eq!(stopped.dropped, 0);
    let payload = download_recording_sync(&service, started.recording_id, stopped.bytes);
    let lines = parse_recording_lines(&payload);
    assert!(lines
        .iter()
        .all(|line| line.version == RECORDING_VERSION_V2));
    assert!(lines
        .windows(2)
        .all(|pair| pair[0].at_mono_ns <= pair[1].at_mono_ns));
    assert!(lines
        .iter()
        .any(|l| matches!(l.event, RecordingEvent::Scanner { .. })));
    assert!(lines
        .iter()
        .any(|l| matches!(l.event, RecordingEvent::Safeguard { .. })));
    assert!(lines
        .iter()
        .any(|l| matches!(l.event, RecordingEvent::GpuObservations { .. })));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn v2_recording_preserves_active_stress_across_64_completed_runs_on_other_gpu() {
    let rig = Rig::new();
    let mut service = rig.open();
    let (launch_tx, launch_rx) = std::sync::mpsc::channel();
    service
        .gpu04
        .stress
        .set_test_launcher(move |run_id, plan, simulated, run| {
            launch_tx.send((run_id, plan, simulated, run)).unwrap();
            Ok(())
        });
    let rpc = RpcWorker::start(service).await;
    let mut monitor = rpc.monitor();
    let mut admin = rpc.admin();

    let inv = observations(&mut monitor, None).await;
    let nv = inv
        .devices
        .iter()
        .find(|d| d.binding.vendor == GpuVendor::Nvidia)
        .unwrap()
        .binding
        .clone();
    let amd = inv
        .devices
        .iter()
        .find(|d| d.binding.vendor == GpuVendor::Amd)
        .unwrap()
        .binding
        .clone();

    // Start 1 long-running active stress job on GPU A (NVIDIA).
    let mut nv_plan = stress_plan(&nv);
    nv_plan["timeout_ms"] = json!(30_000);
    let nv_started: StressStatus = result(&mut admin, "stress.start", nv_plan).await;
    let (nv_id, nv_launched, _, nv_run) = launch_rx.try_recv().unwrap();
    assert_eq!(nv_id, nv_started.run_id);
    nv_run.event(WorkerEvent::Ready {
        run_id: nv_id,
        binding: nv.clone(),
        backend: ComputeBackend::Simulator,
    });
    nv_run.event(WorkerEvent::Progress {
        run_id: nv_id,
        binding: nv.clone(),
        completed_work: 1024,
        data_errors: 0,
    });

    // Execute 64 short completed+cleaned runs on GPU B (AMD), exceeding MAX_RETAINED_RUNS.
    for _ in 0..64 {
        let short_started: StressStatus =
            result(&mut admin, "stress.start", stress_plan(&amd)).await;
        let (short_id, short_plan, _, short_run) = launch_rx.try_recv().unwrap();
        assert_eq!(short_id, short_started.run_id);
        short_run.event(WorkerEvent::Ready {
            run_id: short_id,
            binding: amd.clone(),
            backend: ComputeBackend::Simulator,
        });
        short_run.event(WorkerEvent::Progress {
            run_id: short_id,
            binding: amd.clone(),
            completed_work: short_plan.expected_min_work,
            data_errors: 0,
        });
        short_run.event(WorkerEvent::Final {
            run_id: short_id,
            binding: amd.clone(),
            completed_work: short_plan.expected_min_work,
            data_errors: 0,
            reason: TerminationReason::Completed,
            measurement: None,
        });
        short_run.cleaned(true);
    }

    // Start v2 recording: active GPU A run must still be tracked, while all 64 prior AMD runs are excluded.
    let started_rec: RecordStatus = result(&mut admin, "record-start", json!({"version": 2})).await;
    worker_poll(&rpc.tx).await;
    nv_run.event(WorkerEvent::Progress {
        run_id: nv_id,
        binding: nv.clone(),
        completed_work: nv_launched.expected_min_work,
        data_errors: 0,
    });
    nv_run.event(WorkerEvent::Final {
        run_id: nv_id,
        binding: nv.clone(),
        completed_work: nv_launched.expected_min_work,
        data_errors: 0,
        reason: TerminationReason::Completed,
        measurement: None,
    });
    nv_run.cleaned(true);

    let stopped: RecordStatus = result(&mut admin, "record-stop", json!({})).await;
    assert_eq!(stopped.dropped, 0);
    let payload = download_recording(&mut monitor, started_rec.recording_id, stopped.bytes).await;
    let replay_dir = tempfile::tempdir().unwrap();
    let replay = open_replay(replay_dir.path(), "v2-eviction.jsonl", &payload);
    let runs = replay.stress_runs_at(replay.duration_ns());
    assert_eq!(runs.len(), 1);
    assert_eq!(runs[0].status.run_id, nv_id);
    assert_eq!(
        runs[0].status.termination_reason,
        Some(TerminationReason::Completed)
    );
    assert!(runs[0].status.passed());

    rpc.stop().await;
}

fn spawn_cancellable_worker(run_id: u64, binding: GpuBinding, run: crate::stress04::WorkerRun) {
    thread::spawn(move || {
        run.event(WorkerEvent::Ready {
            run_id,
            binding: binding.clone(),
            backend: ComputeBackend::Simulator,
        });
        run.event(WorkerEvent::Progress {
            run_id,
            binding,
            completed_work: 512,
            data_errors: 0,
        });
        let deadline = Instant::now() + Duration::from_secs(5);
        while run.stop_reason().is_none() && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(5));
        }
        run.cleaned(false);
    });
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn v2_recording_flushes_on_sleep_reload_shutdown_and_ignores_errored_sim_inject() {
    // 1. Sleep(true) and Reload flush Cancelled stress runs; errored SimInject emits zero frames.
    let rig = Rig::new();
    let mut service = rig.open();
    service
        .gpu04
        .stress
        .set_test_launcher(move |run_id, plan, _, run| {
            spawn_cancellable_worker(run_id, plan.binding, run);
            Ok(())
        });
    let rpc = RpcWorker::start(service).await;
    let mut monitor = rpc.monitor();
    let mut admin = rpc.admin();

    let inv = observations(&mut monitor, Some(a())).await;
    let nv = inv.devices[0].binding.clone();

    // Errored SimInject must not acquire a Frame or trigger v2 polling.
    let err_rec: RecordStatus = result(&mut admin, "record-start", json!({})).await;
    error(
        &mut admin,
        "sim-inject",
        json!({"device": "0000:7e:00.0", "fault": {"kind": "xid", "code": 31}}),
        -32004,
    )
    .await;
    let err_stop: RecordStatus = result(&mut admin, "record-stop", json!({})).await;
    assert_eq!(err_stop.recording_id, err_rec.recording_id);
    assert_eq!(err_stop.bytes, 0);
    assert_eq!(err_stop.dropped, 0);

    // Work::Sleep(true) flushes Cancelled stress state immediately after cleanup().
    let sleep_rec: RecordStatus = result(&mut admin, "record-start", json!({"version": 2})).await;
    let mut plan = stress_plan(&nv);
    plan["timeout_ms"] = json!(10_000);
    let sleep_started: StressStatus = result(&mut admin, "stress.start", plan).await;
    let (tx, rx) = oneshot::channel();
    rpc.tx.send(ipc::Work::Sleep(true, tx)).await.unwrap();
    rx.await.unwrap().unwrap();
    let sleep_stop: RecordStatus = result(&mut admin, "record-stop", json!({})).await;
    assert_eq!(sleep_stop.dropped, 0);
    let sleep_payload =
        download_recording(&mut monitor, sleep_rec.recording_id, sleep_stop.bytes).await;
    let replay_dir = tempfile::tempdir().unwrap();
    let sleep_replay = open_replay(replay_dir.path(), "sleep.jsonl", &sleep_payload);
    let sleep_runs = sleep_replay.stress_runs_at(sleep_replay.duration_ns());
    assert_eq!(sleep_runs.len(), 1);
    assert_eq!(sleep_runs[0].status.run_id, sleep_started.run_id);
    assert_eq!(
        sleep_runs[0].status.termination_reason,
        Some(TerminationReason::Cancelled)
    );

    // Wake back up and verify Work::Reload also flushes Cancelled stress state.
    let (tx, rx) = oneshot::channel();
    rpc.tx.send(ipc::Work::Sleep(false, tx)).await.unwrap();
    rx.await.unwrap().unwrap();
    let inv2 = observations(&mut monitor, Some(a())).await;
    let nv2 = inv2.devices[0].binding.clone();

    let reload_rec: RecordStatus = result(&mut admin, "record-start", json!({"version": 2})).await;
    let mut plan2 = stress_plan(&nv2);
    plan2["timeout_ms"] = json!(10_000);
    let reload_started: StressStatus = result(&mut admin, "stress.start", plan2).await;
    let (tx, rx) = oneshot::channel();
    rpc.tx
        .send(ipc::Work::Reload(plugins::Registry::default(), tx))
        .await
        .unwrap();
    rx.await.unwrap().unwrap();
    let reload_stop: RecordStatus = result(&mut admin, "record-stop", json!({})).await;
    assert_eq!(reload_stop.dropped, 0);
    let reload_payload =
        download_recording(&mut monitor, reload_rec.recording_id, reload_stop.bytes).await;
    let reload_replay = open_replay(replay_dir.path(), "reload.jsonl", &reload_payload);
    let reload_runs = reload_replay.stress_runs_at(reload_replay.duration_ns());
    assert_eq!(reload_runs.len(), 1);
    assert_eq!(reload_runs[0].status.run_id, reload_started.run_id);
    assert_eq!(
        reload_runs[0].status.termination_reason,
        Some(TerminationReason::Cancelled)
    );
    rpc.stop().await;

    // 2. Work::Shutdown flushes initial GpuObservations even when suspend_gate is already set.
    let dir = tempfile::tempdir().unwrap();
    let mut offline = offline_service(dir.path(), true);
    let gate = offline.suspend_gate.clone();
    offline
        .gpu04
        .stress
        .set_test_launcher(move |run_id, plan, _, run| {
            spawn_cancellable_worker(run_id, plan.binding, run);
            Ok(())
        });
    let offline_rpc = RpcWorker::start(offline).await;
    let mut off_monitor = offline_rpc.monitor();
    let mut off_admin = offline_rpc.admin();
    let amd_inv = observations(&mut off_monitor, None).await;
    let amd = amd_inv.devices[0].binding.clone();

    let shut_rec: RecordStatus =
        result(&mut off_admin, "record-start", json!({"version": 2})).await;
    let mut amd_plan = stress_plan(&amd);
    amd_plan["timeout_ms"] = json!(10_000);
    let shut_started: StressStatus = result(&mut off_admin, "stress.start", amd_plan).await;
    // Simulate main.rs setting suspend_gate before sending Work::Shutdown with zero prior polls.
    gate.store(true, std::sync::atomic::Ordering::Release);
    offline_rpc.stop().await;

    let persisted = dir
        .path()
        .join("state")
        .join("recordings")
        .join(format!("capture-{}.jsonl", shut_rec.recording_id));
    let shut_replay = isg_telemetry_bus::Replay::open(&persisted).unwrap();
    assert_eq!(shut_replay.version(), RECORDING_VERSION_V2);
    let shut_obs = shut_replay
        .observations_at(shut_replay.duration_ns())
        .expect("shutdown flushed initial GpuObservations despite suspend_gate");
    assert_eq!(shut_obs.observations.devices.len(), 1);
    assert_eq!(shut_obs.observations.devices[0].provider, "sim-amdgpu");
    let shut_runs = shut_replay.stress_runs_at(shut_replay.duration_ns());
    assert_eq!(shut_runs.len(), 1);
    assert_eq!(shut_runs[0].status.run_id, shut_started.run_id);
    assert_eq!(
        shut_runs[0].status.termination_reason,
        Some(TerminationReason::Cancelled)
    );
}

async fn send_raw_frame(s: &mut UnixStream, payload: &[u8]) -> Value {
    use tokio::io::AsyncWriteExt;

    s.write_all(&(payload.len() as u32).to_be_bytes())
        .await
        .unwrap();
    s.write_all(payload).await.unwrap();
    s.flush().await.unwrap();
    let bytes = tokio::time::timeout(Duration::from_secs(5), read_frame(s))
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    serde_json::from_slice(&bytes).unwrap()
}

async fn worker_scan_step(tx: &ipc::Control) {
    let (send, done) = oneshot::channel();
    tx.send(ipc::Work::ScanStep(send)).await.unwrap();
    done.await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn ipc_connection_enforces_wire_frame_json_and_gpu_observations_limits() {
    use tokio::io::AsyncWriteExt;

    let rig = Rig::new();
    let rpc = RpcWorker::start(rig.open()).await;

    // 1. Frame length == 0 and MAX_FRAME + 1 terminate the connection with InvalidData.
    for bad_len in [0_u32, (MAX_FRAME + 1) as u32] {
        let (mut client, handle) = rpc.admin_with_handle();
        client.write_all(&bad_len.to_be_bytes()).await.unwrap();
        client.flush().await.unwrap();
        let err = tokio::time::timeout(Duration::from_secs(5), handle)
            .await
            .unwrap()
            .unwrap()
            .unwrap_err();
        assert_eq!(err.kind(), std::io::ErrorKind::InvalidData, "len={bad_len}");
    }

    // 2. JSON depth > 20, duplicate keys, non-object params, nested unknown fields (known_keys),
    //    id == 0, and unknown method all return structured JSON-RPC errors without dropping the link.
    let mut admin = rpc.admin();

    let mut deep = String::new();
    for _ in 0..20 {
        deep.push_str("{\"a\":");
    }
    deep.push('0');
    for _ in 0..20 {
        deep.push('}');
    }
    let reply = send_raw_frame(&mut admin, deep.as_bytes()).await;
    assert!(reply["id"].is_null(), "depth>20: {reply}");
    assert_eq!(reply["error"]["code"], -32600, "depth>20: {reply}");

    for duplicate in [
        br#"{"jsonrpc":"2.0","id":7,"id":7,"method":"whoami","params":{}}"#.as_slice(),
        br#"{"jsonrpc":"2.0","id":8,"method":"status","params":{"device":"0000:21:00.0","device":"0000:21:00.0"}}"#
            .as_slice(),
    ] {
        let reply = send_raw_frame(&mut admin, duplicate).await;
        assert!(reply["id"].is_null(), "duplicate: {reply}");
        assert_eq!(reply["error"]["code"], -32600, "duplicate: {reply}");
    }

    for (id, raw) in [
        (
            11_u64,
            br#"{"jsonrpc":"2.0","id":11,"method":"status","params":[1,2]}"#.as_slice(),
        ),
        (
            12_u64,
            br#"{"jsonrpc":"2.0","id":12,"method":"status","params":"bad"}"#.as_slice(),
        ),
    ] {
        let reply = send_raw_frame(&mut admin, raw).await;
        assert_eq!(reply["id"], id, "non-object params: {reply}");
        assert_eq!(reply["error"]["code"], -32602, "non-object params: {reply}");
    }

    // ClockRange and Profile omit deny_unknown_fields, so these specifically hit ipc::known_keys().
    for (id, raw) in [
        (
            13_u64,
            json!({
                "jsonrpc": "2.0",
                "id": 13,
                "method": "apply",
                "params": {
                    "device": a(),
                    "transaction": "nested-extra-range",
                    "settings": [
                        {"kind": "locked_clocks", "range": {"min_mhz": 900, "max_mhz": 1800, "extra": 1}}
                    ]
                }
            }),
        ),
        (
            14_u64,
            json!({
                "jsonrpc": "2.0",
                "id": 14,
                "method": "profile",
                "params": {
                    "op": "save",
                    "profile": {
                        "version": SCHEMA_VERSION,
                        "name": "nested-extra-profile",
                        "bdf": a(),
                        "uuid": "GPU-nested",
                        "settings": [],
                        "extra": true
                    }
                }
            }),
        ),
    ] {
        let payload = serde_json::to_vec(&raw).unwrap();
        let reply = send_raw_frame(&mut admin, &payload).await;
        assert_eq!(reply["id"], id, "known_keys: {reply}");
        assert_eq!(reply["error"]["code"], -32602, "known_keys: {reply}");
        assert!(
            reply["error"]["message"]
                .as_str()
                .unwrap_or_default()
                .contains("unknown nested request member"),
            "expected known_keys rejection: {reply}"
        );
    }

    for zero_id in [
        br#"{"jsonrpc":"2.0","id":0,"method":"status","params":{}}"#.as_slice(),
        br#"{"jsonrpc":"2.0","id":0,"method":"gpu.inventory","params":{"require_sim":true}}"#
            .as_slice(),
    ] {
        let reply = send_raw_frame(&mut admin, zero_id).await;
        assert!(reply["id"].is_null(), "id==0: {reply}");
        assert_eq!(reply["error"]["code"], -32600, "id==0: {reply}");
    }

    error(&mut admin, "unknown.method.v05", json!({}), -32601).await;
    let alive = call(&mut admin, "whoami", json!({})).await;
    assert_eq!(alive["result"]["can_write"], true);
    rpc.stop().await;

    // 3. Oversized gpu.observations returns -32603 with data:{"kind":"gpu_observations_frame_limit"},
    //    whereas a generic oversized response returns -32603 without that data marker.
    let (tx, mut rx) = mpsc::channel(8);
    let (_publish, frames) = watch::channel(None);
    let (mut client, peer) = UnixStream::pair().unwrap();
    let conn = tokio::spawn(ipc::connection(
        peer,
        Some(nix::unistd::getegid().as_raw()),
        tx,
        frames,
    ));
    let responder = tokio::spawn(async move {
        let first = rx.recv().await.expect("gpu.observations work");
        match first {
            ipc::Work::Request(cmd, _, reply) => {
                assert!(matches!(
                    *cmd,
                    ipc::Method::V04(V04Command::GpuObservations(_))
                ));
                let _ = reply.send(Ok(ipc::Answer::Json(json!({
                    "simulated": true,
                    "devices": [{"padding": "x".repeat(MAX_FRAME)}]
                }))));
            }
            _ => panic!("expected gpu.observations request"),
        }
        let second = rx.recv().await.expect("status work");
        match second {
            ipc::Work::Request(cmd, _, reply) => {
                assert!(matches!(
                    *cmd,
                    ipc::Method::Existing(isg_protocol::Command::Status(_))
                ));
                let _ = reply.send(Ok(ipc::Answer::Json(json!({
                    "padding": "y".repeat(MAX_FRAME)
                }))));
            }
            _ => panic!("expected status request"),
        }
    });

    let gpu_obs_req = serde_json::to_vec(&json!({
        "jsonrpc": "2.0",
        "id": 41,
        "method": "gpu.observations",
        "params": {"require_sim": true}
    }))
    .unwrap();
    let reply = send_raw_frame(&mut client, &gpu_obs_req).await;
    assert_eq!(reply["id"], 41);
    assert_eq!(reply["error"]["code"], -32603, "{reply}");
    assert_eq!(
        reply["error"]["data"],
        json!({"kind": "gpu_observations_frame_limit"}),
        "{reply}"
    );

    let status_req = serde_json::to_vec(&json!({
        "jsonrpc": "2.0",
        "id": 42,
        "method": "status",
        "params": {}
    }))
    .unwrap();
    let reply = send_raw_frame(&mut client, &status_req).await;
    assert_eq!(reply["id"], 42);
    assert_eq!(reply["error"]["code"], -32603, "{reply}");
    assert!(reply["error"].get("data").is_none(), "{reply}");

    drop(client);
    responder.await.unwrap();
    conn.await.unwrap().unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn v04_write_interlocks_block_during_maintenance_sleep_trial_scan_and_scenario() {
    use std::sync::atomic::{AtomicUsize, Ordering};

    let rig = Rig::new();
    let mut service = rig.open();
    let launched = Arc::new(AtomicUsize::new(0));
    let launched_counter = Arc::clone(&launched);
    service.gpu04.stress.set_test_launcher(move |_, _, _, run| {
        launched_counter.fetch_add(1, Ordering::SeqCst);
        run.cleaned(false);
        Ok(())
    });
    let rpc = RpcWorker::start(service).await;
    let mut monitor = rpc.monitor();
    let mut admin = rpc.admin();

    let inv = observations(&mut monitor, None).await;
    let nv = inv
        .devices
        .iter()
        .find(|d| d.binding.bdf == a())
        .unwrap()
        .binding
        .clone();
    let amd = inv
        .devices
        .iter()
        .find(|d| d.binding.vendor == GpuVendor::Amd)
        .unwrap()
        .binding
        .clone();
    let amd_state: AmdTuningState =
        result(&mut monitor, "amd.tuning.read", binding_query(&amd)).await;
    let amd_write = |binding: &GpuBinding| json!({"binding": binding, "tuning": amd_state.tuning, "require_sim": true});

    // 1. Maintenance mode on NVIDIA blocks stress.start and vf.write (-32003) while reads stay ok.
    let _: Value = result(
        &mut admin,
        "profile",
        json!({"op": "maintenance", "device": a(), "enabled": true}),
    )
    .await;
    error(&mut admin, "stress.start", stress_plan(&nv), -32003).await;
    error(&mut admin, "vf.write", vf_edit(&nv), -32003).await;
    let _: VfResult = result(&mut monitor, "vf.read", binding_query(&nv)).await;
    let _: Value = result(
        &mut admin,
        "profile",
        json!({"op": "maintenance", "device": a(), "enabled": false}),
    )
    .await;

    // 2. Active trial blocks vf.write (-32009); confirming the trial unblocks vf.write.
    let applied: ApplyReport = result(
        &mut admin,
        "apply",
        json!({
            "device": a(),
            "transaction": "vf-interlock-trial",
            "timeout_s": 30,
            "settings": [{"kind": "power_limit", "mw": 200_000}]
        }),
    )
    .await;
    assert_eq!(applied.outcome, ApplyOutcome::Applied);
    error(&mut admin, "vf.write", vf_edit(&nv), -32009).await;
    let _: Value = result(
        &mut admin,
        "confirm",
        json!({"device": a(), "transaction": "vf-interlock-trial"}),
    )
    .await;
    let _: VfResult = result(&mut admin, "vf.write", vf_edit(&nv)).await;

    // 3. Active scan blocks vf.write (-32009); cancelling and completing recovery unblocks it.
    let scan: ScanProgress = result(&mut admin, "scan-start", json!({"device": a()})).await;
    let job_id = scan.job_id.expect("active scan job id");
    error(&mut admin, "vf.write", vf_edit(&nv), -32009).await;
    let _: ScanProgress = result(
        &mut admin,
        "scan-cancel",
        json!({"device": a(), "job_id": job_id}),
    )
    .await;
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        worker_scan_step(&rpc.tx).await;
        let progress: ScanProgress =
            result(&mut monitor, "scan-status", json!({"device": a()})).await;
        if progress.phase == ScanPhase::Cancelled && progress.restored {
            break;
        }
        assert!(Instant::now() < deadline, "scan cancel recovery timed out");
    }
    let _: VfResult = result(&mut admin, "vf.write", vf_edit(&nv)).await;

    // 4. Active SimScenario blocks stress.start, vf.write, amd.tuning.write, and apply (-32009).
    let mut scenario_admin = rpc.admin();
    write_frame(
        &mut scenario_admin,
        &json!({
            "jsonrpc": "2.0",
            "id": 91,
            "method": "sim-scenario",
            "params": {"device": a(), "scenario": "watchdog-timeout"}
        }),
    )
    .await
    .unwrap();
    let wait = Instant::now();
    loop {
        let status = call(&mut monitor, "watchdog-status", json!({"device": a()})).await;
        if !status["result"]["transaction"].is_null() {
            break;
        }
        assert!(
            wait.elapsed() < Duration::from_secs(5),
            "scenario did not start"
        );
        tokio::task::yield_now().await;
    }
    error(&mut admin, "stress.start", stress_plan(&nv), -32009).await;
    error(&mut admin, "stress.start", stress_plan(&amd), -32009).await;
    error(&mut admin, "vf.write", vf_edit(&nv), -32009).await;
    error(&mut admin, "amd.tuning.write", amd_write(&amd), -32009).await;
    error(
        &mut admin,
        "apply",
        json!({
            "device": a(),
            "transaction": "scenario-blocked",
            "timeout_s": 30,
            "settings": [{"kind": "power_limit", "mw": 210_000}]
        }),
        -32009,
    )
    .await;
    worker_poll(&rpc.tx).await;
    worker_poll(&rpc.tx).await;
    let scenario_reply_bytes =
        tokio::time::timeout(Duration::from_secs(5), read_frame(&mut scenario_admin))
            .await
            .unwrap()
            .unwrap()
            .unwrap();
    let scenario_reply: Value = serde_json::from_slice(&scenario_reply_bytes).unwrap();
    assert_eq!(
        scenario_reply["result"]["applied_steps"], 2,
        "{scenario_reply}"
    );

    // 5. Sleep blocks v0.4 reads (-32001) and writes (-32001 for vf.write; -32009 for stress/amd).
    let (tx, rx) = oneshot::channel();
    rpc.tx.send(ipc::Work::Sleep(true, tx)).await.unwrap();
    rx.await.unwrap().unwrap();
    error(
        &mut monitor,
        "gpu.inventory",
        json!({"require_sim": true}),
        -32001,
    )
    .await;
    error(
        &mut monitor,
        "gpu.observations",
        json!({"require_sim": true}),
        -32001,
    )
    .await;
    error(&mut monitor, "vf.read", binding_query(&nv), -32001).await;
    error(&mut admin, "vf.write", vf_edit(&nv), -32001).await;
    error(&mut admin, "stress.start", stress_plan(&nv), -32009).await;
    error(&mut admin, "stress.start", stress_plan(&amd), -32009).await;
    error(&mut admin, "amd.tuning.write", amd_write(&amd), -32009).await;

    let (tx, rx) = oneshot::channel();
    rpc.tx.send(ipc::Work::Sleep(false, tx)).await.unwrap();
    rx.await.unwrap().unwrap();

    // 6. Maintenance mode on AMD blocks stress.start and amd.tuning.write (-32003) while reads stay ok.
    let woke = observations(&mut monitor, None).await;
    let fresh_amd = woke
        .devices
        .iter()
        .find(|d| d.binding.vendor == GpuVendor::Amd)
        .unwrap()
        .binding
        .clone();
    let _: Value = result(
        &mut admin,
        "profile",
        json!({"op": "maintenance", "device": fresh_amd.bdf, "enabled": true}),
    )
    .await;
    error(&mut admin, "stress.start", stress_plan(&fresh_amd), -32003).await;
    error(
        &mut admin,
        "amd.tuning.write",
        amd_write(&fresh_amd),
        -32003,
    )
    .await;
    let _: AmdTuningState =
        result(&mut monitor, "amd.tuning.read", binding_query(&fresh_amd)).await;

    assert_eq!(launched.load(Ordering::SeqCst), 0);
    rpc.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn non_admin_peer_is_denied_across_legacy_write_methods() {
    let rig = Rig::new();
    let rpc = RpcWorker::start(rig.open()).await;
    let mut monitor = rpc.monitor();

    let inv = observations(&mut monitor, Some(a())).await;
    let nv_uuid = inv.devices[0].binding.uuid.clone().unwrap();
    let writes_before = rig.observed()["writes"].clone();

    let sample_curve = json!({
        "points": [
            {"mv": 800.0, "base_mhz": 1200.0, "offset_mhz": 0.0},
            {"mv": 810.0, "base_mhz": 1230.0, "offset_mhz": 0.0},
            {"mv": 820.0, "base_mhz": 1260.0, "offset_mhz": 0.0}
        ],
        "lock": {"kind": "none"}
    });
    let legacy_writes = [
        (
            "apply",
            json!({
                "device": a(),
                "transaction": "deny-apply",
                "timeout_s": 30,
                "settings": [{"kind": "power_limit", "mw": 200_000}]
            }),
        ),
        (
            "confirm",
            json!({"device": a(), "transaction": "deny-confirm"}),
        ),
        ("reset", json!({"device": a()})),
        (
            "vf",
            json!({
                "op": "apply",
                "device": a(),
                "curve": sample_curve,
                "pstate": 0,
                "transaction": "deny-vf"
            }),
        ),
        (
            "fan",
            json!({"op": "manual", "device": a(), "index": 0, "percent": 50}),
        ),
        ("fan", json!({"op": "auto", "device": a(), "index": 0})),
        (
            "fan",
            json!({
                "op": "configure",
                "device": a(),
                "index": 0,
                "policy": {
                    "nodes": [
                        {"temp_c": 40.0, "percent": 40.0},
                        {"temp_c": 80.0, "percent": 80.0}
                    ],
                    "mode": "linear",
                    "hysteresis_c": 2.0,
                    "interval_ms": 1000,
                    "force_refresh": false,
                    "zero_auto": false
                }
            }),
        ),
        (
            "safeguard",
            json!({
                "op": "configure",
                "device": a(),
                "policy": {
                    "connector": "c0",
                    "source": "either",
                    "pin_limit_ma": 9000,
                    "spread_limit_ma": 3000,
                    "hold_ms": 1000,
                    "recovery_ms": 5000,
                    "ttl_ms": 2000,
                    "average_four": false
                }
            }),
        ),
        (
            "profile",
            json!({
                "op": "save",
                "profile": {
                    "version": SCHEMA_VERSION,
                    "name": "deny-prof",
                    "bdf": a(),
                    "uuid": nv_uuid,
                    "settings": [{"kind": "power_limit", "mw": 220_000}]
                }
            }),
        ),
        (
            "profile",
            json!({
                "op": "apply",
                "device": a(),
                "name": "deny-prof",
                "transaction": "deny-prof-tx"
            }),
        ),
        (
            "profile",
            json!({"op": "set_startup", "device": a(), "name": "deny-prof"}),
        ),
        (
            "profile",
            json!({"op": "maintenance", "device": a(), "enabled": true}),
        ),
        (
            "sim-inject",
            json!({"device": a(), "fault": {"kind": "temperature", "c": 55}}),
        ),
    ];

    let is_root = nix::unistd::geteuid().is_root();
    for (method, params) in legacy_writes {
        let cmd = isg_protocol::Command::decode(Request {
            jsonrpc: "2.0".into(),
            id: 7,
            method: method.into(),
            params: params.clone(),
        })
        .unwrap_or_else(|e| panic!("decode {method}: {e:?}"));
        assert!(cmd.requires_write(), "{method} must require write");

        // Unconditionally exercise non-admin denial in ipc::worker regardless of UID 0.
        let (reply, answer) = oneshot::channel();
        rpc.tx
            .send(ipc::Work::Request(
                Box::new(ipc::Method::Existing(cmd)),
                false,
                reply,
            ))
            .await
            .unwrap();
        let denied = answer.await.unwrap().err().expect("non-admin must fail");
        assert_eq!(denied.kind, ErrorKind::Permission, "{method}: {denied}");
        assert_eq!(RpcError::from(denied).code, -32003, "{method}");

        // Exercise socket-level None-group peer denial when running as non-root.
        if !is_root {
            error(&mut monitor, method, params, -32003).await;
        }
    }

    // Read-only legacy methods remain accessible to monitor peers.
    for (method, params) in [
        ("probe-caps", json!({"device": a()})),
        ("status", json!({"device": a()})),
        ("fan", json!({"op": "status", "device": a()})),
        ("safeguard", json!({"op": "status", "device": a()})),
        ("profile", json!({"op": "list", "device": a()})),
    ] {
        let _: Value = result(&mut monitor, method, params).await;
    }
    assert_eq!(rig.observed()["writes"], writes_before);
    rpc.stop().await;
}
