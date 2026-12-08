use super::desktop::{call, open_connection, worker_poll};
use super::*;
use serde::de::DeserializeOwned;
use serde_json::json;
use std::sync::Arc;
use tokio::{
    net::UnixStream,
    sync::{mpsc, oneshot, watch},
};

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
