use isg_protocol::v04::{
    BandwidthTimeBasis, ComputeBackend, GpuObservations, GpuVendor, StressStatus, StressWorkload,
    TerminationReason, V04Command, VfDomain, VfResult, VfTable,
};
use isg_protocol::{parse_json, Request, Response, SampleStatus, TimeBasis};
use serde::{de::DeserializeOwned, Serialize};
use serde_json::{json, Value};

fn fixtures() -> Value {
    parse_json(include_bytes!("fixtures/v04_wire.json"), 32).unwrap()
}

fn round_trip<T: DeserializeOwned + Serialize>(wire: &Value) -> T {
    let value: T = serde_json::from_value(wire.clone()).unwrap();
    assert_eq!(&serde_json::to_value(&value).unwrap(), wire);
    value
}

fn command(wire: &Value) -> V04Command {
    let request: Request = round_trip(wire);
    let decoded = V04Command::decode(&request).unwrap().unwrap();
    assert_eq!(
        serde_json::to_value(&decoded).unwrap(),
        json!({"method": request.method, "params": request.params})
    );
    decoded
}

fn result<T: DeserializeOwned + Serialize>(wire: &Value, id: u64) -> T {
    let Response::Success(response) = round_trip(wire) else {
        panic!("expected a successful JSON-RPC response for request {id}");
    };
    assert_eq!(response.jsonrpc, "2.0");
    assert_eq!(response.id, id);
    round_trip(&response.result)
}

#[test]
fn public_methods_round_trip_with_named_parameters_and_expected_access() {
    let fixture = fixtures();
    let requests = fixture["requests"].as_object().unwrap();
    let cases = [
        ("inventory_eight", "gpu.inventory", false),
        ("observe_physical", "gpu.observations", false),
        ("observe_simulated", "gpu.observations", false),
        ("start", "stress.start", true),
        ("status", "stress.status", false),
        ("cancel", "stress.cancel", true),
        ("vf_read", "vf.read", false),
        ("vf_write", "vf.write", true),
        ("amd_read", "amd.tuning.read", false),
        ("amd_write", "amd.tuning.write", true),
    ];
    assert_eq!(requests.len(), cases.len());
    for (case, method, write) in cases {
        let wire = requests.get(case).unwrap();
        assert_eq!(wire["method"], method);
        assert!(wire["params"].is_object());
        assert_eq!(command(wire).requires_write(), write, "{method}");
    }
}

#[test]
fn eight_card_inventory_fits_one_frame_and_excludes_sensor_values() {
    let fixture = fixtures();
    let V04Command::GpuInventory(query) = command(&fixture["requests"]["inventory_eight"]) else {
        panic!("expected gpu.inventory");
    };
    let envelope = &fixture["responses"]["inventory_eight"];
    let mut inventory: GpuObservations = result(envelope, 12);
    assert_eq!(inventory.devices.len(), 8);
    assert!(serde_json::to_vec(envelope).unwrap().len() <= isg_protocol::MAX_FRAME);
    query.validate_inventory_response(&inventory).unwrap();

    // A valid measurement belongs in gpu.observations, including for this exact same card.
    let details: GpuObservations = result(&fixture["responses"]["observe_physical"], 1);
    assert_eq!(details.devices[0].binding, inventory.devices[0].binding);
    inventory.devices[0].readings = details.devices[0].readings.clone();
    assert!(query.validate_response(&inventory).is_ok());
    assert!(query.validate_inventory_response(&inventory).is_err());
}

#[test]
fn observations_preserve_zero_unavailable_device_scope_and_simulation() {
    let fixture = fixtures();
    let observations = |case: &str, id| {
        let V04Command::GpuObservations(query) = command(&fixture["requests"][case]) else {
            panic!("expected gpu.observations");
        };
        let observed: GpuObservations = result(&fixture["responses"][case], id);
        query.validate_response(&observed).unwrap();
        observed
    };

    let physical = observations("observe_physical", 1);
    assert!(!physical.simulated);
    let [nvidia, amd] = physical.devices.as_slice() else {
        panic!("expected both physical vendors");
    };
    let [idle, temperature] = nvidia.readings.as_slice() else {
        panic!("expected two independent readings from the same GPU");
    };
    assert_eq!(nvidia.binding.vendor, GpuVendor::Nvidia);
    let uuid = nvidia.binding.uuid.as_deref().unwrap();
    for reading in &nvidia.readings {
        assert_eq!(reading.key.device_id, uuid);
        assert_eq!(reading.key.provider, nvidia.provider);
        assert_eq!(reading.provider_epoch, "11");
        assert_eq!(reading.ttl_ns, 200_000_000);
    }
    assert_eq!(
        (idle.key.metric.as_str(), idle.key.unit.as_str()),
        ("utilization", "%")
    );
    assert_eq!((idle.status, idle.value), (SampleStatus::Ok, Some(0.0)));
    assert_eq!(idle.collected_at_mono_ns, Some(4_000_000));
    assert_eq!(idle.time_basis, TimeBasis::DirectRead);
    assert_eq!(temperature.key.metric, "gpu_temperature");
    assert_eq!(temperature.key.unit, "C");
    assert_eq!(temperature.status, SampleStatus::Unavailable);
    assert_eq!(
        (temperature.value, temperature.collected_at_mono_ns),
        (None, None)
    );
    assert_eq!(amd.binding.vendor, GpuVendor::Amd);
    assert_eq!(amd.binding.uuid, None);
    assert_eq!(amd.readings[0].key.device_id, amd.binding.bdf.as_str());
    assert_eq!(amd.readings[0].key.unit, "bytes");

    let sim = observations("observe_simulated", 2);
    assert!(sim.simulated);
    assert_eq!(sim.devices.len(), 1);
    assert_eq!(sim.devices[0].provider, "sim-amdgpu");
    assert_eq!(sim.devices[0].binding.uuid.as_deref(), Some("SIM-AMD-7E00"));
}

#[test]
fn start_progress_and_partial_cancel_preserve_wide_ids_and_derived_outcome() {
    let fixture = fixtures();
    let requests = &fixture["requests"];
    let responses = &fixture["responses"];
    let V04Command::StressStart(plan) = command(&requests["start"]) else {
        panic!("expected stress.start");
    };
    let V04Command::StressStatus(lookup) = command(&requests["status"]) else {
        panic!("expected stress.status");
    };
    let V04Command::StressCancel(cancel) = command(&requests["cancel"]) else {
        panic!("expected stress.cancel");
    };
    assert!(plan.require_sim && lookup.require_sim);
    assert_eq!(cancel, lookup);
    assert_eq!(lookup.binding, plan.binding);
    assert_eq!(plan.binding.generation, 9_007_199_254_740_993);
    assert_eq!(lookup.run_id, 9_007_199_254_740_997);

    let started: StressStatus = result(&responses["started"], 3);
    let progress: StressStatus = result(&responses["progress"], 4);
    let cancelled: StressStatus = result(&responses["cancelled"], 5);
    let mut expected = StressStatus::new(lookup.run_id, &plan, true);
    assert_eq!(started, expected);
    expected.completed_work = 8;
    assert_eq!(progress, expected);
    expected.completed_work = 12;
    expected.termination_reason = Some(TerminationReason::Cancelled);
    assert_eq!(cancelled, expected);
    for status in [started, progress, cancelled] {
        assert!(!status.passed());
        assert_eq!(serde_json::to_value(status).unwrap()["passed"], false);
    }
}

#[test]
fn compared_words_have_workload_specific_timing_and_bandwidth_units() {
    let fixture = fixtures();
    let responses = &fixture["responses"];
    let vram: StressStatus = result(&responses["vram_completed"], 10);
    let interconnect: StressStatus = result(&responses["interconnect_completed"], 11);
    let cases = [
        (
            &vram,
            StressWorkload::Vram,
            ComputeBackend::VulkanHardware,
            BandwidthTimeBasis::DeviceTimestamp,
        ),
        (
            &interconnect,
            StressWorkload::Interconnect,
            ComputeBackend::VulkanSoftware,
            BandwidthTimeBasis::HostRoundTrip,
        ),
    ];
    for (status, workload, backend, basis) in cases {
        let timing = status.measurement.unwrap();
        assert_eq!(status.workload, workload);
        assert_eq!(status.backend, Some(backend));
        assert!(!status.simulated);
        assert_eq!(
            status.termination_reason,
            Some(TerminationReason::Completed)
        );
        assert!(status.passed());
        assert_eq!(serde_json::to_value(status).unwrap()["passed"], true);
        assert_eq!(status.completed_work, 131_072);
        assert_eq!(timing.bytes, 8 * status.completed_work);
        assert_eq!(
            workload.bytes_for_work(status.completed_work),
            Some(timing.bytes)
        );
        assert_eq!(timing.elapsed_ns, 1_000_000);
        assert_eq!(timing.time_basis, basis);
    }
    // Both captures transfer 1 MiB in 1 ms.
    assert_eq!(
        (vram.vram_gib_s, vram.interconnect_gb_s),
        (Some(0.9765625), None)
    );
    assert_eq!(
        (interconnect.vram_gib_s, interconnect.interconnect_gb_s),
        (None, Some(1.048576))
    );
}

#[test]
fn vendor_tuning_preserves_signed_offsets_points_and_binding() {
    let fixture = fixtures();
    let requests = &fixture["requests"];
    let V04Command::VfRead(read) = command(&requests["vf_read"]) else {
        panic!("expected vf.read");
    };
    let V04Command::VfWrite(write) = command(&requests["vf_write"]) else {
        panic!("expected vf.write");
    };
    let vf: VfResult = result(&fixture["responses"]["vf"], 7);
    assert!(vf.simulated && read.require_sim && write.require_sim);
    assert_eq!(vf.binding, read.binding);
    assert_eq!(vf.binding, write.binding);
    assert_eq!(
        (vf.domain, vf.table),
        (VfDomain::Graphics, VfTable::Current)
    );
    let point = write.points[0];
    assert_eq!(point.offset_mhz, -15);
    assert_eq!(vf.curve.points[usize::from(point.index)].offset_mhz, -15.0);

    let V04Command::AmdTuningRead(read) = command(&requests["amd_read"]) else {
        panic!("expected amd.tuning.read");
    };
    let V04Command::AmdTuningWrite(write) = command(&requests["amd_write"]) else {
        panic!("expected amd.tuning.write");
    };
    assert_eq!(read.binding, write.binding);
    assert!(read.require_sim && write.require_sim);
    let tuning = write.tuning;
    assert_eq!((tuning.core_min_mhz, tuning.core_max_mhz), (500, 2000));
    assert_eq!(tuning.voltage_offset_mv, -25);
    assert_eq!(
        tuning.fan_curve.map(|p| (p.temperature_c, p.duty_percent)),
        [(30, 0), (45, 20), (60, 40), (75, 65), (90, 100)]
    );
}
