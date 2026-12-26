use isg_protocol::v04::{
    BandwidthSample, BandwidthTimeBasis, ComputeBackend, GpuBinding, GpuObservation,
    GpuObservations, GpuVendor, StressStatus, StressWorkload, TerminationReason,
};
use isg_protocol::{
    parse_json, Reading, RecordStartParams, RecordStatus, RecordedObservations, RecordingEvent,
    RecordingLine, ReplayedStressRun, Request, SampleStatus, StreamKey, TimeBasis, V03Command,
    RECORDING_VERSION_V1, RECORDING_VERSION_V2,
};
use serde_json::{json, Value};

fn request(method: &str, params: Value) -> Request {
    Request {
        jsonrpc: "2.0".into(),
        id: 1,
        method: method.into(),
        params,
    }
}

fn binding(bdf: &str, uuid: Option<&str>, generation: u64, vendor: GpuVendor) -> GpuBinding {
    GpuBinding {
        bdf: bdf.parse().unwrap(),
        uuid: uuid.map(str::to_owned),
        generation,
        vendor,
    }
}

fn reading(
    key: StreamKey,
    value: Option<f64>,
    collected: Option<u64>,
    time_basis: TimeBasis,
    status: SampleStatus,
) -> Reading {
    Reading {
        key,
        bus_epoch: 7,
        provider_epoch: "epoch-1".into(),
        sample_seq: Some(3),
        value,
        collected_at_mono_ns: collected,
        time_basis,
        status,
        ttl_ns: 2_000_000_000,
    }
}

fn stream_key(
    provider: &str,
    device_id: &str,
    channel: &str,
    metric: &str,
    unit: &str,
) -> StreamKey {
    StreamKey {
        provider: provider.into(),
        device_id: device_id.into(),
        channel_id: channel.into(),
        metric: metric.into(),
        unit: unit.into(),
    }
}

fn multi_vendor_observations(simulated: bool) -> GpuObservations {
    let nv_bdf = "0000:01:00.0";
    let nv_uuid = "GPU-sim-0100";
    let amd_bdf = "0000:7e:00.0";
    let nv_provider = if simulated { "sim.nvml" } else { "nvml" };
    let amd_provider = if simulated {
        "sim-amdgpu"
    } else {
        "amdgpu-sysfs"
    };
    GpuObservations {
        simulated,
        devices: vec![
            GpuObservation {
                binding: binding(nv_bdf, Some(nv_uuid), u64::MAX, GpuVendor::Nvidia),
                provider: nv_provider.into(),
                readings: vec![
                    reading(
                        stream_key(nv_provider, nv_uuid, "gpu", "power_draw", "W"),
                        Some(0.0),
                        Some(10_000_000),
                        TimeBasis::DirectRead,
                        SampleStatus::Ok,
                    ),
                    reading(
                        stream_key(nv_provider, nv_bdf, "memory", "temperature", "C"),
                        Some(42.5),
                        Some(9_500_000),
                        TimeBasis::SourceSample,
                        SampleStatus::Timeout,
                    ),
                ],
            },
            GpuObservation {
                binding: binding(amd_bdf, None, 2, GpuVendor::Amd),
                provider: amd_provider.into(),
                readings: vec![
                    reading(
                        stream_key(amd_provider, amd_bdf, "edge", "temperature", "C"),
                        Some(0.0),
                        Some(10_000_100),
                        TimeBasis::DirectRead,
                        SampleStatus::Ok,
                    ),
                    reading(
                        stream_key("drm-sysfs", amd_bdf, "fan0", "speed", "RPM"),
                        None,
                        None,
                        TimeBasis::Unknown,
                        SampleStatus::Unsupported,
                    ),
                    reading(
                        stream_key("drm-sysfs", amd_bdf, "vddgfx", "voltage", "mV"),
                        None,
                        None,
                        TimeBasis::Unknown,
                        SampleStatus::Unavailable,
                    ),
                ],
            },
        ],
    }
}

fn hardware_stress_status(workload: StressWorkload, run_id: u64) -> StressStatus {
    let completed_work = 131_072;
    let bytes = workload.bytes_for_work(completed_work).unwrap();
    let time_basis = match workload {
        StressWorkload::Vram => BandwidthTimeBasis::DeviceTimestamp,
        StressWorkload::Interconnect => BandwidthTimeBasis::HostRoundTrip,
    };
    let sample = BandwidthSample {
        bytes,
        elapsed_ns: 1_000_000,
        time_basis,
    };
    let rate = sample.rate(workload);
    StressStatus {
        run_id,
        binding: binding(
            "0000:01:00.0",
            Some("GPU-hw-01"),
            u64::MAX,
            GpuVendor::Nvidia,
        ),
        simulated: false,
        workload,
        expected_min_work: 65_536,
        completed_work,
        data_errors: 0,
        termination_reason: Some(TerminationReason::Completed),
        vram_gib_s: matches!(workload, StressWorkload::Vram).then_some(rate.unwrap()),
        interconnect_gb_s: matches!(workload, StressWorkload::Interconnect)
            .then_some(rate.unwrap()),
        backend: Some(ComputeBackend::VulkanHardware),
        measurement: Some(sample),
    }
}

fn sim_stress_status(
    workload: StressWorkload,
    run_id: u64,
    completed_work: u64,
    reason: Option<TerminationReason>,
) -> StressStatus {
    StressStatus {
        run_id,
        binding: binding("0000:7e:00.0", Some("SIM-AMD-7E00"), 1, GpuVendor::Amd),
        simulated: true,
        workload,
        expected_min_work: 65_536,
        completed_work,
        data_errors: 0,
        termination_reason: reason,
        vram_gib_s: None,
        interconnect_gb_s: None,
        backend: Some(ComputeBackend::Simulator),
        measurement: None,
    }
}

#[test]
fn record_start_and_status_keep_v1_wire_byte_identical_and_validate_version() {
    let default_params = RecordStartParams::default();
    assert_eq!(default_params.version, RECORDING_VERSION_V1);
    let default_wire = serde_json::to_value(default_params).unwrap();
    assert_eq!(
        default_wire,
        json!({"max_duration_secs": 300, "max_bytes": 8 * 1024 * 1024})
    );
    assert!(default_wire.get("version").is_none());

    let explicit_v1 = RecordStartParams {
        max_duration_secs: 3,
        max_bytes: 8192,
        version: RECORDING_VERSION_V1,
    };
    let explicit_v1_wire = serde_json::to_value(explicit_v1).unwrap();
    assert_eq!(
        explicit_v1_wire,
        json!({"max_bytes": 8192, "max_duration_secs": 3})
    );
    assert!(explicit_v1_wire.get("version").is_none());

    let v2 = RecordStartParams {
        max_duration_secs: 3,
        max_bytes: 8192,
        version: RECORDING_VERSION_V2,
    };
    assert_eq!(
        serde_json::to_value(v2).unwrap(),
        json!({"max_bytes": 8192, "max_duration_secs": 3, "version": 2})
    );

    // Decode accepts omitted version (defaults to v1), explicit 1, and explicit 2.
    for (params, expected_version) in [
        (json!({}), RECORDING_VERSION_V1),
        (
            json!({"max_bytes": 8192, "max_duration_secs": 3}),
            RECORDING_VERSION_V1,
        ),
        (
            json!({"max_bytes": 8192, "max_duration_secs": 3, "version": 1}),
            RECORDING_VERSION_V1,
        ),
        (
            json!({"max_bytes": 8192, "max_duration_secs": 3, "version": 2}),
            RECORDING_VERSION_V2,
        ),
    ] {
        let V03Command::RecordStart(decoded) = V03Command::decode(&request("record-start", params))
            .unwrap()
            .unwrap()
        else {
            panic!("expected RecordStart");
        };
        assert_eq!(decoded.version, expected_version);
    }

    // Invalid versions and unknown fields fail with -32602.
    for bad in [
        json!({"version": 0}),
        json!({"version": 3}),
        json!({"version": -1}),
        json!({"version": "2"}),
        json!({"version": null}),
        json!({"version": 2, "extra": true}),
    ] {
        let err = V03Command::decode(&request("record-start", bad.clone()))
            .unwrap()
            .unwrap_err();
        assert_eq!(err.code, -32602, "{bad}");
    }

    // RecordStatus omits version when None (idle or v1) and includes it when Some(2).
    let status_v1 = RecordStatus {
        recording_id: 7,
        active: true,
        bytes: 0,
        dropped: 0,
        version: None,
    };
    let status_v1_wire = serde_json::to_value(&status_v1).unwrap();
    assert_eq!(
        status_v1_wire,
        json!({"recording_id": 7, "active": true, "bytes": 0, "dropped": 0})
    );
    assert!(status_v1_wire.get("version").is_none());
    assert_eq!(
        serde_json::from_value::<RecordStatus>(status_v1_wire).unwrap(),
        status_v1
    );

    let status_v2 = RecordStatus {
        recording_id: 8,
        active: true,
        bytes: 128,
        dropped: 1,
        version: Some(RECORDING_VERSION_V2),
    };
    let status_v2_wire = serde_json::to_value(&status_v2).unwrap();
    assert_eq!(status_v2_wire["version"], json!(2));
    assert_eq!(
        serde_json::from_value::<RecordStatus>(status_v2_wire).unwrap(),
        status_v2
    );
}

#[test]
fn recording_line_v2_gpu_observations_round_trip_through_bounded_parser() {
    for simulated in [true, false] {
        let obs = multi_vendor_observations(simulated);
        let line = RecordingLine {
            version: RECORDING_VERSION_V2,
            at_mono_ns: 10_000_500,
            event: RecordingEvent::GpuObservations {
                observations: Box::new(obs.clone()),
            },
        };
        assert_eq!(line.event.min_version(), RECORDING_VERSION_V2);
        line.validate().unwrap();

        let bytes = serde_json::to_vec(&line).unwrap();
        let parsed = parse_json(&bytes, 16).unwrap();
        assert_eq!(parsed["version"], json!(2));
        assert_eq!(parsed["kind"], json!("gpu_observations"));
        assert_eq!(parsed["observations"]["simulated"], json!(simulated));

        let decoded: RecordingLine = serde_json::from_value(parsed).unwrap();
        decoded.validate().unwrap();
        assert_eq!(decoded, line);

        // Confirm 0.0 ok reading vs null unsupported/unavailable readings survived intact.
        let RecordingEvent::GpuObservations { observations } = decoded.event else {
            panic!("expected GpuObservations");
        };
        assert_eq!(observations.devices[0].readings[0].value, Some(0.0));
        assert_eq!(observations.devices[0].readings[0].status, SampleStatus::Ok);
        assert_eq!(
            observations.devices[0].readings[1].status,
            SampleStatus::Timeout
        );
        assert_eq!(observations.devices[0].readings[1].value, Some(42.5));
        assert_eq!(observations.devices[1].readings[1].value, None);
        assert_eq!(
            observations.devices[1].readings[1].status,
            SampleStatus::Unsupported
        );
        assert_eq!(observations.devices[1].readings[2].value, None);
        assert_eq!(
            observations.devices[1].readings[2].status,
            SampleStatus::Unavailable
        );
    }
}

#[test]
fn recording_line_v2_stress_status_round_trip_preserves_units_u64_max_and_passed() {
    let cases = [
        (hardware_stress_status(StressWorkload::Vram, u64::MAX), true),
        (
            hardware_stress_status(StressWorkload::Interconnect, 99),
            true,
        ),
        (
            sim_stress_status(StressWorkload::Vram, u64::MAX - 1, 1024, None),
            false,
        ),
        (
            sim_stress_status(
                StressWorkload::Interconnect,
                42,
                65_536,
                Some(TerminationReason::Cancelled),
            ),
            false,
        ),
    ];

    for (status, expected_passed) in cases {
        assert_eq!(status.passed(), expected_passed);
        let line = RecordingLine {
            version: RECORDING_VERSION_V2,
            at_mono_ns: 20_000_000,
            event: RecordingEvent::StressStatus {
                status: Box::new(status.clone()),
            },
        };
        assert_eq!(line.event.min_version(), RECORDING_VERSION_V2);
        line.validate().unwrap();

        let bytes = serde_json::to_vec(&line).unwrap();
        let parsed = parse_json(&bytes, 16).unwrap();
        assert_eq!(parsed["version"], json!(2));
        assert_eq!(parsed["kind"], json!("stress_status"));
        assert_eq!(parsed["status"]["passed"], json!(expected_passed));

        let decoded: RecordingLine = serde_json::from_value(parsed).unwrap();
        decoded.validate().unwrap();
        assert_eq!(decoded, line);
    }
}

#[test]
fn recording_line_rejects_v2_events_on_v1_bad_versions_and_invalid_payloads() {
    let obs = multi_vendor_observations(true);
    let stress = hardware_stress_status(StressWorkload::Vram, 7);

    // v2 event tagged with version 1 MUST fail validate().
    for event in [
        RecordingEvent::GpuObservations {
            observations: Box::new(obs.clone()),
        },
        RecordingEvent::StressStatus {
            status: Box::new(stress.clone()),
        },
    ] {
        let v1_line = RecordingLine {
            version: RECORDING_VERSION_V1,
            at_mono_ns: 100,
            event: event.clone(),
        };
        assert!(v1_line.validate().is_err());

        for bad_version in [0, 3, u32::MAX] {
            let bad = RecordingLine {
                version: bad_version,
                at_mono_ns: 100,
                event: event.clone(),
            };
            assert!(bad.validate().is_err());
        }
    }

    // Gap { dropped: 0 } fails on both v1 and v2.
    for version in [RECORDING_VERSION_V1, RECORDING_VERSION_V2] {
        assert!(RecordingLine {
            version,
            at_mono_ns: 100,
            event: RecordingEvent::Gap { dropped: 0 },
        }
        .validate()
        .is_err());
    }

    // Invalid GpuObservations mutations.
    let mut cross_device = obs.clone();
    cross_device.devices[0].readings[0].key.device_id = "0000:7e:00.0".into();
    assert!(RecordingLine {
        version: RECORDING_VERSION_V2,
        at_mono_ns: 100,
        event: RecordingEvent::GpuObservations {
            observations: Box::new(cross_device),
        },
    }
    .validate()
    .is_err());

    let mut ok_null = obs.clone();
    ok_null.devices[0].readings[0].value = None;
    assert!(RecordingLine {
        version: RECORDING_VERSION_V2,
        at_mono_ns: 100,
        event: RecordingEvent::GpuObservations {
            observations: Box::new(ok_null),
        },
    }
    .validate()
    .is_err());

    let mut non_finite = obs.clone();
    non_finite.devices[0].readings[0].value = Some(f64::NAN);
    assert!(RecordingLine {
        version: RECORDING_VERSION_V2,
        at_mono_ns: 100,
        event: RecordingEvent::GpuObservations {
            observations: Box::new(non_finite),
        },
    }
    .validate()
    .is_err());

    // Unknown field inside nested observations is rejected.
    let mut obs_wire = serde_json::to_value(RecordingLine {
        version: RECORDING_VERSION_V2,
        at_mono_ns: 100,
        event: RecordingEvent::GpuObservations {
            observations: Box::new(obs),
        },
    })
    .unwrap();
    obs_wire["observations"]["extra"] = json!(true);
    assert!(serde_json::from_value::<RecordingLine>(obs_wire).is_err());

    // Invalid StressStatus mutations on wire: forged passed, swapped units, missing passed.
    let stress_wire = serde_json::to_value(RecordingLine {
        version: RECORDING_VERSION_V2,
        at_mono_ns: 100,
        event: RecordingEvent::StressStatus {
            status: Box::new(stress),
        },
    })
    .unwrap();

    let mut forged_passed = stress_wire.clone();
    forged_passed["status"]["passed"] = json!(false);
    assert!(serde_json::from_value::<RecordingLine>(forged_passed).is_err());

    let mut missing_passed = stress_wire.clone();
    missing_passed["status"]
        .as_object_mut()
        .unwrap()
        .remove("passed");
    assert!(serde_json::from_value::<RecordingLine>(missing_passed).is_err());

    let mut swapped_units = stress_wire.clone();
    let vram_rate = swapped_units["status"]["vram_gib_s"].take();
    swapped_units["status"]["vram_gib_s"] = Value::Null;
    swapped_units["status"]["interconnect_gb_s"] = vram_rate;
    assert!(serde_json::from_value::<RecordingLine>(swapped_units).is_err());

    let mut extra_field = stress_wire;
    extra_field["status"]["extra"] = json!(1);
    assert!(serde_json::from_value::<RecordingLine>(extra_field).is_err());
}

#[test]
fn replay_projection_dtos_round_trip_cleanly() {
    let obs = RecordedObservations {
        captured_at_mono_ns: 12_000_000,
        observations: multi_vendor_observations(true),
    };
    let obs_wire = serde_json::to_value(&obs).unwrap();
    assert_eq!(
        serde_json::from_value::<RecordedObservations>(obs_wire).unwrap(),
        obs
    );

    let run = ReplayedStressRun {
        at_mono_ns: 15_000_000,
        position_ns: 5_000_000,
        status: hardware_stress_status(StressWorkload::Vram, u64::MAX),
        gap_after: true,
    };
    let run_wire = serde_json::to_value(&run).unwrap();
    assert_eq!(run_wire["status"]["passed"], json!(true));
    assert_eq!(run_wire["gap_after"], json!(true));
    assert_eq!(
        serde_json::from_value::<ReplayedStressRun>(run_wire).unwrap(),
        run
    );
}
