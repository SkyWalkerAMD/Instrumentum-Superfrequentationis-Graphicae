use super::desktop::{call, open_connection, worker_poll};
use super::*;
use serde::de::DeserializeOwned;
use serde_json::json;
use std::fs::{self, Permissions};
use std::os::unix::fs::{symlink, PermissionsExt};
use std::sync::Arc;
use tokio::{
    net::UnixStream,
    sync::{mpsc, oneshot, watch},
};

const PHYS_AMD_BDF: &str = "0000:05:00.0";
const SIM_AMD_BDF: &str = "0000:7e:00.0";
const OD: &str = "OD_SCLK:\n0: 500Mhz\n1: 2400Mhz\nOD_VDDGFX_OFFSET:\n-25mV\n";
const OD_RANGE: &str = "OD_RANGE:\nSCLK: 450Mhz 2900Mhz\nVDDGFX_OFFSET: -125mV 35mV\n";
const FAN: &str = "OD_FAN_CURVE:\n0: 31C 11%\n1: 43C 21%\n2: 57C 44%\n3: 68C 62%\n4: 89C 94%\n";
const FAN_RANGE: &str =
    "OD_RANGE:\nFAN_CURVE(hotspot temp): 20C 100C\nFAN_CURVE(fan speed): 0% 100%\n";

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

    async fn queued_v04(&self, method: &str, params: Value, admin: bool) -> IsgResult<Value> {
        let cmd = V04Command::decode(&Request {
            jsonrpc: "2.0".into(),
            id: 7,
            method: method.into(),
            params,
        })
        .unwrap()
        .unwrap();
        let (reply, answer) = oneshot::channel();
        self.tx
            .send(ipc::Work::Request(
                Box::new(ipc::Method::V04(cmd)),
                admin,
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

async fn result<T: DeserializeOwned>(s: &mut UnixStream, method: &str, params: Value) -> T {
    let mut reply = call(s, method, params).await;
    assert!(reply.get("result").is_some(), "{method}: {reply}");
    serde_json::from_value(reply["result"].take()).unwrap()
}

async fn error(s: &mut UnixStream, method: &str, params: Value, code: i32) {
    let reply = call(s, method, params).await;
    assert_eq!(reply["error"]["code"], code, "{method}: {reply}");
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
    fs::write(&path, payload).unwrap();
    isg_telemetry_bus::Replay::open(&path).unwrap()
}

fn valid_edid_128() -> [u8; 128] {
    let mut block = [0u8; 128];
    block[..8].copy_from_slice(&[0x00, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0x00]);
    block[10] = 0x42;
    let sum = block[..127].iter().fold(0u8, |acc, &b| acc.wrapping_add(b));
    block[127] = 0u8.wrapping_sub(sum);
    block
}

fn build_fake_amd_sysfs(sys: &Path) -> PathBuf {
    let pci = sys.join("bus/pci/devices");
    let driver = sys.join("bus/pci/drivers/amdgpu");
    let device = sys.join("devices/pci0000:05").join(PHYS_AMD_BDF);
    fs::create_dir_all(&pci).unwrap();
    fs::create_dir_all(&driver).unwrap();
    fs::create_dir_all(device.join("gpu_od/fan_ctrl")).unwrap();
    fs::create_dir_all(device.join("hwmon/hwmon0")).unwrap();
    fs::create_dir_all(device.join("drm/card0/card0-DP-1")).unwrap();
    fs::create_dir_all(device.join("drm/card0/card0-HDMI-A-1")).unwrap();

    symlink(&device, pci.join(PHYS_AMD_BDF)).unwrap();
    symlink(&driver, device.join("driver")).unwrap();
    symlink(&device, device.join("hwmon/hwmon0/device")).unwrap();

    for (name, value) in [
        ("vendor", "0x1002\n"),
        ("device", "0x744c\n"),
        ("class", "0x030000\n"),
        ("gpu_busy_percent", "12\n"),
        ("mem_busy_percent", "7\n"),
        ("mem_info_vram_used", "1073741824\n"),
        ("mem_info_vram_total", "17179869184\n"),
    ] {
        fs::write(device.join(name), value).unwrap();
    }
    fs::write(device.join("hwmon/hwmon0/name"), "amdgpu\n").unwrap();
    fs::write(device.join("hwmon/hwmon0/temp1_label"), "edge\n").unwrap();
    fs::write(device.join("hwmon/hwmon0/temp1_input"), "45000\n").unwrap();

    let od_path = device.join("pp_od_clk_voltage");
    let fan_path = device.join("gpu_od/fan_ctrl/fan_curve");
    fs::write(&od_path, format!("{OD}{OD_RANGE}")).unwrap();
    fs::write(&fan_path, format!("{FAN}{FAN_RANGE}")).unwrap();
    fs::set_permissions(&od_path, Permissions::from_mode(0o444)).unwrap();
    fs::set_permissions(&fan_path, Permissions::from_mode(0o444)).unwrap();

    let dp1 = device.join("drm/card0/card0-DP-1");
    fs::write(dp1.join("status"), "connected\n").unwrap();
    fs::write(dp1.join("enabled"), "enabled\n").unwrap();
    fs::write(dp1.join("dpms"), "On\n").unwrap();
    fs::write(dp1.join("modes"), "3840x2160\n2560x1440\n").unwrap();
    fs::write(dp1.join("edid"), valid_edid_128()).unwrap();

    let hdmi = device.join("drm/card0/card0-HDMI-A-1");
    fs::write(hdmi.join("status"), "disconnected\n").unwrap();
    fs::write(hdmi.join("enabled"), "disabled\n").unwrap();
    fs::write(hdmi.join("dpms"), "Off\n").unwrap();
    fs::write(hdmi.join("modes"), "").unwrap();
    fs::write(hdmi.join("edid"), b"").unwrap();

    device
}

fn find_reading<'a>(obs: &'a GpuObservation, channel: &str, metric: &str) -> &'a Reading {
    obs.readings
        .iter()
        .find(|r| r.key.channel_id == channel && r.key.metric == metric)
        .unwrap_or_else(|| panic!("missing reading {channel}/{metric}"))
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn physical_amd_framed_ipc_inventory_observations_drm_tuning_refusal_stale_and_non_admin() {
    let dir = tempfile::tempdir().unwrap();
    let sys_root = dir.path().join("fake-sys");
    let device_dir = build_fake_amd_sysfs(&sys_root);
    let od_before = fs::read(device_dir.join("pp_od_clk_voltage")).unwrap();
    let fan_before = fs::read(device_dir.join("gpu_od/fan_ctrl/fan_curve")).unwrap();

    let mut service = offline_service(dir.path(), false);
    service
        .gpu04
        .set_amd_observer(isg_amdgpu::AmdObserver::with_root(&sys_root));
    service.gpu04.set_drm_sys_root(sys_root.clone());

    let rpc = RpcWorker::start(service).await;
    let mut monitor = rpc.monitor();
    let mut admin = rpc.admin();

    let bdf: PciBdf = PHYS_AMD_BDF.parse().unwrap();

    // 1. gpu.inventory (hardware mode, require_sim = false).
    let inv: GpuObservations = result(
        &mut monitor,
        "gpu.inventory",
        json!({"device": bdf, "require_sim": false}),
    )
    .await;
    inv.validate().unwrap();
    assert!(!inv.simulated);
    assert_eq!(inv.devices.len(), 1);
    let binding = inv.devices[0].binding.clone();
    assert_eq!(binding.bdf, bdf);
    assert_eq!(binding.vendor, GpuVendor::Amd);
    assert_eq!(binding.uuid, None);
    assert_eq!(inv.devices[0].provider, "amdgpu-sysfs");
    assert!(inv.devices[0].readings.is_empty());

    // 2. gpu.observations (amdgpu-sysfs + drm-sysfs with monotonic sample_seq).
    let obs1: GpuObservations = result(
        &mut monitor,
        "gpu.observations",
        json!({"device": bdf, "require_sim": false}),
    )
    .await;
    obs1.validate().unwrap();
    assert!(!obs1.simulated);
    assert_eq!(obs1.devices.len(), 1);
    let gpu1 = &obs1.devices[0];
    assert_eq!(gpu1.binding, binding);
    assert_eq!(
        find_reading(gpu1, "gpu_busy_percent", "gpu_utilization").value,
        Some(12.0)
    );
    assert_eq!(
        find_reading(gpu1, "hwmon/hwmon0/temp1_input", "gpu_temperature").value,
        Some(45.0)
    );
    let drm_count1 = find_reading(gpu1, "drm", "connector_count");
    assert_eq!(drm_count1.key.provider, crate::drm_display04::PROVIDER);
    assert_eq!(drm_count1.value, Some(2.0));
    let drm_seq1 = drm_count1.sample_seq.unwrap();
    assert_eq!(
        find_reading(gpu1, "card0-DP-1", "connector_connected").value,
        Some(1.0)
    );
    assert_eq!(
        find_reading(gpu1, "card0-DP-1", "connector_enabled").value,
        Some(1.0)
    );
    assert_eq!(
        find_reading(gpu1, "card0-DP-1", "connector_dpms").value,
        Some(0.0)
    );
    assert_eq!(
        find_reading(gpu1, "card0-DP-1", "connector_modes_count").value,
        Some(2.0)
    );
    assert_eq!(
        find_reading(gpu1, "card0-DP-1", "connector_edid_present").value,
        Some(1.0)
    );
    assert_eq!(
        find_reading(gpu1, "card0-HDMI-A-1", "connector_connected").value,
        Some(0.0)
    );
    assert_eq!(
        find_reading(gpu1, "card0-HDMI-A-1", "connector_dpms").value,
        Some(3.0)
    );
    assert_eq!(
        find_reading(gpu1, "card0-HDMI-A-1", "connector_modes_count").value,
        Some(0.0)
    );
    assert_eq!(
        find_reading(gpu1, "card0-HDMI-A-1", "connector_edid_present").value,
        Some(0.0)
    );

    let obs2: GpuObservations = result(
        &mut monitor,
        "gpu.observations",
        json!({"device": bdf, "require_sim": false}),
    )
    .await;
    let drm_seq2 = find_reading(&obs2.devices[0], "drm", "connector_count")
        .sample_seq
        .unwrap();
    assert!(drm_seq2 > drm_seq1);

    // 3. amd.tuning.read succeeds read-only on physical fake sysfs.
    let state: AmdTuningState = result(
        &mut monitor,
        "amd.tuning.read",
        json!({"binding": binding, "require_sim": false}),
    )
    .await;
    assert!(!state.simulated);
    assert_eq!(state.binding, binding);
    assert_eq!(state.tuning.core_min_mhz, 500);
    assert_eq!(state.tuning.core_max_mhz, 2400);
    assert_eq!(state.tuning.voltage_offset_mv, -25);
    assert_eq!(state.tuning.fan_curve.len(), 5);

    // 4. amd.tuning.write: non-admin fails with Permission (-32003), admin fails closed with Unsupported (-32004) + zero sysfs writes.
    let write_params = json!({"binding": binding, "tuning": state.tuning, "require_sim": false});
    assert_eq!(
        rpc.queued_v04("amd.tuning.write", write_params.clone(), false)
            .await
            .unwrap_err()
            .kind,
        ErrorKind::Permission
    );
    if !nix::unistd::geteuid().is_root() {
        error(
            &mut monitor,
            "amd.tuning.write",
            write_params.clone(),
            -32003,
        )
        .await;
    }
    error(&mut admin, "amd.tuning.write", write_params.clone(), -32004).await;
    assert_eq!(
        fs::read(device_dir.join("pp_od_clk_voltage")).unwrap(),
        od_before
    );
    assert_eq!(
        fs::read(device_dir.join("gpu_od/fan_ctrl/fan_curve")).unwrap(),
        fan_before
    );

    // 5. Maintenance enable + disable round-trip on physical AMD GPU works cleanly.
    let maint_on: Value = result(
        &mut admin,
        "profile",
        json!({"op": "maintenance", "device": bdf, "enabled": true}),
    )
    .await;
    assert_eq!(maint_on["maintenance"], json!(true));
    error(&mut admin, "amd.tuning.write", write_params.clone(), -32003).await;
    let maint_off: Value = result(
        &mut admin,
        "profile",
        json!({"op": "maintenance", "device": bdf, "enabled": false}),
    )
    .await;
    assert_eq!(maint_off["maintenance"], json!(false));
    error(&mut admin, "amd.tuning.write", write_params.clone(), -32004).await;

    // 6. Driver rebind invalidates old binding -> stale (-32010) on read and write.
    let driver = sys_root.join("bus/pci/drivers/amdgpu");
    let replacement = device_dir.join("driver-replacement");
    symlink(&driver, &replacement).unwrap();
    fs::rename(&replacement, device_dir.join("driver")).unwrap();

    error(
        &mut monitor,
        "amd.tuning.read",
        json!({"binding": binding, "require_sim": false}),
        -32010,
    )
    .await;
    error(&mut admin, "amd.tuning.write", write_params, -32010).await;

    let refreshed_inv: GpuObservations = result(
        &mut monitor,
        "gpu.inventory",
        json!({"device": bdf, "require_sim": false}),
    )
    .await;
    let new_binding = refreshed_inv.devices[0].binding.clone();
    assert_ne!(new_binding.generation, binding.generation);
    let refreshed_state: AmdTuningState = result(
        &mut monitor,
        "amd.tuning.read",
        json!({"binding": new_binding, "require_sim": false}),
    )
    .await;
    assert_eq!(refreshed_state.binding, new_binding);

    // 7. Physical AMD GPU that enters maintenance and is then unbound can still clear maintenance.
    let _: Value = result(
        &mut admin,
        "profile",
        json!({"op": "maintenance", "device": bdf, "enabled": true}),
    )
    .await;
    fs::remove_file(sys_root.join("bus/pci/devices").join(PHYS_AMD_BDF)).unwrap();
    error(
        &mut monitor,
        "gpu.inventory",
        json!({"device": bdf, "require_sim": false}),
        -32005,
    )
    .await;
    let cleared_unbound: Value = result(
        &mut admin,
        "profile",
        json!({"op": "maintenance", "device": bdf, "enabled": false}),
    )
    .await;
    assert_eq!(cleared_unbound["maintenance"], json!(false));

    rpc.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn amd_maintenance_mode_round_trip_never_locks_out_online_or_lost_cards() {
    // 1. Mixed NVIDIA + simulated AMD daemon: enable -> lockout -> disable -> writable again,
    //    plus clearing maintenance even after AMD device_loss, while keeping unknown BDF rejection.
    let rig = Rig::new();
    let rpc = RpcWorker::start(rig.open()).await;
    let mut monitor = rpc.monitor();
    let mut admin = rpc.admin();

    let amd_bdf: PciBdf = SIM_AMD_BDF.parse().unwrap();
    let inv: GpuObservations = result(
        &mut monitor,
        "gpu.inventory",
        json!({"device": amd_bdf, "require_sim": true}),
    )
    .await;
    let amd = inv.devices[0].binding.clone();
    let state: AmdTuningState = result(
        &mut monitor,
        "amd.tuning.read",
        json!({"binding": amd, "require_sim": true}),
    )
    .await;

    let enabled: Value = result(
        &mut admin,
        "profile",
        json!({"op": "maintenance", "device": amd_bdf, "enabled": true}),
    )
    .await;
    assert_eq!(enabled["maintenance"], json!(true));

    let mut edited = state.tuning.clone();
    edited.voltage_offset_mv = -15;
    error(
        &mut admin,
        "amd.tuning.write",
        json!({"binding": amd, "tuning": edited, "require_sim": true}),
        -32003,
    )
    .await;
    error(
        &mut admin,
        "stress.start",
        json!({"binding": amd, "workload": "vram", "expected_min_work": 65536, "timeout_ms": 3000, "seed": 1, "require_sim": true}),
        -32003,
    )
    .await;

    // Disable maintenance on online AMD GPU succeeds and restores writability.
    let disabled: Value = result(
        &mut admin,
        "profile",
        json!({"op": "maintenance", "device": amd_bdf, "enabled": false}),
    )
    .await;
    assert_eq!(disabled["maintenance"], json!(false));

    let written: AmdTuningState = result(
        &mut admin,
        "amd.tuning.write",
        json!({"binding": amd, "tuning": edited, "require_sim": true}),
    )
    .await;
    assert_eq!(written.tuning.voltage_offset_mv, -15);

    // Re-enable maintenance, lose the AMD device, then clear maintenance while offline.
    let _: Value = result(
        &mut admin,
        "profile",
        json!({"op": "maintenance", "device": amd_bdf, "enabled": true}),
    )
    .await;
    let _: Value = result(
        &mut admin,
        "sim-inject",
        json!({"device": amd_bdf, "fault": {"kind": "amd_scenario", "scenario": "device_loss"}}),
    )
    .await;
    let cleared_offline: Value = result(
        &mut admin,
        "profile",
        json!({"op": "maintenance", "device": amd_bdf, "enabled": false}),
    )
    .await;
    assert_eq!(cleared_offline["maintenance"], json!(false));

    // Reconnect and confirm AMD GPU is writable again (never permanently stranded).
    let _: Value = result(
        &mut admin,
        "sim-inject",
        json!({"device": amd_bdf, "fault": {"kind": "reconnect"}}),
    )
    .await;
    let inv2: GpuObservations = result(
        &mut monitor,
        "gpu.inventory",
        json!({"device": amd_bdf, "require_sim": true}),
    )
    .await;
    let amd2 = inv2.devices[0].binding.clone();
    edited.voltage_offset_mv = -20;
    let written2: AmdTuningState = result(
        &mut admin,
        "amd.tuning.write",
        json!({"binding": amd2, "tuning": edited, "require_sim": true}),
    )
    .await;
    assert_eq!(written2.tuning.voltage_offset_mv, -20);

    // Unknown BDF not in maintenance still fails closed with DeviceLost (-32005).
    error(
        &mut admin,
        "profile",
        json!({"op": "maintenance", "device": "0000:99:00.0", "enabled": false}),
        -32005,
    )
    .await;

    // NVML card still enforces NVML identity verification (fails after ReplaceDevice pre-poll).
    let _: Value = result(
        &mut admin,
        "profile",
        json!({"op": "maintenance", "device": a(), "enabled": true}),
    )
    .await;
    isg_sim::program_socket(
        &rig.socket(),
        &a(),
        isg_sim::Program::Inject {
            fault: SimFault::LoseDevice,
        },
    )
    .unwrap();
    error(
        &mut admin,
        "profile",
        json!({"op": "maintenance", "device": a(), "enabled": false}),
        -32005,
    )
    .await;

    rpc.stop().await;

    // 2. Post-poll absent NVML card (removed from self.caps after enumerate) must STILL
    //    reject maintenance enabled=false rather than bypassing NVML identity verification.
    let post_poll_rig = Rig::new();
    let mut nv_service = post_poll_rig.open();
    assert!(
        nv_service.caps.iter().any(|c| c.identity.bdf == a()),
        "NVML GPU must be present before LoseDevice"
    );
    nv_service
        .dispatch(isg_protocol::Command::Profile(
            ProfileRequest::Maintenance {
                device: a(),
                enabled: true,
            },
        ))
        .unwrap();
    isg_sim::program_socket(
        &post_poll_rig.socket(),
        &a(),
        isg_sim::Program::Inject {
            fault: SimFault::LoseDevice,
        },
    )
    .unwrap();
    nv_service.enumerate().unwrap();
    assert!(
        nv_service.caps.iter().all(|c| c.identity.bdf != a()),
        "lost NVML GPU must be absent from self.caps post-enumerate"
    );
    assert_eq!(
        nv_service
            .dispatch(isg_protocol::Command::Profile(
                ProfileRequest::Maintenance {
                    device: a(),
                    enabled: false,
                },
            ))
            .unwrap_err()
            .kind,
        ErrorKind::DeviceLost
    );
    assert!(nv_service.store.maintenance(&a()).unwrap());
    drop(nv_service);
    drop(post_poll_rig);

    // 3. AMD-only simulated daemon (NVML offline): maintenance enable + disable succeeds.
    let dir = tempfile::tempdir().unwrap();
    let off_rpc = RpcWorker::start(offline_service(dir.path(), true)).await;
    let mut off_admin = off_rpc.admin();
    let _: Value = result(
        &mut off_admin,
        "profile",
        json!({"op": "maintenance", "device": amd_bdf, "enabled": true}),
    )
    .await;
    let off_clear: Value = result(
        &mut off_admin,
        "profile",
        json!({"op": "maintenance", "device": amd_bdf, "enabled": false}),
    )
    .await;
    assert_eq!(off_clear["maintenance"], json!(false));
    off_rpc.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn sim_amdgpu_shares_virtual_clock_domain_and_emits_simulated_drm_readings() {
    let rig = Rig::new();
    let rpc = RpcWorker::start(rig.open()).await;
    let mut monitor = rpc.monitor();
    let mut admin = rpc.admin();

    let adv: Value = result(
        &mut admin,
        "sim-inject",
        json!({"device": a(), "fault": {"kind": "advance", "ms": 5000}}),
    )
    .await;
    let virtual_now = adv["now_ns"].as_u64().unwrap();
    assert!(virtual_now >= 5_000_000_000);
    // Refresh an NVML sensor reading at the advanced virtual clock so sim.nvml also proves
    // exact virtual_now clock parity alongside sim-amdgpu and both GPUs' drm-sysfs readings.
    let _: Value = result(
        &mut admin,
        "sim-inject",
        json!({"device": a(), "fault": {"kind": "temperature", "c": 61}}),
    )
    .await;

    let obs: GpuObservations = result(
        &mut monitor,
        "gpu.observations",
        json!({"require_sim": true}),
    )
    .await;
    obs.validate().unwrap();
    assert!(obs.simulated);
    let encoded_len = serde_json::to_vec(&obs).unwrap().len();
    assert!(
        encoded_len <= MAX_FRAME,
        "unscoped sim gpu.observations exceeded MAX_FRAME: {encoded_len}"
    );

    let nv = obs
        .devices
        .iter()
        .find(|d| d.binding.bdf == a())
        .expect("NVML sim GPU");
    let amd = obs
        .devices
        .iter()
        .find(|d| d.binding.vendor == GpuVendor::Amd)
        .expect("AMD sim GPU");

    let nv_temp = find_reading(nv, "gpu", "gpu_temperature");
    assert_eq!(nv_temp.key.provider, "sim.nvml");
    assert_eq!(nv_temp.status, SampleStatus::Ok);
    assert_eq!(nv_temp.value, Some(61.0));
    assert_eq!(nv_temp.collected_at_mono_ns, Some(virtual_now));
    let nv_max_ts = nv
        .readings
        .iter()
        .filter(|r| r.key.provider == "sim.nvml" && r.status == SampleStatus::Ok)
        .filter_map(|r| r.collected_at_mono_ns)
        .max()
        .unwrap();
    let amd_ts = amd
        .readings
        .iter()
        .find(|r| r.key.provider == "sim-amdgpu" && r.status == SampleStatus::Ok)
        .unwrap()
        .collected_at_mono_ns
        .unwrap();
    assert_eq!(nv_max_ts, virtual_now);
    assert_eq!(
        amd_ts, virtual_now,
        "sim-amdgpu ({amd_ts}) must share the same virtual clock domain as sim.nvml ({virtual_now})"
    );

    for gpu in [nv, amd] {
        let count = find_reading(gpu, "drm", "connector_count");
        assert_eq!(count.key.provider, crate::drm_display04::PROVIDER);
        assert_eq!(count.status, SampleStatus::Ok);
        assert_eq!(count.value, Some(1.0));
        assert!(count.sample_seq.is_some());
        assert_eq!(count.collected_at_mono_ns, Some(virtual_now));
        for (metric, expected) in [
            ("connector_connected", 1.0),
            ("connector_enabled", 1.0),
            ("connector_dpms", 0.0),
            ("connector_modes_count", 4.0),
            ("connector_edid_present", 1.0),
        ] {
            let reading = find_reading(gpu, "card0-DP-1", metric);
            assert_eq!(reading.key.provider, crate::drm_display04::PROVIDER);
            assert_eq!(reading.status, SampleStatus::Ok);
            assert_eq!(reading.value, Some(expected));
            assert_eq!(reading.sample_seq, count.sample_seq);
            assert_eq!(reading.collected_at_mono_ns, Some(virtual_now));
        }
    }

    rpc.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn v2_recording_captures_one_to_zero_disappearance_and_immediate_vf_and_amd_writes() {
    // 1. 1 -> 0 GPU disappearance recorded once without empty-recording spam.
    let dir = tempfile::tempdir().unwrap();
    let off_rpc = RpcWorker::start(offline_service(dir.path(), true)).await;
    let mut off_monitor = off_rpc.monitor();
    let mut off_admin = off_rpc.admin();
    let amd_bdf: PciBdf = SIM_AMD_BDF.parse().unwrap();

    let rec1: RecordStatus = result(&mut off_admin, "record-start", json!({"version": 2})).await;
    worker_poll(&off_rpc.tx).await;
    let _: Value = result(
        &mut off_admin,
        "sim-inject",
        json!({"device": amd_bdf, "fault": {"kind": "amd_scenario", "scenario": "device_loss"}}),
    )
    .await;
    // Extra polls while at 0 devices must not spam duplicate empty observations.
    worker_poll(&off_rpc.tx).await;
    worker_poll(&off_rpc.tx).await;

    let stop1: RecordStatus = result(&mut off_admin, "record-stop", json!({})).await;
    assert_eq!(stop1.dropped, 0);
    let payload1 = download_recording(&mut off_monitor, rec1.recording_id, stop1.bytes).await;
    let lines1 = parse_recording_lines(&payload1);
    let obs_events: Vec<&GpuObservations> = lines1
        .iter()
        .filter_map(|line| match &line.event {
            RecordingEvent::GpuObservations { observations } => Some(observations.as_ref()),
            _ => None,
        })
        .collect();
    assert!(
        obs_events.iter().any(|o| o.devices.len() == 1),
        "expected initial 1-GPU observation"
    );
    assert_eq!(
        obs_events.iter().filter(|o| o.devices.is_empty()).count(),
        1,
        "expected exactly one 1->0 disappearance event without spam"
    );
    let replay1 = open_replay(dir.path(), "disappear.jsonl", &payload1);
    let latest = replay1
        .observations_at(replay1.duration_ns())
        .expect("latest v2 observation");
    assert!(latest.observations.devices.is_empty());

    // Starting a new v2 session while already at 0 devices must not emit empty observations.
    let rec_empty: RecordStatus =
        result(&mut off_admin, "record-start", json!({"version": 2})).await;
    worker_poll(&off_rpc.tx).await;
    let stop_empty: RecordStatus = result(&mut off_admin, "record-stop", json!({})).await;
    assert_eq!(stop_empty.recording_id, rec_empty.recording_id);
    assert_eq!(stop_empty.bytes, 0);
    off_rpc.stop().await;

    // 2. Immediate v2 observation capture on vf.write and amd.tuning.write (< 500ms, no poll).
    let rig = Rig::new();
    let rpc = RpcWorker::start(rig.open()).await;
    let mut monitor = rpc.monitor();
    let mut admin = rpc.admin();

    let inv: GpuObservations =
        result(&mut monitor, "gpu.inventory", json!({"require_sim": true})).await;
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
    let amd_state: AmdTuningState = result(
        &mut monitor,
        "amd.tuning.read",
        json!({"binding": amd, "require_sim": true}),
    )
    .await;

    let rec2: RecordStatus = result(&mut admin, "record-start", json!({"version": 2})).await;
    worker_poll(&rpc.tx).await;

    let mut updated = amd_state.tuning.clone();
    updated.voltage_offset_mv = -45;
    let _: AmdTuningState = result(
        &mut admin,
        "amd.tuning.write",
        json!({"binding": amd, "tuning": updated, "require_sim": true}),
    )
    .await;
    let _: VfResult = result(
        &mut admin,
        "vf.write",
        json!({"binding": nv, "domain": "graphics", "points": [{"index": 7, "offset_mhz": 20}], "require_sim": true}),
    )
    .await;

    let stop2: RecordStatus = result(&mut admin, "record-stop", json!({})).await;
    assert_eq!(stop2.dropped, 0);
    let payload2 = download_recording(&mut monitor, rec2.recording_id, stop2.bytes).await;
    let lines2 = parse_recording_lines(&payload2);
    assert!(lines2
        .windows(2)
        .all(|pair| pair[0].at_mono_ns <= pair[1].at_mono_ns));
    let obs_lines2: Vec<(u64, &GpuObservations)> = lines2
        .iter()
        .filter_map(|line| match &line.event {
            RecordingEvent::GpuObservations { observations } => {
                Some((line.at_mono_ns, observations.as_ref()))
            }
            _ => None,
        })
        .collect();
    assert!(
        obs_lines2.len() >= 3,
        "expected initial + amd.tuning.write + vf.write v2 observation captures, got {}",
        obs_lines2.len()
    );
    let last_obs = obs_lines2.last().unwrap().1;
    let last_amd = last_obs
        .devices
        .iter()
        .find(|d| d.binding.vendor == GpuVendor::Amd)
        .unwrap();
    assert_eq!(
        find_reading(last_amd, "tuning", "configured_voltage_offset").value,
        Some(-45.0)
    );
    // All simulated readings inside every v2 line must stay on the line's virtual clock domain.
    for (line_ts, obs) in &obs_lines2 {
        for dev in &obs.devices {
            for reading in &dev.readings {
                if let Some(collected) = reading.collected_at_mono_ns {
                    assert!(
                        collected <= *line_ts,
                        "reading {:?} collected_at_mono_ns ({collected}) exceeded line at_mono_ns ({line_ts})",
                        reading.key
                    );
                }
            }
        }
    }

    rpc.stop().await;
}
