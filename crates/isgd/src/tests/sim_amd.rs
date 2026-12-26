use super::*;

const SIM_AMD_BDF: &str = "0000:7e:00.0";

fn amd_bdf() -> PciBdf {
    SIM_AMD_BDF.parse().unwrap()
}

fn amd_inject_params(fault: Value) -> Value {
    json!({"device": amd_bdf(), "fault": fault})
}

async fn inject_amd(admin: &mut UnixStream, fault: Value) -> Value {
    let reply: Value = result(admin, "sim-inject", amd_inject_params(fault)).await;
    assert_eq!(reply["injected"], json!(true));
    assert!(reply["now_ns"].as_u64().is_some());
    assert!(reply["bus_epoch"].as_u64().is_some());
    reply
}

fn find_reading<'a>(obs: &'a GpuObservation, channel: &str, metric: &str) -> &'a Reading {
    obs.readings
        .iter()
        .find(|r| r.key.channel_id == channel && r.key.metric == metric)
        .unwrap_or_else(|| panic!("missing reading {channel}/{metric}"))
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn sim_amd_offline_nvml_fault_and_scenario_matrix() {
    let dir = tempfile::tempdir().unwrap();
    let mut service = offline_service(dir.path(), true);
    service.gpu04.new_epoch(LARGE_GENERATION);
    let rpc = RpcWorker::start(service).await;
    let mut monitor = rpc.monitor();
    let mut admin = rpc.admin();

    let initial = observations(&mut monitor, Some(amd_bdf())).await;
    assert_eq!(initial.devices.len(), 1);
    let binding = initial.devices[0].binding.clone();
    assert_eq!(binding.vendor, GpuVendor::Amd);
    assert_eq!(binding.uuid.as_deref(), Some("SIM-AMD-7E00"));
    assert_eq!(binding.generation, LARGE_GENERATION);

    // 1. OverdriveClamp tightens capabilities, snaps stored tuning, rejects strict out-of-range
    //    writes with -32602, and snaps when clamp=true.
    inject_amd(
        &mut admin,
        json!({"kind": "amd_scenario", "scenario": "overdrive_clamp"}),
    )
    .await;
    let clamped_state: AmdTuningState =
        result(&mut monitor, "amd.tuning.read", binding_query(&binding)).await;
    assert_eq!(clamped_state.capabilities.core_max_mhz.unwrap().max, 2200);
    assert_eq!(
        clamped_state.capabilities.core_max_mhz.unwrap().step,
        Some(50)
    );
    assert_eq!(
        clamped_state.capabilities.voltage_offset_mv.unwrap().min,
        -100
    );
    assert_eq!(clamped_state.capabilities.voltage_offset_mv.unwrap().max, 0);
    assert_eq!(clamped_state.tuning.core_max_mhz, 2200);

    let mut out_of_range = clamped_state.tuning.clone();
    out_of_range.core_max_mhz = 2400;
    out_of_range.voltage_offset_mv = -34;
    error(
        &mut admin,
        "amd.tuning.write",
        json!({"binding": binding, "tuning": out_of_range, "clamp": false, "require_sim": true}),
        -32602,
    )
    .await;
    let still_unchanged: AmdTuningState =
        result(&mut monitor, "amd.tuning.read", binding_query(&binding)).await;
    assert_eq!(still_unchanged.tuning, clamped_state.tuning);

    let snapped: AmdTuningState = result(
        &mut admin,
        "amd.tuning.write",
        json!({"binding": binding, "tuning": out_of_range, "clamp": true, "require_sim": true}),
    )
    .await;
    assert_eq!(snapped.tuning.core_max_mhz, 2200);
    assert_eq!(snapped.tuning.voltage_offset_mv, -30);

    // 2. ReadUnsupported rejects amd.tuning.read with -32004 while keeping sensors Ok and marking
    //    OverDrive configured_* readings Unsupported with None values.
    inject_amd(
        &mut admin,
        json!({"kind": "amd_scenario", "scenario": "read_unsupported"}),
    )
    .await;
    error(
        &mut monitor,
        "amd.tuning.read",
        binding_query(&binding),
        -32004,
    )
    .await;
    let obs = observations(&mut monitor, Some(amd_bdf())).await;
    let gpu = &obs.devices[0];
    assert_eq!(
        find_reading(gpu, "idle", "gpu_utilization").status,
        SampleStatus::Ok
    );
    assert_eq!(
        find_reading(gpu, "idle", "gpu_utilization").value,
        Some(0.0)
    );
    assert_eq!(
        find_reading(gpu, "edge", "gpu_temperature").status,
        SampleStatus::Ok
    );
    let configured_v = find_reading(gpu, "tuning", "configured_voltage_offset");
    assert_eq!(configured_v.status, SampleStatus::Unsupported);
    assert_eq!(configured_v.value, None);
    assert_eq!(configured_v.sample_seq, None);
    assert_eq!(configured_v.collected_at_mono_ns, None);

    // Direct AmdTuningFault with optional omitted write field passes ipc::decode known_keys().
    inject_amd(
        &mut admin,
        json!({"kind": "amd_tuning_fault", "read": "permission"}),
    )
    .await;
    error(
        &mut monitor,
        "amd.tuning.read",
        binding_query(&binding),
        -32003,
    )
    .await;
    let perm_obs = observations(&mut monitor, Some(amd_bdf())).await;
    assert_eq!(
        find_reading(&perm_obs.devices[0], "tuning", "configured_core_max_clock").status,
        SampleStatus::PermissionDenied
    );

    // Direct AmdTuningCaps omitting voltage_offset_mv fails readback as Unsupported (-32004).
    inject_amd(
        &mut admin,
        json!({"kind": "amd_tuning_fault", "read": null, "write": null}),
    )
    .await;
    let mut missing_voltage = clamped_state.capabilities.clone();
    missing_voltage.voltage_offset_mv = None;
    inject_amd(
        &mut admin,
        json!({"kind": "amd_tuning_caps", "capabilities": missing_voltage}),
    )
    .await;
    error(
        &mut monitor,
        "amd.tuning.read",
        binding_query(&binding),
        -32004,
    )
    .await;
    inject_amd(&mut admin, json!({"kind": "clear_faults"})).await;

    // 3. WriteUnsupported allows read, refuses write with -32004, and leaves tuning untouched.
    inject_amd(
        &mut admin,
        json!({"kind": "amd_scenario", "scenario": "write_unsupported"}),
    )
    .await;
    let before_write: AmdTuningState =
        result(&mut monitor, "amd.tuning.read", binding_query(&binding)).await;
    let mut attempt = before_write.tuning.clone();
    attempt.voltage_offset_mv = -50;
    error(
        &mut admin,
        "amd.tuning.write",
        json!({"binding": binding, "tuning": attempt, "require_sim": true}),
        -32004,
    )
    .await;
    let after_write: AmdTuningState =
        result(&mut monitor, "amd.tuning.read", binding_query(&binding)).await;
    assert_eq!(after_write.tuning, before_write.tuning);

    // 4. Temperature, Stale, and ClearFaults.
    inject_amd(&mut admin, json!({"kind": "temperature", "c": 73})).await;
    let warm = observations(&mut monitor, Some(amd_bdf())).await;
    let temp = find_reading(&warm.devices[0], "edge", "gpu_temperature");
    assert_eq!(temp.status, SampleStatus::Ok);
    assert_eq!(temp.value, Some(73.0));
    error(
        &mut admin,
        "sim-inject",
        amd_inject_params(json!({"kind": "temperature", "c": 999})),
        -32602,
    )
    .await;

    inject_amd(
        &mut admin,
        json!({"kind": "stale", "metric": "temperature"}),
    )
    .await;
    let stale_temp = observations(&mut monitor, Some(amd_bdf())).await;
    let temp = find_reading(&stale_temp.devices[0], "edge", "gpu_temperature");
    assert_eq!(temp.status, SampleStatus::Timeout);
    assert_eq!(temp.value, None);
    assert_eq!(temp.sample_seq, None);
    assert_eq!(temp.collected_at_mono_ns, None);
    assert_eq!(
        find_reading(&stale_temp.devices[0], "idle", "gpu_utilization").status,
        SampleStatus::Ok
    );

    inject_amd(&mut admin, json!({"kind": "stale", "metric": "all"})).await;
    let stale_all = observations(&mut monitor, Some(amd_bdf())).await;
    assert_eq!(
        find_reading(&stale_all.devices[0], "idle", "gpu_utilization").status,
        SampleStatus::Timeout
    );

    inject_amd(&mut admin, json!({"kind": "clear_faults"})).await;
    let cleared_obs = observations(&mut monitor, Some(amd_bdf())).await;
    assert_eq!(
        find_reading(&cleared_obs.devices[0], "edge", "gpu_temperature").value,
        Some(38.0)
    );
    assert_eq!(
        find_reading(&cleared_obs.devices[0], "idle", "gpu_utilization").status,
        SampleStatus::Ok
    );
    let cleared_state: AmdTuningState =
        result(&mut monitor, "amd.tuning.read", binding_query(&binding)).await;
    assert_eq!(cleared_state.binding, binding);
    assert_eq!(cleared_state.capabilities.core_max_mhz.unwrap().max, 3000);
    let mut custom = cleared_state.tuning.clone();
    custom.voltage_offset_mv = -35;
    let custom_applied: AmdTuningState = result(
        &mut admin,
        "amd.tuning.write",
        json!({"binding": binding, "tuning": custom, "require_sim": true}),
    )
    .await;
    assert_eq!(custom_applied.tuning.voltage_offset_mv, -35);

    // 5. GenerationChange bumps generation, rejects old binding with -32010, preserves tuning.
    inject_amd(
        &mut admin,
        json!({"kind": "amd_scenario", "scenario": "generation_change"}),
    )
    .await;
    error(
        &mut monitor,
        "amd.tuning.read",
        binding_query(&binding),
        -32010,
    )
    .await;
    error(
        &mut admin,
        "amd.tuning.write",
        json!({"binding": binding, "tuning": custom, "require_sim": true}),
        -32010,
    )
    .await;
    let after_gen = observations(&mut monitor, Some(amd_bdf())).await;
    let gen_binding = after_gen.devices[0].binding.clone();
    assert_eq!(gen_binding.uuid, binding.uuid);
    assert!(gen_binding.generation > binding.generation);
    let gen_state: AmdTuningState =
        result(&mut monitor, "amd.tuning.read", binding_query(&gen_binding)).await;
    assert_eq!(gen_state.tuning.voltage_offset_mv, -35);

    // 6. ReplaceDevice changes UUID, bumps generation, restores default tuning/caps.
    error(
        &mut admin,
        "sim-inject",
        amd_inject_params(json!({"kind": "replace_device", "uuid": "   "})),
        -32602,
    )
    .await;
    inject_amd(
        &mut admin,
        json!({"kind": "replace_device", "uuid": "SIM-AMD-REPLACEMENT"}),
    )
    .await;
    error(
        &mut monitor,
        "amd.tuning.read",
        binding_query(&gen_binding),
        -32010,
    )
    .await;
    let replaced = observations(&mut monitor, Some(amd_bdf())).await;
    let replaced_binding = replaced.devices[0].binding.clone();
    assert_eq!(
        replaced_binding.uuid.as_deref(),
        Some("SIM-AMD-REPLACEMENT")
    );
    assert!(replaced_binding.generation > gen_binding.generation);
    let replaced_state: AmdTuningState = result(
        &mut monitor,
        "amd.tuning.read",
        binding_query(&replaced_binding),
    )
    .await;
    assert_eq!(replaced_state.tuning.voltage_offset_mv, 0);

    // 7. DeviceLoss hides device from inventory, fails binding calls with -32005, and
    //    Reset recovers even while offline (bumping generation and restoring default UUID).
    inject_amd(
        &mut admin,
        json!({"kind": "amd_scenario", "scenario": "device_loss"}),
    )
    .await;
    let empty_inv: GpuObservations =
        result(&mut monitor, "gpu.inventory", json!({"require_sim": true})).await;
    assert!(empty_inv.devices.is_empty());
    error(
        &mut monitor,
        "gpu.observations",
        json!({"device": amd_bdf(), "require_sim": true}),
        -32005,
    )
    .await;
    error(
        &mut monitor,
        "amd.tuning.read",
        binding_query(&replaced_binding),
        -32005,
    )
    .await;
    error(
        &mut admin,
        "amd.tuning.write",
        json!({"binding": replaced_binding, "tuning": replaced_state.tuning, "require_sim": true}),
        -32005,
    )
    .await;

    inject_amd(
        &mut admin,
        json!({"kind": "amd_scenario", "scenario": "reset"}),
    )
    .await;
    let reset_obs = observations(&mut monitor, Some(amd_bdf())).await;
    let reset_binding = reset_obs.devices[0].binding.clone();
    assert_eq!(reset_binding.uuid.as_deref(), Some("SIM-AMD-7E00"));
    assert!(reset_binding.generation > replaced_binding.generation);
    let reset_state: AmdTuningState = result(
        &mut monitor,
        "amd.tuning.read",
        binding_query(&reset_binding),
    )
    .await;
    assert_eq!(reset_state.tuning.core_max_mhz, 2400);

    // NVML-only faults (including Sleep) targeted at 0000:7e:00.0 fail closed with -32004
    // and never put the daemon to sleep.
    for nv_only in [
        json!({"kind": "xid", "code": 31}),
        json!({"kind": "advance", "ms": 1000}),
        json!({"kind": "sleep", "preparing": true}),
        json!({"kind": "sleep", "preparing": false}),
    ] {
        error(&mut admin, "sim-inject", amd_inject_params(nv_only), -32004).await;
    }
    let awake_obs = observations(&mut monitor, Some(amd_bdf())).await;
    assert_eq!(awake_obs.devices[0].binding, reset_binding);
    let awake_state: AmdTuningState = result(
        &mut monitor,
        "amd.tuning.read",
        binding_query(&reset_binding),
    )
    .await;
    assert_eq!(awake_state.tuning.core_max_mhz, 2400);

    rpc.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn sim_amd_device_loss_and_generation_change_invalidate_active_stress() {
    let dir = tempfile::tempdir().unwrap();
    let mut service = offline_service(dir.path(), true);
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

    let inv = observations(&mut monitor, Some(amd_bdf())).await;
    let amd = inv.devices[0].binding.clone();
    let mut plan = stress_plan(&amd);
    plan["timeout_ms"] = json!(10_000);
    let started: StressStatus = result(&mut admin, "stress.start", plan).await;
    let (run_id, _, simulated, run) = launch_rx.try_recv().unwrap();
    assert!(simulated);
    assert_eq!(run_id, started.run_id);
    run.event(WorkerEvent::Ready {
        run_id,
        binding: amd.clone(),
        backend: ComputeBackend::Simulator,
    });
    run.event(WorkerEvent::Progress {
        run_id,
        binding: amd.clone(),
        completed_work: 4096,
        data_errors: 0,
    });

    inject_amd(
        &mut admin,
        json!({"kind": "amd_scenario", "scenario": "device_loss"}),
    )
    .await;
    let lost: StressStatus = result(&mut monitor, "stress.status", lookup(&amd, run_id)).await;
    assert_eq!(lost.termination_reason, Some(TerminationReason::DeviceLost));
    assert_eq!(lost.completed_work, 4096);
    assert!(!lost.passed());
    assert_eq!(run.stop_reason(), Some(TerminationReason::DeviceLost));
    error(&mut admin, "stress.start", stress_plan(&amd), -32005).await;
    run.cleaned(false);

    // Reconnect restores device with bumped generation; GenerationChange invalidates next run.
    inject_amd(&mut admin, json!({"kind": "reconnect"})).await;
    let reconnected = observations(&mut monitor, Some(amd_bdf())).await;
    let amd2 = reconnected.devices[0].binding.clone();
    assert!(amd2.generation > amd.generation);

    let mut plan2 = stress_plan(&amd2);
    plan2["timeout_ms"] = json!(10_000);
    let started2: StressStatus = result(&mut admin, "stress.start", plan2).await;
    let (run_id2, _, _, run2) = launch_rx.try_recv().unwrap();
    assert_eq!(run_id2, started2.run_id);
    run2.event(WorkerEvent::Ready {
        run_id: run_id2,
        binding: amd2.clone(),
        backend: ComputeBackend::Simulator,
    });
    inject_amd(
        &mut admin,
        json!({"kind": "amd_scenario", "scenario": "generation_change"}),
    )
    .await;
    let stale_lost: StressStatus =
        result(&mut monitor, "stress.status", lookup(&amd2, run_id2)).await;
    assert_eq!(
        stale_lost.termination_reason,
        Some(TerminationReason::DeviceLost)
    );
    assert_eq!(run2.stop_reason(), Some(TerminationReason::DeviceLost));
    error(&mut admin, "stress.start", stress_plan(&amd2), -32010).await;
    run2.cleaned(false);

    rpc.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn sim_amd_injection_enforces_admin_hardware_and_nvml_isolation() {
    // 1. Non-admin monitor is denied with Permission (-32003) and cannot mutate sim-amdgpu.
    let dir = tempfile::tempdir().unwrap();
    let rpc = RpcWorker::start(offline_service(dir.path(), true)).await;
    let mut monitor = rpc.monitor();
    let inv = observations(&mut monitor, Some(amd_bdf())).await;
    let amd = inv.devices[0].binding.clone();

    let (reply, answer) = oneshot::channel();
    rpc.tx
        .send(ipc::Work::Request(
            Box::new(ipc::Method::Existing(isg_protocol::Command::SimInject(
                InjectParams {
                    device: amd_bdf(),
                    fault: SimFault::AmdScenario {
                        scenario: AmdSimScenario::DeviceLoss,
                    },
                },
            ))),
            false,
            reply,
        ))
        .await
        .unwrap();
    assert!(matches!(
        answer.await.unwrap(),
        Err(IsgError {
            kind: ErrorKind::Permission,
            ..
        })
    ));
    if !nix::unistd::geteuid().is_root() {
        error(
            &mut monitor,
            "sim-inject",
            amd_inject_params(json!({"kind": "amd_scenario", "scenario": "device_loss"})),
            -32003,
        )
        .await;
    }
    let still_online = observations(&mut monitor, Some(amd_bdf())).await;
    assert_eq!(still_online.devices[0].binding, amd);
    rpc.stop().await;

    // 2. Hardware daemon (--sim=false) rejects sim-inject with -32004 before touching AMD state.
    let hw_dir = tempfile::tempdir().unwrap();
    let hw_rpc = RpcWorker::start(offline_service(hw_dir.path(), false)).await;
    let mut hw_admin = hw_rpc.admin();
    error(
        &mut hw_admin,
        "sim-inject",
        amd_inject_params(json!({"kind": "amd_scenario", "scenario": "overdrive_clamp"})),
        -32004,
    )
    .await;
    error(
        &mut hw_admin,
        "sim-inject",
        amd_inject_params(json!({"kind": "lose_device"})),
        -32004,
    )
    .await;
    hw_rpc.stop().await;

    // 3. AMD-only faults aimed at an NVML simulator card fail closed with -32004.
    let rig = Rig::new();
    let rig_rpc = RpcWorker::start(rig.open()).await;
    let mut rig_admin = rig_rpc.admin();
    error(
        &mut rig_admin,
        "sim-inject",
        json!({"device": a(), "fault": {"kind": "amd_scenario", "scenario": "overdrive_clamp"}}),
        -32004,
    )
    .await;
    error(
        &mut rig_admin,
        "sim-inject",
        json!({"device": a(), "fault": {"kind": "amd_tuning_fault", "write": "unsupported"}}),
        -32004,
    )
    .await;
    rig_rpc.stop().await;
}
