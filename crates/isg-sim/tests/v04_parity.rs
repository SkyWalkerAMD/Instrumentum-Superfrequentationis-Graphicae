#![cfg(target_os = "linux")]

mod common;

use isg_nvml_hal::GpuBackend;
use isg_protocol::v04::{GpuBinding, GpuObservation, GpuObservations, GpuVendor};
use isg_protocol::{
    ClockDomain, DeviceIdentity, ErrorKind, OffsetApi, Reading, SampleStatus, Setting, SimFault,
    TimeBasis, MAX_FRAME,
};
use isg_sim::{Program, VirtualHardware};
use isg_telemetry_bus::TelemetryBus;
use tempfile::TempDir;

const CLOCK_REASONS: [&str; 9] = [
    "clock_reason_gpu_idle",
    "clock_reason_applications_clocks_setting",
    "clock_reason_software_power_cap",
    "clock_reason_sync_boost",
    "clock_reason_hardware_slowdown",
    "clock_reason_software_thermal_slowdown",
    "clock_reason_hardware_thermal_slowdown",
    "clock_reason_hardware_power_brake",
    "clock_reason_display_clock_setting",
];

const ECC_STREAMS: [(&str, &str, f64); 6] = [
    ("enabled_current", "bool", 1.0),
    ("enabled_pending", "bool", 0.0),
    ("corrected_volatile", "count", 0.0),
    ("uncorrected_volatile", "count", 0.0),
    ("corrected_aggregate", "count", 0.0),
    ("uncorrected_aggregate", "count", 0.0),
];

fn open_driver(driver: u32) -> (TempDir, VirtualHardware, Vec<DeviceIdentity>) {
    let dir = common::private_dir();
    let mut hw = VirtualHardware::open(dir.path(), "modern-pair", driver).unwrap();
    let ids = hw
        .devices()
        .unwrap()
        .into_iter()
        .map(|d| d.identity)
        .collect();
    (dir, hw, ids)
}

fn find<'a>(readings: &'a [Reading], channel: &str, metric: &str) -> &'a Reading {
    readings
        .iter()
        .find(|r| r.key.channel_id == channel && r.key.metric == metric)
        .unwrap_or_else(|| panic!("missing reading {channel}/{metric}"))
}

fn observation(id: &DeviceIdentity, readings: Vec<Reading>) -> GpuObservation {
    GpuObservation {
        binding: GpuBinding {
            bdf: id.bdf.clone(),
            uuid: Some(id.uuid.clone()),
            generation: id.generation,
            vendor: GpuVendor::Nvidia,
        },
        provider: "sim.nvml".into(),
        readings,
    }
}

#[test]
fn observe_gpu_exposes_full_public_v04_nvml_parity_and_validates() {
    let (_dir, mut hw, ids) = open_driver(570);
    let [a, b]: [DeviceIdentity; 2] = ids.try_into().unwrap();

    let obs_a = hw.observe_gpu(&a, 7, 0).unwrap();
    let obs_b = hw.observe_gpu(&b, 7, 0).unwrap();
    let envelope = GpuObservations {
        simulated: true,
        devices: vec![
            observation(&a, obs_a.clone()),
            observation(&b, obs_b.clone()),
        ],
    };
    envelope.validate().unwrap();

    for (readings, is_b) in [(&obs_a, false), (&obs_b, true)] {
        for metric in CLOCK_REASONS {
            let row = find(readings, "gpu", metric);
            assert_eq!(row.key.provider, "sim.nvml");
            assert_eq!(row.key.unit, "bool");
            assert_eq!(row.time_basis, TimeBasis::DirectRead);
            assert_eq!(row.status, SampleStatus::Ok);
            assert_eq!(row.value, Some(0.0));
            assert_eq!(row.collected_at_mono_ns, Some(0));
            assert_eq!(row.sample_seq, Some(1));
        }

        for (metric, unit, expected) in ECC_STREAMS {
            let row = find(readings, "ecc", metric);
            assert_eq!(row.key.provider, "sim.nvml");
            assert_eq!(row.key.unit, unit);
            assert_eq!(row.time_basis, TimeBasis::DirectRead);
            if is_b {
                assert_eq!(row.status, SampleStatus::Unsupported, "{metric}");
                assert_eq!(
                    (row.value, row.sample_seq, row.collected_at_mono_ns),
                    (None, None, None)
                );
            } else {
                assert_eq!(row.status, SampleStatus::Ok, "{metric}");
                assert_eq!(row.value, Some(expected), "{metric}");
                assert_eq!(row.collected_at_mono_ns, Some(0));
            }
        }

        for (channel, metric, unit, expected) in [
            ("encoder", "utilization", "%", if is_b { 6.0 } else { 4.0 }),
            ("encoder", "sampling_period", "us", 16667.0),
            ("decoder", "utilization", "%", if is_b { 2.0 } else { 0.0 }),
            ("decoder", "sampling_period", "us", 16667.0),
            (
                "memory",
                "reserved",
                "bytes",
                if is_b { 1073741824.0 } else { 536870912.0 },
            ),
            (
                "gpu",
                "power_limit_min",
                "mW",
                if is_b { 140000.0 } else { 120000.0 },
            ),
            (
                "gpu",
                "power_limit_max",
                "mW",
                if is_b { 350000.0 } else { 300000.0 },
            ),
            (
                "gpu",
                "power_limit_default",
                "mW",
                if is_b { 280000.0 } else { 240000.0 },
            ),
            (
                "pcie",
                "current_link_generation",
                "gen",
                if is_b { 5.0 } else { 4.0 },
            ),
            (
                "pcie",
                "max_link_generation",
                "gen",
                if is_b { 5.0 } else { 4.0 },
            ),
            ("pcie", "current_link_width", "lanes", 16.0),
            ("pcie", "max_link_width", "lanes", 16.0),
        ] {
            let row = find(readings, channel, metric);
            assert_eq!(row.key.provider, "sim.nvml", "{channel}/{metric}");
            assert_eq!(row.key.unit, unit, "{channel}/{metric}");
            assert_eq!(row.time_basis, TimeBasis::DirectRead, "{channel}/{metric}");
            assert_eq!(row.status, SampleStatus::Ok, "{channel}/{metric}");
            assert_eq!(row.value, Some(expected), "{channel}/{metric}");
        }

        for (metric, expected) in [
            ("power_average_1s", if is_b { 150000.0 } else { 120000.0 }),
            ("power_instant", if is_b { 151500.0 } else { 121500.0 }),
        ] {
            let row = find(readings, "gpu", metric);
            assert_eq!(row.key.unit, "mW");
            assert_eq!(row.time_basis, TimeBasis::SourceSample);
            assert_eq!(row.status, SampleStatus::Ok);
            assert_eq!(row.value, Some(expected));
        }

        let max_temp = find(readings, "gpu", "gpu_max_temperature");
        assert_eq!(max_temp.key.unit, "C");
        assert_eq!(max_temp.time_basis, TimeBasis::DirectRead);
        assert_eq!(max_temp.status, SampleStatus::Unavailable);
        assert_eq!(
            (
                max_temp.value,
                max_temp.sample_seq,
                max_temp.collected_at_mono_ns
            ),
            (None, None, None)
        );
    }

    assert_eq!(find(&obs_a, "fan0", "driver_speed").value, Some(32.0));
    assert_eq!(find(&obs_a, "fan1", "driver_speed").value, Some(36.0));
    assert_eq!(find(&obs_b, "fan0", "driver_speed").value, Some(38.0));

    // Legacy readings() stays compact like physical RealGpu::readings() and excludes extended-only streams.
    let legacy = hw.readings(&a.bdf, 7, 0).unwrap();
    assert!(legacy.iter().all(|r| r.key.channel_id != "pcie"));
    assert!(legacy.iter().all(|r| r.key.channel_id != "ecc"));
    assert!(legacy
        .iter()
        .all(|r| !r.key.metric.starts_with("clock_reason_")));
    assert!(legacy.iter().all(|r| !matches!(
        r.key.metric.as_str(),
        "power_limit_min" | "power_limit_max" | "power_limit_default"
    )));
    assert_eq!(
        find(&legacy, "gpu", "gpu_max_temperature").status,
        SampleStatus::Unavailable
    );
    assert_eq!(find(&legacy, "memory", "reserved").value, Some(536870912.0));
    assert_eq!(find(&legacy, "fan0", "driver_speed").value, Some(32.0));
}

#[test]
fn drop_and_restore_symbols_toggle_v04_streams_and_fallbacks() {
    let (_dir, mut hw, ids) = open_driver(570);
    let a = ids[0].clone();

    // Dropping SupportedClocksEventReasons turns all 9 clock_reason_* Unsupported while keeping thermal_limit_active Ok.
    hw.inject(
        &a.bdf,
        &SimFault::DropSymbol {
            name: "nvmlDeviceGetSupportedClocksEventReasons".into(),
        },
    )
    .unwrap();
    let obs = hw.observe_gpu(&a, 1, 0).unwrap();
    assert_eq!(
        find(&obs, "gpu", "thermal_limit_active").status,
        SampleStatus::Ok
    );
    for metric in CLOCK_REASONS {
        let row = find(&obs, "gpu", metric);
        assert_eq!(row.status, SampleStatus::Unsupported, "{metric}");
        assert_eq!(row.value, None, "{metric}");
    }

    // Dropping CurrentClocksEventReasons also marks thermal_limit_active Unsupported; legacy ThrottleReasons restores both.
    hw.inject(
        &a.bdf,
        &SimFault::DropSymbol {
            name: "nvmlDeviceGetCurrentClocksEventReasons".into(),
        },
    )
    .unwrap();
    let obs = hw.observe_gpu(&a, 1, 0).unwrap();
    assert_eq!(
        find(&obs, "gpu", "thermal_limit_active").status,
        SampleStatus::Unsupported
    );
    for name in [
        "nvmlDeviceGetCurrentClocksThrottleReasons",
        "nvmlDeviceGetSupportedClocksThrottleReasons",
    ] {
        hw.inject(&a.bdf, &SimFault::RestoreSymbol { name: name.into() })
            .unwrap();
    }
    let obs = hw.observe_gpu(&a, 1, 0).unwrap();
    assert_eq!(
        find(&obs, "gpu", "thermal_limit_active").status,
        SampleStatus::Ok
    );
    for metric in CLOCK_REASONS {
        assert_eq!(
            find(&obs, "gpu", metric).status,
            SampleStatus::Ok,
            "{metric}"
        );
    }

    // Dropping MemoryInfo_v2 marks memory/reserved Unsupported while v1 keeps total & used Ok.
    hw.inject(
        &a.bdf,
        &SimFault::DropSymbol {
            name: "nvmlDeviceGetMemoryInfo_v2".into(),
        },
    )
    .unwrap();
    let obs = hw.observe_gpu(&a, 1, 0).unwrap();
    assert_eq!(find(&obs, "memory", "total").status, SampleStatus::Ok);
    assert_eq!(find(&obs, "memory", "used").status, SampleStatus::Ok);
    assert_eq!(
        find(&obs, "memory", "reserved").status,
        SampleStatus::Unsupported
    );

    // ECC mode vs ECC counters, encoder/decoder, fan driver speed, power bounds, and PCIe link state toggle independently.
    for (symbol, channel, metric, untouched_channel, untouched_metric) in [
        (
            "nvmlDeviceGetEccMode",
            "ecc",
            "enabled_current",
            "ecc",
            "corrected_volatile",
        ),
        (
            "nvmlDeviceGetTotalEccErrors",
            "ecc",
            "corrected_volatile",
            "gpu",
            "power_usage",
        ),
        (
            "nvmlDeviceGetEncoderUtilization",
            "encoder",
            "utilization",
            "decoder",
            "utilization",
        ),
        (
            "nvmlDeviceGetDecoderUtilization",
            "decoder",
            "sampling_period",
            "gpu",
            "utilization",
        ),
        (
            "nvmlDeviceGetFanSpeed_v2",
            "fan0",
            "driver_speed",
            "fan0",
            "target",
        ),
        (
            "nvmlDeviceGetCurrPcieLinkGeneration",
            "pcie",
            "current_link_generation",
            "pcie",
            "max_link_generation",
        ),
        (
            "nvmlDeviceGetMaxPcieLinkWidth",
            "pcie",
            "max_link_width",
            "pcie",
            "current_link_width",
        ),
        (
            "nvmlDeviceGetPowerManagementDefaultLimit",
            "gpu",
            "power_limit_default",
            "gpu",
            "power_limit_min",
        ),
    ] {
        hw.inject(
            &a.bdf,
            &SimFault::DropSymbol {
                name: symbol.into(),
            },
        )
        .unwrap();
        let obs = hw.observe_gpu(&a, 1, 0).unwrap();
        assert_eq!(
            find(&obs, channel, metric).status,
            SampleStatus::Unsupported,
            "{symbol} dropped"
        );
        assert_eq!(
            find(&obs, untouched_channel, untouched_metric).status,
            SampleStatus::Ok,
            "{symbol} should not affect {untouched_channel}/{untouched_metric}"
        );
        hw.inject(
            &a.bdf,
            &SimFault::RestoreSymbol {
                name: symbol.into(),
            },
        )
        .unwrap();
        let obs = hw.observe_gpu(&a, 1, 0).unwrap();
        assert_eq!(
            find(&obs, channel, metric).status,
            SampleStatus::Ok,
            "{symbol} restored"
        );
    }
}

#[test]
fn driver_branches_align_legacy_vf_and_clock_reason_exports() {
    let (_d535, mut hw535, ids535) = open_driver(535);
    let symbols535 = hw535.inspect()["symbols"].clone();
    let list535: Vec<&str> = symbols535
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v.as_str().unwrap())
        .collect();
    assert!(list535.contains(&"nvmlDeviceGetCurrentClocksThrottleReasons"));
    assert!(list535.contains(&"nvmlDeviceGetSupportedClocksThrottleReasons"));
    assert!(!list535.contains(&"nvmlDeviceGetCurrentClocksEventReasons"));
    assert!(list535.contains(&"nvmlDeviceGetGpcClkVfOffset"));
    let obs535 = hw535.observe_gpu(&ids535[0], 1, 0).unwrap();
    for metric in CLOCK_REASONS {
        assert_eq!(find(&obs535, "gpu", metric).status, SampleStatus::Ok);
    }

    let (_d620, mut hw620, ids620) = open_driver(620);
    let caps620 = hw620.devices().unwrap();
    let symbols620 = hw620.inspect()["symbols"].clone();
    let list620: Vec<&str> = symbols620
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v.as_str().unwrap())
        .collect();
    assert!(list620.contains(&"nvmlDeviceGetCurrentClocksEventReasons"));
    assert!(list620.contains(&"nvmlDeviceGetSupportedClocksEventReasons"));
    assert!(!list620.contains(&"nvmlDeviceGetCurrentClocksThrottleReasons"));
    for legacy_symbol in [
        "nvmlDeviceGetGpcClkVfOffset",
        "nvmlDeviceGetGpcClkMinMaxVfOffset",
        "nvmlDeviceSetGpcClkVfOffset",
        "nvmlDeviceGetMemClkVfOffset",
        "nvmlDeviceGetMemClkMinMaxVfOffset",
        "nvmlDeviceSetMemClkVfOffset",
    ] {
        assert!(
            !list620.contains(&legacy_symbol),
            "branch 620 should omit legacy symbol {legacy_symbol}"
        );
    }
    for cap in &caps620 {
        assert!(!cap.offsets.is_empty());
        assert!(cap
            .offsets
            .iter()
            .all(|o| o.api == OffsetApi::ClockOffsets && o.pstate == 0));
    }

    // Legacy write fails closed with symbol_missing and zero driver calls on branch 620.
    let err = hw620
        .write(
            &ids620[0].bdf,
            &Setting::ClockOffset {
                domain: ClockDomain::Graphics,
                pstate: u32::MAX,
                mhz: 25,
            },
        )
        .unwrap_err();
    assert_eq!(err.kind, ErrorKind::Unsupported);
    assert!(err.message.contains("symbol_missing"));
    assert_eq!(hw620.inspect()["writes"][0]["called"], false);

    // RestoreSymbol still knows the legacy symbols for DriverMix fault injection.
    for legacy_symbol in [
        "nvmlDeviceGetGpcClkVfOffset",
        "nvmlDeviceGetGpcClkMinMaxVfOffset",
        "nvmlDeviceSetGpcClkVfOffset",
    ] {
        hw620
            .inject(
                &ids620[0].bdf,
                &SimFault::RestoreSymbol {
                    name: legacy_symbol.into(),
                },
            )
            .unwrap();
    }
    let restored_caps = hw620.devices().unwrap();
    assert!(restored_caps[0]
        .offsets
        .iter()
        .any(|o| o.api == OffsetApi::LegacyVfOffset && o.domain == ClockDomain::Graphics));
}

#[test]
fn gpu_max_temperature_stays_unavailable_and_mutations_refresh_v04_streams() {
    let (_dir, mut hw, ids) = open_driver(570);
    let a = ids[0].clone();

    let err = hw
        .program(
            &a.bdf,
            &Program::Capture {
                stream: "gpu.gpu_max_temperature".into(),
                value: 99.0,
            },
        )
        .unwrap_err();
    assert_eq!(err.kind, ErrorKind::Unavailable);

    // PowerBounds updates power_limit_{min,max,default} both before and after observation.
    hw.inject(
        &a.bdf,
        &SimFault::PowerBounds {
            min_mw: 150_000,
            default_mw: 250_000,
            max_mw: 320_000,
        },
    )
    .unwrap();
    let obs = hw.observe_gpu(&a, 1, 0).unwrap();
    assert_eq!(find(&obs, "gpu", "power_limit_min").value, Some(150_000.0));
    assert_eq!(
        find(&obs, "gpu", "power_limit_default").value,
        Some(250_000.0)
    );
    assert_eq!(find(&obs, "gpu", "power_limit_max").value, Some(320_000.0));

    hw.inject(&a.bdf, &SimFault::Advance { ms: 25 }).unwrap();
    hw.inject(
        &a.bdf,
        &SimFault::PowerBounds {
            min_mw: 160_000,
            default_mw: 260_000,
            max_mw: 330_000,
        },
    )
    .unwrap();
    let obs = hw.observe_gpu(&a, 1, 25_000_000).unwrap();
    assert_eq!(find(&obs, "gpu", "power_limit_min").value, Some(160_000.0));
    assert_eq!(
        find(&obs, "gpu", "power_limit_default").value,
        Some(260_000.0)
    );
    assert_eq!(find(&obs, "gpu", "power_limit_max").value, Some(330_000.0));

    // Fan setting write refreshes fan0/driver_speed alongside target and manual.
    hw.write(
        &a.bdf,
        &Setting::Fan {
            index: 0,
            percent: Some(67),
        },
    )
    .unwrap();
    let obs = hw.observe_gpu(&a, 1, 25_000_000).unwrap();
    assert_eq!(find(&obs, "fan0", "target").value, Some(67.0));
    assert_eq!(find(&obs, "fan0", "driver_speed").value, Some(67.0));
    assert_eq!(find(&obs, "fan0", "manual").value, Some(1.0));

    // Capture and Stale work across new v0.4 streams.
    for (stream, value) in [
        ("gpu.clock_reason_software_power_cap", 1.0),
        ("ecc.corrected_volatile", 3.0),
        ("encoder.utilization", 42.0),
        ("pcie.current_link_generation", 3.0),
        ("gpu.power_instant", 188_000.0),
    ] {
        hw.program(
            &a.bdf,
            &Program::Capture {
                stream: stream.into(),
                value,
            },
        )
        .unwrap();
    }
    let obs = hw.observe_gpu(&a, 1, 25_000_000).unwrap();
    assert_eq!(
        find(&obs, "gpu", "clock_reason_software_power_cap").value,
        Some(1.0)
    );
    assert_eq!(find(&obs, "ecc", "corrected_volatile").value, Some(3.0));
    assert_eq!(find(&obs, "encoder", "utilization").value, Some(42.0));
    assert_eq!(
        find(&obs, "pcie", "current_link_generation").value,
        Some(3.0)
    );
    assert_eq!(find(&obs, "gpu", "power_instant").value, Some(188_000.0));

    hw.inject(
        &a.bdf,
        &SimFault::Stale {
            metric: "ecc.corrected_volatile".into(),
        },
    )
    .unwrap();
    let obs = hw.observe_gpu(&a, 1, 25_000_000).unwrap();
    assert_eq!(
        find(&obs, "ecc", "corrected_volatile").status,
        SampleStatus::Timeout
    );

    // Reconnect and ColdBoot preserve gpu_max_temperature as Unavailable (never Pending/Ok).
    hw.inject(&a.bdf, &SimFault::Reconnect).unwrap();
    let reconnected = hw.devices().unwrap()[0].identity.clone();
    let obs = hw.observe_gpu(&reconnected, 2, 25_000_000).unwrap();
    assert_eq!(
        find(&obs, "gpu", "gpu_max_temperature").status,
        SampleStatus::Unavailable
    );
    assert_eq!(find(&obs, "gpu", "gpu_max_temperature").value, None);
}

#[test]
fn observations_and_status_payloads_stay_well_within_max_frame() {
    let (_dir, mut hw, ids) = open_driver(570);
    let [a, b]: [DeviceIdentity; 2] = ids.try_into().unwrap();

    // Advance to a realistic 15-digit monotonic nanosecond timestamp and capture PCIe byte rates.
    hw.program(&a.bdf, &Program::At { at_ms: 123_456_789 })
        .unwrap();
    for id in [&a, &b] {
        for (stream, value) in [
            ("pcie.transmit", 12_345_678_900.0),
            ("pcie.receive", 9_876_543_210.0),
        ] {
            hw.program(
                &id.bdf,
                &Program::Capture {
                    stream: stream.into(),
                    value,
                },
            )
            .unwrap();
        }
    }

    let now = hw.virtual_now_ns().unwrap();
    let obs_a = hw.observe_gpu(&a, 1, now).unwrap();
    let obs_b = hw.observe_gpu(&b, 1, now).unwrap();
    let envelope = GpuObservations {
        simulated: true,
        devices: vec![observation(&a, obs_a), observation(&b, obs_b)],
    };
    envelope.validate().unwrap();
    let obs_bytes = serde_json::to_vec(&envelope).unwrap().len();
    // Leave >= 25 KB headroom inside MAX_FRAME (65,536 B) for sim-amdgpu + drm-sysfs + RPC wrapper.
    assert!(
        obs_bytes <= MAX_FRAME - 25_000,
        "two-GPU sim.nvml observations used {obs_bytes} bytes (limit {} with 25 KB headroom)",
        MAX_FRAME - 25_000
    );

    let mut bus = TelemetryBus::new(1);
    for id in [&a, &b] {
        for reading in hw.readings(&id.bdf, 1, now).unwrap() {
            bus.ingest(reading, now).unwrap();
        }
    }
    let frame = bus.snapshot(now);
    let frame_bytes = serde_json::to_vec(&frame).unwrap().len();
    assert!(
        frame_bytes <= MAX_FRAME - 30_000,
        "legacy TelemetryFrame used {frame_bytes} bytes (limit {} with 30 KB headroom)",
        MAX_FRAME - 30_000
    );
}
