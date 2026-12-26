#![cfg(target_os = "linux")]

use isg_nvml_hal::{
    apply_transaction, guard_power_restore, GpuBackend, RealGpu, DEFAULT_VF_CACHE_MS,
    LEGACY_GLOBAL_PSTATE,
};
use isg_protocol::*;
use std::{env, fs, path::Path, process::Command};

fn boot_ns() -> u64 {
    let mut ts = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    assert_eq!(
        unsafe { libc::clock_gettime(libc::CLOCK_BOOTTIME, &mut ts) },
        0
    );
    ts.tv_sec as u64 * 1_000_000_000 + ts.tv_nsec as u64
}

fn refused(result: IsgResult<ApplyReport>) {
    match result {
        Ok(r) => assert_ne!(r.outcome, ApplyOutcome::Applied),
        Err(e) => assert!(
            matches!(e.kind, ErrorKind::Unsupported | ErrorKind::Permission),
            "{e}"
        ),
    }
}

fn exact_vf_error(gpu: &mut RealGpu, id: &DeviceIdentity, kind: ErrorKind) {
    let point = VfAdjustment {
        index: 1,
        offset_mhz: 17,
    };
    for domain in [VfDomain::Graphics, VfDomain::Memory] {
        for table in [VfTable::Base, VfTable::Current] {
            assert_eq!(
                gpu.vf_read(id, domain, table, DEFAULT_VF_CACHE_MS)
                    .unwrap_err()
                    .kind,
                kind
            );
        }
        assert_eq!(gpu.vf_write(id, domain, &[point]).unwrap_err().kind, kind);
    }
}

fn fixture(branch: u32) {
    let mut gpu = RealGpu::open().unwrap();
    let cap = gpu.devices().unwrap().remove(0);
    let bdf = cap.identity.bdf.clone();
    assert_eq!(bdf.as_str(), "00012345:21:03.7");
    assert_eq!(cap.capabilities["vbios.version"], "95.02.3C.00.01");
    assert_eq!(cap.capabilities["vbios.read"], "available");
    let offset = |pstate, mhz| Setting::ClockOffset {
        domain: ClockDomain::Memory,
        pstate,
        mhz,
    };
    let strict = ApplyParams {
        device: bdf.clone(),
        settings: vec![
            Setting::PowerLimit { mw: 180000 },
            Setting::LockedClocks {
                range: Some(ClockRange {
                    min_mhz: 900,
                    max_mhz: 1800,
                }),
            },
        ],
        transaction: "missing-policy".into(),
        timeout_s: 30,
    };
    let r = apply_transaction(&mut gpu, &strict).unwrap();
    assert_eq!(r.outcome, ApplyOutcome::Rejected);
    assert!(r.steps.iter().all(|s| !s.attempted));
    assert_eq!(
        gpu.read(&bdf, &Field::PowerLimit).unwrap(),
        Setting::PowerLimit { mw: 240000 }
    );
    for s in [
        Setting::PowerLimit { mw: 180000 },
        Setting::Fan {
            index: 1,
            percent: Some(48),
        },
        Setting::Fan {
            index: 1,
            percent: None,
        },
    ] {
        gpu.write(&bdf, &s).unwrap();
        assert_eq!(gpu.read(&bdf, &s.field()).unwrap(), s);
    }
    assert_eq!(
        gpu.read(&bdf, &Field::Fan { index: 0 }).unwrap(),
        Setting::Fan {
            index: 0,
            percent: None
        }
    );
    for s in [
        Setting::Fan {
            index: 7,
            percent: Some(22),
        },
        Setting::Fan {
            index: 1,
            percent: Some(19),
        },
        Setting::PowerLimit { mw: 999 },
    ] {
        assert!(gpu.write(&bdf, &s).is_err());
    }
    assert!(guard_power_restore(
        &mut gpu,
        &bdf,
        &Setting::PowerLimit { mw: 220000 },
        &Setting::PowerLimit { mw: 180000 }
    )
    .is_err());
    gpu.write(&bdf, &strict.settings[1]).unwrap();
    assert_eq!(
        gpu.read(&bdf, &Field::LockedClocks).unwrap_err().kind,
        ErrorKind::Unsupported
    );
    gpu.write(&bdf, &Setting::LockedClocks { range: None })
        .unwrap();
    if branch < 570 {
        assert!(cap
            .offsets
            .iter()
            .all(|o| o.api == OffsetApi::LegacyVfOffset && o.pstate == LEGACY_GLOBAL_PSTATE));
        assert_eq!(
            gpu.write(&bdf, &offset(0, 125)).unwrap_err().kind,
            ErrorKind::Unsupported
        );
        let global = offset(LEGACY_GLOBAL_PSTATE, -125);
        gpu.write(&bdf, &global).unwrap();
        assert_eq!(gpu.read(&bdf, &global.field()).unwrap(), global);
    } else if env::var("ISG_FIXTURE_READ_ONLY").as_deref() == Ok("1") {
        let current = offset(0, 0);
        assert_eq!(gpu.read(&bdf, &current.field()).unwrap(), current);
        assert!(cap
            .offsets
            .iter()
            .filter(|o| o.api == OffsetApi::ClockOffsets)
            .all(|o| o.write_support == WriteSupport::ReadOnly));
        assert_eq!(
            gpu.write(&bdf, &offset(0, 75)).unwrap_err().kind,
            ErrorKind::Unsupported
        );
        let global = offset(LEGACY_GLOBAL_PSTATE, 0);
        assert_eq!(gpu.read(&bdf, &global.field()).unwrap(), global);
    } else {
        let p0 = offset(0, 125);
        gpu.write(&bdf, &p0).unwrap();
        assert_eq!(gpu.read(&bdf, &p0.field()).unwrap(), p0);
        assert_eq!(
            gpu.write(&bdf, &offset(2, -125)).unwrap_err().kind,
            ErrorKind::Permission
        );
        let caps = gpu.devices().unwrap().remove(0);
        let state = |p| {
            caps.offsets
                .iter()
                .find(|o| o.domain == ClockDomain::Memory && o.pstate == p)
                .unwrap()
                .write_support
        };
        assert_eq!(state(0), WriteSupport::Verified);
        assert_eq!(state(2), WriteSupport::Denied);
        if branch != 620 {
            assert_eq!(
                gpu.read(&bdf, &offset(LEGACY_GLOBAL_PSTATE, 0).field())
                    .unwrap(),
                offset(LEGACY_GLOBAL_PSTATE, 0)
            );
        } else {
            assert_eq!(
                gpu.write(&bdf, &offset(LEGACY_GLOBAL_PSTATE, 60))
                    .unwrap_err()
                    .kind,
                ErrorKind::Unsupported
            );
        }
    }
    let auto = |id: &str, value: i32| ApplyParams {
        device: bdf.clone(),
        settings: vec![offset(AUTO_CLOCK_PSTATE, value)],
        transaction: id.into(),
        timeout_s: 30,
    };
    let readonly = env::var("ISG_FIXTURE_READ_ONLY").as_deref() == Ok("1");
    assert_eq!(
        cap.capabilities["nvml.clock_offsets.getter"],
        if branch == 535 {
            "symbol_missing"
        } else {
            "available"
        }
    );
    if readonly {
        refused(apply_transaction(&mut gpu, &auto("getter-only-auto", 80)));
        let global = offset(LEGACY_GLOBAL_PSTATE, 0);
        assert_eq!(gpu.read(&bdf, &global.field()).unwrap(), global);
    } else {
        let p = if branch == 535 {
            LEGACY_GLOBAL_PSTATE
        } else {
            0
        };
        let r = apply_transaction(&mut gpu, &auto("auto", 80)).unwrap();
        assert_eq!(r.outcome, ApplyOutcome::Applied);
        assert_eq!(r.steps[0].requested, offset(p, 80));
        assert_eq!(r.steps[0].readback, Some(offset(p, 80)));
        let mut duplicate = auto("overlap", 90);
        duplicate.settings.push(offset(p, 70));
        assert_eq!(
            apply_transaction(&mut gpu, &duplicate).unwrap_err().kind,
            ErrorKind::Invalid
        );
        if matches!(branch, 570 | 590) {
            env::set_var("ISG_FIXTURE_P0_SET_DENIED", "1");
            let denied = apply_transaction(&mut gpu, &auto("denied-set", 90)).unwrap();
            assert_ne!(denied.outcome, ApplyOutcome::Applied);
            assert_eq!(denied.steps[0].requested, offset(0, 90));
            env::remove_var("ISG_FIXTURE_P0_SET_DENIED");
            env::set_var("ISG_FIXTURE_P0_GET_DENIED", "1");
            refused(apply_transaction(&mut gpu, &auto("denied-get", 95)));
            env::remove_var("ISG_FIXTURE_P0_GET_DENIED");
            let global = offset(LEGACY_GLOBAL_PSTATE, 0);
            assert_eq!(gpu.read(&bdf, &global.field()).unwrap(), global);
        }
    }
    let pstate = if branch == 535 {
        LEGACY_GLOBAL_PSTATE
    } else {
        0
    };
    let scalar = |domain| Field::ClockOffset { domain, pstate };
    let controls = [
        Field::PowerLimit,
        scalar(ClockDomain::Graphics),
        scalar(ClockDomain::Memory),
    ];
    let before = controls
        .each_ref()
        .map(|field| gpu.read(&bdf, field).unwrap());
    exact_vf_error(&mut gpu, &cap.identity, ErrorKind::Unsupported);
    assert_eq!(
        controls.map(|field| gpu.read(&bdf, &field).unwrap()),
        before
    );

    let epoch = 17;
    let start = boot_ns();
    let readings = gpu.observe_gpu(&cap.identity, epoch, start).unwrap();
    let end = boot_ns();
    GpuObservation {
        binding: GpuBinding {
            bdf: bdf.clone(),
            uuid: Some(cap.identity.uuid.clone()),
            generation: cap.identity.generation,
            vendor: GpuVendor::Nvidia,
        },
        provider: "nvml".into(),
        readings: readings.clone(),
    }
    .validate()
    .unwrap();
    let generation = cap.identity.generation.to_string();
    assert!(readings.iter().all(|r| r.key.provider == "nvml"
        && r.key.device_id == cap.identity.uuid
        && !r.key.channel_id.is_empty()
        && !r.key.unit.is_empty()
        && r.ttl_ns > 0
        && r.bus_epoch == epoch
        && r.provider_epoch == generation
        && r.key.metric != "xid"));
    let metric = |channel: &str, name: &str| {
        readings
            .iter()
            .find(|r| r.key.channel_id == channel && r.key.metric == name)
            .unwrap()
    };
    use SampleStatus::{Ok as Measured, PermissionDenied, Unsupported};
    for (channel, name, unit, status, value) in [
        ("gpu", "gpu_temperature", "C", Measured, Some(45.0)),
        ("gpu", "shutdown_temperature", "C", Measured, Some(98.0)),
        ("gpu", "slowdown_temperature", "C", Measured, Some(93.0)),
        (
            "gpu",
            "memory_max_temperature_threshold",
            "C",
            Measured,
            Some(95.0),
        ),
        (
            "gpu",
            "gpu_max_temperature_threshold",
            "C",
            Measured,
            Some(83.0),
        ),
        (
            "gpu",
            "acoustic_min_temperature_threshold",
            "C",
            Measured,
            Some(65.0),
        ),
        (
            "gpu",
            "acoustic_current_temperature_threshold",
            "C",
            Measured,
            Some(83.0),
        ),
        (
            "gpu",
            "acoustic_max_temperature_threshold",
            "C",
            Measured,
            Some(88.0),
        ),
        ("memory", "memory_temperature", "C", PermissionDenied, None),
        ("gpu", "power_limit_min", "mW", Measured, Some(100_000.0)),
        ("gpu", "power_limit_max", "mW", Measured, Some(300_000.0)),
        (
            "gpu",
            "power_limit_default",
            "mW",
            Measured,
            Some(240_000.0),
        ),
        (
            "gpu",
            "total_energy_consumption",
            "mJ",
            Measured,
            Some(42_000_000.0),
        ),
        ("gpu", "power_instant", "mW", Measured, Some(0.0)),
        ("gpu", "power_average_1s", "mW", Unsupported, None),
        ("gpu", "pstate", "index", Measured, Some(0.0)),
        ("graphics", "clock", "MHz", Measured, Some(1845.0)),
        ("sm", "clock", "MHz", Measured, Some(1845.0)),
        ("memory", "clock", "MHz", Measured, Some(9501.0)),
        ("video", "clock", "MHz", Measured, Some(1620.0)),
        ("graphics", "max_clock", "MHz", Measured, Some(2520.0)),
        ("sm", "max_clock", "MHz", Measured, Some(2520.0)),
        ("memory", "max_clock", "MHz", Measured, Some(10501.0)),
        ("encoder", "utilization", "%", Measured, Some(0.0)),
        ("encoder", "sampling_period", "us", Measured, Some(166667.0)),
        ("decoder", "utilization", "%", Measured, Some(12.0)),
        ("decoder", "sampling_period", "us", Measured, Some(166667.0)),
        ("fan0", "driver_speed", "%", Measured, Some(32.0)),
        ("fan1", "driver_speed", "%", Measured, Some(48.0)),
        (
            "memory",
            "bar1_total",
            "bytes",
            Measured,
            Some((256u64 << 20) as f64),
        ),
        (
            "memory",
            "bar1_used",
            "bytes",
            Measured,
            Some((64u64 << 20) as f64),
        ),
        (
            "memory",
            "bar1_free",
            "bytes",
            Measured,
            Some((192u64 << 20) as f64),
        ),
        (
            "pcie",
            "current_link_generation",
            "gen",
            Measured,
            Some(4.0),
        ),
        ("pcie", "max_link_generation", "gen", Measured, Some(4.0)),
        ("pcie", "current_link_width", "lanes", Measured, Some(16.0)),
        ("pcie", "max_link_width", "lanes", Measured, Some(16.0)),
        ("pcie", "replay_counter", "count", Measured, Some(0.0)),
        (
            "gpu",
            "clock_reason_gpu_idle",
            "bool",
            Measured,
            Some(f64::from(branch != 535)),
        ),
        (
            "gpu",
            "clock_reason_applications_clocks_setting",
            "bool",
            Measured,
            Some(f64::from(branch == 535)),
        ),
        (
            "gpu",
            "clock_reason_software_power_cap",
            "bool",
            Measured,
            Some(f64::from(branch == 535)),
        ),
        (
            "gpu",
            "clock_reason_hardware_slowdown",
            "bool",
            Unsupported,
            None,
        ),
        (
            "gpu",
            "clock_reason_sync_boost",
            "bool",
            Measured,
            Some(0.0),
        ),
        (
            "gpu",
            "clock_reason_software_thermal_slowdown",
            "bool",
            Unsupported,
            None,
        ),
        (
            "gpu",
            "clock_reason_hardware_thermal_slowdown",
            "bool",
            Unsupported,
            None,
        ),
        (
            "gpu",
            "clock_reason_hardware_power_brake",
            "bool",
            Unsupported,
            None,
        ),
        (
            "gpu",
            "clock_reason_display_clock_setting",
            "bool",
            Measured,
            Some(f64::from(branch != 535)),
        ),
    ] {
        let row = metric(channel, name);
        assert_eq!(
            (row.key.unit.as_str(), row.status, row.value),
            (unit, status, value),
            "{name}"
        );
        assert_eq!(
            row.collected_at_mono_ns.is_some(),
            status == Measured,
            "{name}"
        );
    }
    assert!((start..=end).contains(
        &metric("gpu", "gpu_temperature")
            .collected_at_mono_ns
            .unwrap()
    ));
    assert_eq!(
        metric("gpu", "gpu_temperature").time_basis,
        TimeBasis::DirectRead
    );
    let instant = metric("gpu", "power_instant");
    assert_eq!(instant.time_basis, TimeBasis::SourceSample);
    // The source clock in the fixture dates this field 20 ms before the NVML call.
    assert!(end - instant.collected_at_mono_ns.unwrap() >= 19_000_000);
    assert_eq!(
        metric("gpu", "gpu_max_temperature").status,
        SampleStatus::Unavailable
    );
    assert_eq!(metric("gpu", "gpu_max_temperature").value, None);
    for (raw_metric, gb_metric, value) in [
        ("transmit_native", "transmit_gb_s", 12345.0),
        ("receive_native", "receive_gb_s", 0.0),
    ] {
        let raw = metric("pcie", raw_metric);
        assert_eq!((raw.key.unit.as_str(), raw.value), ("KB/s", Some(value)));
        let rate = metric("pcie", gb_metric);
        assert_eq!(
            (rate.key.unit.as_str(), rate.status, rate.value),
            ("GB/s", SampleStatus::Unavailable, None)
        );
    }
    assert_eq!(
        metric("ecc", "corrected_volatile").value,
        (branch != 535).then_some(0.0)
    );
    assert_eq!(
        metric("ecc", "uncorrected_volatile").value,
        (branch != 535).then_some(5.0)
    );
    assert_eq!(
        metric("ecc", "enabled_current").value,
        (branch != 535).then_some(1.0)
    );
    assert_eq!(
        metric("ecc", "enabled_pending").value,
        (branch != 535).then_some(0.0)
    );
    assert_eq!(
        metric("ecc", "corrected_aggregate").status,
        match branch {
            535 => Unsupported,
            620 => SampleStatus::Unavailable,
            _ => Measured,
        }
    );
    assert_eq!(
        metric("ecc", "corrected_aggregate").value,
        matches!(branch, 570 | 590).then_some(57.0)
    );
    assert_eq!(
        metric("ecc", "uncorrected_aggregate").status,
        if branch == 535 {
            Unsupported
        } else {
            PermissionDenied
        }
    );
    assert_eq!(
        metric("fan1", "expected_rpm").value,
        (branch >= 570).then_some(1801.0)
    );
    assert_eq!(metric("memory", "used").value, Some((3u64 << 30) as f64));
    assert_eq!(
        metric("memory", "reserved").value,
        Some((1u64 << 30) as f64)
    );
    assert_eq!(metric("gpu", "utilization").value, Some(70.0));
    assert_eq!(metric("memory", "utilization").value, Some(20.0));
    let watchdog = gpu.readings(&bdf, epoch, boot_ns()).unwrap();
    assert!(watchdog.iter().any(|r| r.key.channel_id == "pcie"
        && r.key.metric == "transmit"
        && r.key.unit == "KB/s"
        && r.value == Some(12345.0)));
    assert!(watchdog.iter().all(|r| r.key.channel_id != "ecc"
        && !r.key.metric.ends_with("_gb_s")
        && !r.key.metric.starts_with("clock_reason_")
        && !r.key.metric.starts_with("bar1_")
        && r.key.metric != "replay_counter"));
    let xid = watchdog.iter().find(|r| r.key.metric == "xid").unwrap();
    assert_eq!(
        (xid.key.device_id.as_str(), xid.value),
        (cap.identity.uuid.as_str(), Some(31.0))
    );
    let second = gpu.readings(&bdf, epoch, boot_ns()).unwrap();
    let power = second
        .iter()
        .find(|r| r.key.metric == "power_instant")
        .unwrap();
    assert_eq!(
        power.collected_at_mono_ns,
        metric("gpu", "power_instant").collected_at_mono_ns
    );
    assert_eq!(power.sample_seq, metric("gpu", "power_instant").sample_seq);
    assert!(second.iter().all(|r| r.key.metric != "xid"));
    env::set_var("ISG_FIXTURE_LOST", "1");
    assert_eq!(
        gpu.readings(&bdf, 1, 10_200_000_000).unwrap_err().kind,
        ErrorKind::DeviceLost
    );
    assert_eq!(
        gpu.read(&bdf, &Field::PowerLimit).unwrap_err().kind,
        ErrorKind::DeviceLost
    );
    env::remove_var("ISG_FIXTURE_LOST");
    let rebound = gpu.devices().unwrap().remove(0);
    assert_eq!(rebound.identity.uuid, cap.identity.uuid);
    assert!(rebound.identity.generation > cap.identity.generation);
    assert_eq!(
        gpu.observe_gpu(&cap.identity, epoch, boot_ns())
            .unwrap_err()
            .kind,
        ErrorKind::Conflict
    );
    exact_vf_error(&mut gpu, &cap.identity, ErrorKind::Conflict);
    env::set_var("ISG_FIXTURE_REPLACED", "1");
    assert!(gpu.verify_identity(&cap.identity).is_err());
    let replacement = gpu.devices().unwrap().remove(0);
    assert_ne!(replacement.identity.uuid, cap.identity.uuid);
    assert_ne!(replacement.identity.generation, cap.identity.generation);
}

fn compile_fixture_with(source: &Path, so: &Path, branch: u32, readonly: u32, extra_defs: &[&str]) {
    let mut cmd = Command::new("cc");
    cmd.args(["-std=c11", "-shared", "-fPIC", "-O0", "-Wall", "-Wextra"])
        .arg(format!("-DBRANCH={branch}"))
        .arg(format!("-DHIDE_MODERN_SETTER={readonly}"));
    for def in extra_defs {
        cmd.arg(def);
    }
    let compile = cmd.arg(source).arg("-o").arg(so).output().unwrap();
    assert!(
        compile.status.success(),
        "{}",
        String::from_utf8_lossy(&compile.stderr)
    );
    assert!(
        compile.stderr.is_empty(),
        "unexpected C compiler warnings for branch {branch} readonly {readonly} {extra_defs:?}: {}",
        String::from_utf8_lossy(&compile.stderr)
    );
}

fn compile_fixture(source: &Path, so: &Path, branch: u32, readonly: u32) {
    compile_fixture_with(source, so, branch, readonly, &[]);
}

fn clear_fixture_env(cmd: &mut Command) {
    for key in [
        "ISG_FIXTURE_REPLACED",
        "ISG_FIXTURE_LOST",
        "ISG_FIXTURE_P0_GET_DENIED",
        "ISG_FIXTURE_P0_SET_DENIED",
        "ISG_FIXTURE_POWER_STEP_MW",
        "ISG_FIXTURE_CLOCK_STEP_MHZ",
        "ISG_FIXTURE_QUANTIZE_MODE",
        "ISG_FIXTURE_ENFORCED_POWER_MW",
        "ISG_FIXTURE_EXTERNAL_POWER_MW",
        "ISG_FIXTURE_EXTERNAL_CLOCK_MHZ",
        "ISG_FIXTURE_EXTERNAL_AFTER_READS",
        "ISG_MOCK_GPU_COUNT",
        "ISG_MOCK_FAIL_INDEX",
        "ISG_MOCK_DUP_BDF",
        "ISG_MOCK_DUP_UUID",
        "ISG_MOCK_DISABLE_BY_UUID",
        "ISG_MOCK_DISABLE_BY_PCI",
        "ISG_MOCK_VBIOS_UNSUPPORTED",
        "ISG_MOCK_PSTATE",
        "ISG_MOCK_CLOCK_ZERO",
        "ISG_MOCK_VIDEO_CLOCK_UNSUPPORTED",
        "ISG_MOCK_ACOUSTIC_UNSUPPORTED",
        "ISG_MOCK_POWER_BOUNDS_BAD",
        "ISG_MOCK_ENERGY_OVERFLOW",
        "ISG_MOCK_FAN0_SPEED",
        "ISG_MOCK_MEM_V1_BAD",
        "ISG_MOCK_BAR1_BAD",
        "ISG_MOCK_ENCODER_UTIL",
        "ISG_MOCK_DECODER_UTIL",
        "ISG_MOCK_FIELD_TIME",
        "ISG_MOCK_FIELD_MODE",
        "ISG_MOCK_CURRENT_REASONS",
        "ISG_MOCK_SUPPORTED_REASONS",
    ] {
        cmd.env_remove(key);
    }
}

// Load the synthetic SONAME in fresh subprocesses. The parent never changes a host
// driver, device, loader path, or process environment.
#[test]
fn public_nvml_abi() {
    if let Ok(branch) = env::var("ISG_PUBLIC_ABI_FIXTURE") {
        fixture(branch.parse().unwrap());
        return;
    }
    let sources = tempfile::tempdir().unwrap();
    let source = sources.path().join("public_nvml.c");
    fs::write(&source, include_bytes!("fixtures/public_nvml.c")).unwrap();
    for (branch, readonly) in [(535, 0), (570, 0), (570, 1), (590, 0), (620, 0)] {
        let root = tempfile::tempdir().unwrap();
        let so = root.path().join("libnvidia-ml.so.1");
        compile_fixture(&source, &so, branch, readonly);
        let mut cmd = Command::new(env::current_exe().unwrap());
        cmd.args(["--exact", "public_nvml_abi", "--nocapture"])
            .env("LD_LIBRARY_PATH", root.path())
            .env("ISG_PUBLIC_ABI_FIXTURE", branch.to_string())
            .env("ISG_FIXTURE_READ_ONLY", readonly.to_string());
        clear_fixture_env(&mut cmd);
        let child = cmd.output().unwrap();
        assert!(
            child.status.success(),
            "synthetic branch {branch}: {} {}",
            String::from_utf8_lossy(&child.stdout),
            String::from_utf8_lossy(&child.stderr)
        );
    }
}

fn quantized_fixture(branch: u32) {
    let mut gpu = RealGpu::open().unwrap();
    let cap = gpu.devices().unwrap().remove(0);
    let bdf = cap.identity.bdf.clone();
    assert_eq!(cap.power.as_ref().unwrap().step_mw, None);
    assert!(cap.offsets.iter().all(|o| o.step_mhz.is_none()));
    assert_eq!(cap.locked_clock_step_mhz, None);

    let pstate = if branch == 535 {
        LEGACY_GLOBAL_PSTATE
    } else {
        0
    };
    let offset_key = if branch == 535 {
        "offset.graphics.global.write"
    } else {
        "offset.graphics.p0.write"
    };
    let gfx = |mhz| Setting::ClockOffset {
        domain: ClockDomain::Graphics,
        pstate,
        mhz,
    };

    // 1. Raw quantized writes BEFORE apply_transaction() verify readback_mismatch
    //    and non-Verified support, plus guard against disabled fixture quantization.
    gpu.write(&bdf, &gfx(-1)).unwrap();
    let got_clock = gpu.read(&bdf, &gfx(-1).field()).unwrap();
    assert_eq!(got_clock, gfx(-15));
    assert_ne!(got_clock, gfx(-1));
    let caps = gpu.devices().unwrap().remove(0);
    let gfx_cap = caps
        .offsets
        .iter()
        .find(|o| o.domain == ClockDomain::Graphics && o.pstate == pstate)
        .unwrap();
    assert_ne!(gfx_cap.write_support, WriteSupport::Verified);
    assert!(
        caps.capabilities[offset_key].starts_with("readback_mismatch:"),
        "unexpected offset capability: {}",
        caps.capabilities[offset_key]
    );
    gpu.write(&bdf, &gfx(0)).unwrap();
    assert_eq!(gpu.read(&bdf, &gfx(0).field()).unwrap(), gfx(0));

    gpu.write(&bdf, &Setting::PowerLimit { mw: 239_500 })
        .unwrap();
    let got_power = gpu.read(&bdf, &Field::PowerLimit).unwrap();
    assert_eq!(got_power, Setting::PowerLimit { mw: 239_000 });
    assert_ne!(got_power, Setting::PowerLimit { mw: 239_500 });
    let caps = gpu.devices().unwrap().remove(0);
    assert!(
        caps.capabilities["power.write"].starts_with("readback_mismatch:"),
        "unexpected power capability: {}",
        caps.capabilities["power.write"]
    );
    gpu.write(&bdf, &Setting::PowerLimit { mw: 240_000 })
        .unwrap();
    assert_eq!(
        gpu.read(&bdf, &Field::PowerLimit).unwrap(),
        Setting::PowerLimit { mw: 240_000 }
    );

    // 2. Non-aligned apply_transaction rolls back cleanly to exact baseline.
    let clock_tx = ApplyParams {
        device: bdf.clone(),
        settings: vec![gfx(-1)],
        transaction: "quant-clock-floor".into(),
        timeout_s: 30,
    };
    let report = apply_transaction(&mut gpu, &clock_tx).unwrap();
    assert_eq!(report.outcome, ApplyOutcome::Restored);
    assert_eq!((report.restored, report.required), (1, 1));
    assert!(report.steps[0].detail.contains("forward_readback="));
    assert_eq!(gpu.read(&bdf, &gfx(0).field()).unwrap(), gfx(0));

    let power_tx = ApplyParams {
        device: bdf.clone(),
        settings: vec![Setting::PowerLimit { mw: 239_500 }],
        transaction: "quant-power-1w".into(),
        timeout_s: 30,
    };
    let report = apply_transaction(&mut gpu, &power_tx).unwrap();
    assert_eq!(report.outcome, ApplyOutcome::Restored);
    assert_eq!((report.restored, report.required), (1, 1));
    assert_eq!(
        gpu.read(&bdf, &Field::PowerLimit).unwrap(),
        Setting::PowerLimit { mw: 240_000 }
    );

    env::set_var("ISG_FIXTURE_POWER_STEP_MW", "5000");
    let power_5w_tx = ApplyParams {
        device: bdf.clone(),
        settings: vec![Setting::PowerLimit { mw: 239_000 }],
        transaction: "quant-power-5w".into(),
        timeout_s: 30,
    };
    let report = apply_transaction(&mut gpu, &power_5w_tx).unwrap();
    assert_eq!(report.outcome, ApplyOutcome::Restored);
    assert_eq!((report.restored, report.required), (1, 1));
    assert_eq!(
        gpu.read(&bdf, &Field::PowerLimit).unwrap(),
        Setting::PowerLimit { mw: 240_000 }
    );
    env::set_var("ISG_FIXTURE_POWER_STEP_MW", "1000");

    // 3. Grid-aligned writes apply cleanly and mark capabilities verified.
    let aligned_tx = ApplyParams {
        device: bdf.clone(),
        settings: vec![Setting::PowerLimit { mw: 239_000 }, gfx(-15)],
        transaction: "quant-aligned".into(),
        timeout_s: 30,
    };
    let report = apply_transaction(&mut gpu, &aligned_tx).unwrap();
    assert_eq!(report.outcome, ApplyOutcome::Applied);
    assert_eq!(
        gpu.read(&bdf, &Field::PowerLimit).unwrap(),
        Setting::PowerLimit { mw: 239_000 }
    );
    assert_eq!(gpu.read(&bdf, &gfx(0).field()).unwrap(), gfx(-15));
    let caps = gpu.devices().unwrap().remove(0);
    let gfx_cap = caps
        .offsets
        .iter()
        .find(|o| o.domain == ClockDomain::Graphics && o.pstate == pstate)
        .unwrap();
    assert_eq!(gfx_cap.write_support, WriteSupport::Verified);
    assert!(caps.capabilities[offset_key].starts_with("verified:"));
    assert!(caps.capabilities["power.write"].starts_with("verified:"));

    let restore_tx = ApplyParams {
        device: bdf.clone(),
        settings: vec![Setting::PowerLimit { mw: 240_000 }, gfx(0)],
        transaction: "quant-reset-baseline".into(),
        timeout_s: 30,
    };
    assert_eq!(
        apply_transaction(&mut gpu, &restore_tx).unwrap().outcome,
        ApplyOutcome::Applied
    );

    // 4. External modification after quantized write aborts rollback and preserves external value.
    env::set_var("ISG_FIXTURE_EXTERNAL_CLOCK_MHZ", "-30");
    env::set_var("ISG_FIXTURE_EXTERNAL_AFTER_READS", "1");
    let ext_clock_tx = ApplyParams {
        device: bdf.clone(),
        settings: vec![gfx(-1)],
        transaction: "quant-ext-clock".into(),
        timeout_s: 30,
    };
    let report = apply_transaction(&mut gpu, &ext_clock_tx).unwrap();
    assert_eq!(report.outcome, ApplyOutcome::Partial);
    assert_eq!((report.restored, report.required), (0, 1));
    assert_eq!(gpu.read(&bdf, &gfx(0).field()).unwrap(), gfx(-30));
    env::remove_var("ISG_FIXTURE_EXTERNAL_CLOCK_MHZ");
    env::remove_var("ISG_FIXTURE_EXTERNAL_AFTER_READS");

    env::set_var("ISG_FIXTURE_EXTERNAL_POWER_MW", "225000");
    env::set_var("ISG_FIXTURE_EXTERNAL_AFTER_READS", "1");
    let ext_power_tx = ApplyParams {
        device: bdf.clone(),
        settings: vec![Setting::PowerLimit { mw: 239_500 }],
        transaction: "quant-ext-power".into(),
        timeout_s: 30,
    };
    let report = apply_transaction(&mut gpu, &ext_power_tx).unwrap();
    assert_eq!(report.outcome, ApplyOutcome::Partial);
    assert_eq!((report.restored, report.required), (0, 1));
    assert_eq!(
        gpu.read(&bdf, &Field::PowerLimit).unwrap(),
        Setting::PowerLimit { mw: 225_000 }
    );
    env::remove_var("ISG_FIXTURE_EXTERNAL_POWER_MW");
    env::remove_var("ISG_FIXTURE_EXTERNAL_AFTER_READS");
}

#[test]
fn public_nvml_quantized_write_and_rollback() {
    if let Ok(branch) = env::var("ISG_PUBLIC_ABI_QUANTIZED_FIXTURE") {
        quantized_fixture(branch.parse().unwrap());
        return;
    }
    let sources = tempfile::tempdir().unwrap();
    let source = sources.path().join("public_nvml.c");
    fs::write(&source, include_bytes!("fixtures/public_nvml.c")).unwrap();
    for branch in [535, 570, 620] {
        let root = tempfile::tempdir().unwrap();
        let so = root.path().join("libnvidia-ml.so.1");
        compile_fixture(&source, &so, branch, 0);
        let mut cmd = Command::new(env::current_exe().unwrap());
        cmd.args([
            "--exact",
            "public_nvml_quantized_write_and_rollback",
            "--nocapture",
        ])
        .env("LD_LIBRARY_PATH", root.path())
        .env("ISG_PUBLIC_ABI_QUANTIZED_FIXTURE", branch.to_string())
        .env_remove("ISG_PUBLIC_ABI_FIXTURE")
        .env_remove("ISG_FIXTURE_READ_ONLY");
        clear_fixture_env(&mut cmd);
        cmd.env("ISG_FIXTURE_CLOCK_STEP_MHZ", "15")
            .env("ISG_FIXTURE_POWER_STEP_MW", "1000")
            .env("ISG_FIXTURE_QUANTIZE_MODE", "floor")
            .env("ISG_FIXTURE_ENFORCED_POWER_MW", "240000");
        let child = cmd.output().unwrap();
        assert!(
            child.status.success(),
            "quantized synthetic branch {branch}: {} {}",
            String::from_utf8_lossy(&child.stdout),
            String::from_utf8_lossy(&child.stderr)
        );
    }
}

fn find_metric<'a>(readings: &'a [Reading], channel: &str, name: &str) -> &'a Reading {
    readings
        .iter()
        .find(|r| r.key.channel_id == channel && r.key.metric == name)
        .unwrap_or_else(|| panic!("missing reading {channel}/{name}"))
}

fn multi_gpu_fixture(mode: &str) {
    let mut gpu = RealGpu::open().unwrap();
    let devs = gpu.devices().unwrap();
    assert_eq!(devs.len(), 2);
    let bdf0 = devs[0].identity.bdf.clone();
    let bdf1 = devs[1].identity.bdf.clone();
    assert_eq!(bdf0.as_str(), "00012345:21:03.7");
    assert_eq!(bdf1.as_str(), "00012345:22:04.0");
    assert_eq!(devs[0].identity.uuid, "GPU-fixture-A");
    assert_eq!(devs[1].identity.uuid, "GPU-fixture-B");
    assert_eq!(devs[0].capabilities["vbios.version"], "95.02.3C.00.01");
    assert_eq!(devs[1].capabilities["vbios.version"], "95.02.3C.00.02");

    let gfx0 = Setting::ClockOffset {
        domain: ClockDomain::Graphics,
        pstate: 0,
        mhz: 45,
    };
    gpu.write(&bdf0, &Setting::PowerLimit { mw: 190_000 })
        .unwrap();
    gpu.write(&bdf0, &gfx0).unwrap();
    assert_eq!(
        gpu.read(&bdf0, &Field::PowerLimit).unwrap(),
        Setting::PowerLimit { mw: 190_000 }
    );
    assert_eq!(gpu.read(&bdf0, &gfx0.field()).unwrap(), gfx0);
    assert_eq!(
        gpu.read(&bdf1, &Field::PowerLimit).unwrap(),
        Setting::PowerLimit { mw: 250_000 }
    );
    assert_eq!(
        gpu.read(&bdf1, &gfx0.field()).unwrap(),
        Setting::ClockOffset {
            domain: ClockDomain::Graphics,
            pstate: 0,
            mhz: 0,
        }
    );

    gpu.write(&bdf1, &Setting::PowerLimit { mw: 210_000 })
        .unwrap();
    assert_eq!(
        gpu.read(&bdf0, &Field::PowerLimit).unwrap(),
        Setting::PowerLimit { mw: 190_000 }
    );
    assert_eq!(
        gpu.read(&bdf1, &Field::PowerLimit).unwrap(),
        Setting::PowerLimit { mw: 210_000 }
    );

    if mode != "multi" {
        return;
    }

    // Per-GPU Xid event sets dequeue independently without cross-talk.
    let r0 = gpu.readings(&bdf0, 1, boot_ns()).unwrap();
    assert_eq!(find_metric(&r0, "gpu", "xid").value, Some(31.0));
    let r0_second = gpu.readings(&bdf0, 1, boot_ns()).unwrap();
    assert!(r0_second.iter().all(|r| r.key.metric != "xid"));
    let r1 = gpu.readings(&bdf1, 1, boot_ns()).unwrap();
    assert_eq!(find_metric(&r1, "gpu", "xid").value, Some(79.0));
    let r1_second = gpu.readings(&bdf1, 1, boot_ns()).unwrap();
    assert!(r1_second.iter().all(|r| r.key.metric != "xid"));

    // Per-GPU observe_gpu readings remain isolated by device identity.
    let obs0 = gpu.observe_gpu(&devs[0].identity, 2, boot_ns()).unwrap();
    let obs1 = gpu.observe_gpu(&devs[1].identity, 2, boot_ns()).unwrap();
    assert_eq!(
        find_metric(&obs0, "pcie", "current_link_generation").value,
        Some(4.0)
    );
    assert_eq!(
        find_metric(&obs0, "pcie", "current_link_width").value,
        Some(16.0)
    );
    assert_eq!(
        find_metric(&obs0, "pcie", "replay_counter").value,
        Some(0.0)
    );
    assert_eq!(
        find_metric(&obs0, "gpu", "total_energy_consumption").value,
        Some(42_000_000.0)
    );
    assert_eq!(
        find_metric(&obs1, "pcie", "current_link_generation").value,
        Some(5.0)
    );
    assert_eq!(
        find_metric(&obs1, "pcie", "current_link_width").value,
        Some(8.0)
    );
    assert_eq!(
        find_metric(&obs1, "pcie", "replay_counter").value,
        Some(3.0)
    );
    assert_eq!(
        find_metric(&obs1, "gpu", "total_energy_consumption").value,
        Some(55_000_000.0)
    );

    // Runtime locate() fallback: ByUUID unsupported -> ByPciBusId_v2.
    env::set_var("ISG_MOCK_DISABLE_BY_UUID", "1");
    assert_eq!(
        gpu.read(&bdf0, &Field::PowerLimit).unwrap(),
        Setting::PowerLimit { mw: 190_000 }
    );
    gpu.write(&bdf1, &Setting::PowerLimit { mw: 220_000 })
        .unwrap();
    assert_eq!(
        gpu.read(&bdf1, &Field::PowerLimit).unwrap(),
        Setting::PowerLimit { mw: 220_000 }
    );

    // Runtime locate() fallback: ByUUID + ByPciBusId_v2 unsupported -> full scan.
    env::set_var("ISG_MOCK_DISABLE_BY_PCI", "1");
    assert_eq!(
        gpu.read(&bdf0, &Field::PowerLimit).unwrap(),
        Setting::PowerLimit { mw: 190_000 }
    );
    assert_eq!(
        gpu.read(&bdf1, &Field::PowerLimit).unwrap(),
        Setting::PowerLimit { mw: 220_000 }
    );

    // Duplicate binding discovered during locate() full scan triggers Conflict.
    env::set_var("ISG_MOCK_DUP_BDF", "1");
    env::set_var("ISG_MOCK_DUP_UUID", "1");
    assert_eq!(
        gpu.read(&bdf0, &Field::PowerLimit).unwrap_err().kind,
        ErrorKind::Conflict
    );
    env::remove_var("ISG_MOCK_DUP_BDF");
    env::remove_var("ISG_MOCK_DUP_UUID");
    env::remove_var("ISG_MOCK_DISABLE_BY_UUID");
    env::remove_var("ISG_MOCK_DISABLE_BY_PCI");

    // Partial index failure preserves healthy sibling and records diagnostic.
    env::set_var("ISG_MOCK_FAIL_INDEX", "0");
    let partial = gpu.devices().unwrap();
    assert_eq!(partial.len(), 1);
    assert_eq!(partial[0].identity.bdf, bdf1);
    assert!(
        partial[0].capabilities["enumeration.index.0"].contains("NVML_ERROR_NO_PERMISSION"),
        "unexpected partial enumeration diagnostic: {}",
        partial[0].capabilities["enumeration.index.0"]
    );
    env::remove_var("ISG_MOCK_FAIL_INDEX");

    // Duplicate BDF conflict invalidates all bindings.
    env::set_var("ISG_MOCK_DUP_BDF", "1");
    assert_eq!(gpu.devices().unwrap_err().kind, ErrorKind::Conflict);
    assert_eq!(
        gpu.read(&bdf1, &Field::PowerLimit).unwrap_err().kind,
        ErrorKind::DeviceLost
    );
    env::remove_var("ISG_MOCK_DUP_BDF");

    // Duplicate UUID conflict invalidates all bindings.
    env::set_var("ISG_MOCK_DUP_UUID", "1");
    assert_eq!(gpu.devices().unwrap_err().kind, ErrorKind::Conflict);
    env::remove_var("ISG_MOCK_DUP_UUID");

    // Enumeration limit (> 256 devices) is rejected cleanly.
    env::set_var("ISG_MOCK_GPU_COUNT", "257");
    assert_eq!(gpu.devices().unwrap_err().kind, ErrorKind::Readback);
    env::set_var("ISG_MOCK_GPU_COUNT", "2");
}

#[test]
fn public_nvml_multi_gpu_and_locate_fallbacks() {
    if let Ok(mode) = env::var("ISG_PUBLIC_ABI_MULTI_FIXTURE") {
        multi_gpu_fixture(&mode);
        return;
    }
    let sources = tempfile::tempdir().unwrap();
    let source = sources.path().join("public_nvml.c");
    fs::write(&source, include_bytes!("fixtures/public_nvml.c")).unwrap();
    let cases: &[(&str, &[&str])] = &[
        ("multi", &[]),
        ("hide-uuid", &["-DHIDE_BY_UUID=1"]),
        ("hide-uuid-pci", &["-DHIDE_BY_UUID=1", "-DHIDE_BY_PCI=1"]),
    ];
    for (mode, defs) in cases {
        let root = tempfile::tempdir().unwrap();
        let so = root.path().join("libnvidia-ml.so.1");
        compile_fixture_with(&source, &so, 570, 0, defs);
        let mut cmd = Command::new(env::current_exe().unwrap());
        cmd.args([
            "--exact",
            "public_nvml_multi_gpu_and_locate_fallbacks",
            "--nocapture",
        ])
        .env("LD_LIBRARY_PATH", root.path())
        .env("ISG_PUBLIC_ABI_MULTI_FIXTURE", mode)
        .env_remove("ISG_PUBLIC_ABI_FIXTURE")
        .env_remove("ISG_PUBLIC_ABI_QUANTIZED_FIXTURE")
        .env_remove("ISG_PUBLIC_ABI_VALIDATION_FIXTURE")
        .env_remove("ISG_PUBLIC_ABI_NEAREST_FIXTURE")
        .env_remove("ISG_FIXTURE_READ_ONLY");
        clear_fixture_env(&mut cmd);
        cmd.env("ISG_MOCK_GPU_COUNT", "2");
        let child = cmd.output().unwrap();
        assert!(
            child.status.success(),
            "multi-GPU mode {mode}: {} {}",
            String::from_utf8_lossy(&child.stdout),
            String::from_utf8_lossy(&child.stderr)
        );
    }
}

fn validation_fixture(mode: &str) {
    let mut gpu = RealGpu::open().unwrap();
    let cap = gpu.devices().unwrap().remove(0);

    if mode == "mem-v1" {
        assert!(
            cap.capabilities["memory.accounting"].contains("nvmlDeviceGetMemoryInfo v1"),
            "unexpected memory.accounting: {}",
            cap.capabilities["memory.accounting"]
        );
        let obs = gpu.observe_gpu(&cap.identity, 1, boot_ns()).unwrap();
        assert_eq!(
            find_metric(&obs, "memory", "total").value,
            Some((12u64 << 30) as f64)
        );
        assert_eq!(
            find_metric(&obs, "memory", "used").value,
            Some((4u64 << 30) as f64)
        );
        let reserved = find_metric(&obs, "memory", "reserved");
        assert_eq!(
            (reserved.status, reserved.value),
            (SampleStatus::Unsupported, None)
        );

        env::set_var("ISG_MOCK_MEM_V1_BAD", "1");
        let bad_obs = gpu.observe_gpu(&cap.identity, 1, boot_ns()).unwrap();
        for m in ["total", "used", "reserved"] {
            let row = find_metric(&bad_obs, "memory", m);
            assert_eq!(
                (row.status, row.value),
                (SampleStatus::Unavailable, None),
                "memory/{m}"
            );
        }
        env::remove_var("ISG_MOCK_MEM_V1_BAD");
        return;
    }

    // Exercise all 7 FieldValue union variants + NaN/Inf/unknown/mutation rejections.
    env::set_var("ISG_MOCK_FIELD_TIME", "advance");
    for (field_mode, expected) in [
        ("fp", Some(12345.5)),
        ("ul", Some(45678.0)),
        ("ull", Some(987654.0)),
        ("ll", Some(-42.0)),
        ("si", Some(-7.0)),
        ("us", Some(321.0)),
        ("nan", None),
        ("inf", None),
        ("unknown_type", None),
        ("bad_id", None),
        ("bad_scope", None),
    ] {
        env::set_var("ISG_MOCK_FIELD_MODE", field_mode);
        let obs = gpu.observe_gpu(&cap.identity, 1, boot_ns()).unwrap();
        let row = find_metric(&obs, "gpu", "power_instant");
        if let Some(val) = expected {
            assert_eq!(
                (row.status, row.value),
                (SampleStatus::Ok, Some(val)),
                "field_mode={field_mode}"
            );
            assert_eq!(row.time_basis, TimeBasis::SourceSample);
        } else {
            assert_eq!(
                (row.status, row.value),
                (SampleStatus::Unavailable, None),
                "field_mode={field_mode}"
            );
        }
    }
    env::remove_var("ISG_MOCK_FIELD_MODE");

    // Seed a valid field timestamp, then verify zero/negative/backwards/future -> UnknownTime.
    let valid_obs = gpu.observe_gpu(&cap.identity, 1, boot_ns()).unwrap();
    let seeded = find_metric(&valid_obs, "gpu", "power_instant");
    assert_eq!((seeded.status, seeded.value), (SampleStatus::Ok, Some(0.0)));
    for bad_time in ["zero", "negative", "backwards", "future"] {
        env::set_var("ISG_MOCK_FIELD_TIME", bad_time);
        let obs = gpu.observe_gpu(&cap.identity, 1, boot_ns()).unwrap();
        let row = find_metric(&obs, "gpu", "power_instant");
        assert_eq!(
            (
                row.status,
                row.time_basis,
                row.value,
                row.collected_at_mono_ns
            ),
            (SampleStatus::UnknownTime, TimeBasis::Unknown, None, None),
            "field_time={bad_time}"
        );
    }
    env::set_var("ISG_MOCK_FIELD_TIME", "advance");
    let recovered = gpu.observe_gpu(&cap.identity, 1, boot_ns()).unwrap();
    assert_eq!(
        find_metric(&recovered, "gpu", "power_instant").status,
        SampleStatus::Ok
    );
    env::remove_var("ISG_MOCK_FIELD_TIME");

    // Exercise 0 vs N/A, >100% utilization, P16, overflow, invalid BAR1/power, and all 9 clock reasons.
    env::set_var("ISG_MOCK_CLOCK_ZERO", "1");
    env::set_var("ISG_MOCK_VIDEO_CLOCK_UNSUPPORTED", "1");
    env::set_var("ISG_MOCK_ACOUSTIC_UNSUPPORTED", "1");
    env::set_var("ISG_MOCK_PSTATE", "16");
    env::set_var("ISG_MOCK_ENCODER_UTIL", "101");
    env::set_var("ISG_MOCK_DECODER_UTIL", "105");
    env::set_var("ISG_MOCK_FAN0_SPEED", "0");
    env::set_var("ISG_MOCK_POWER_BOUNDS_BAD", "1");
    env::set_var("ISG_MOCK_ENERGY_OVERFLOW", "1");
    env::set_var("ISG_MOCK_BAR1_BAD", "1");
    env::set_var("ISG_MOCK_SUPPORTED_REASONS", "0x1ff");
    env::set_var("ISG_MOCK_CURRENT_REASONS", "0x1ff");

    let obs = gpu.observe_gpu(&cap.identity, 1, boot_ns()).unwrap();
    assert_eq!(
        (
            find_metric(&obs, "graphics", "clock").status,
            find_metric(&obs, "graphics", "clock").value
        ),
        (SampleStatus::Ok, Some(0.0))
    );
    assert_eq!(
        (
            find_metric(&obs, "sm", "clock").status,
            find_metric(&obs, "sm", "clock").value
        ),
        (SampleStatus::Ok, Some(0.0))
    );
    assert_eq!(
        find_metric(&obs, "video", "clock").status,
        SampleStatus::Unsupported
    );
    for m in [
        "acoustic_min_temperature_threshold",
        "acoustic_current_temperature_threshold",
        "acoustic_max_temperature_threshold",
    ] {
        assert_eq!(
            find_metric(&obs, "gpu", m).status,
            SampleStatus::Unsupported,
            "{m}"
        );
    }
    assert_eq!(
        find_metric(&obs, "gpu", "pstate").status,
        SampleStatus::Unavailable
    );
    assert_eq!(
        find_metric(&obs, "encoder", "utilization").status,
        SampleStatus::Unavailable
    );
    assert_eq!(
        find_metric(&obs, "encoder", "sampling_period").value,
        Some(166667.0)
    );
    assert_eq!(
        find_metric(&obs, "decoder", "utilization").status,
        SampleStatus::Unavailable
    );
    assert_eq!(
        (
            find_metric(&obs, "fan0", "driver_speed").status,
            find_metric(&obs, "fan0", "driver_speed").value
        ),
        (SampleStatus::Ok, Some(0.0))
    );
    assert_eq!(
        find_metric(&obs, "gpu", "power_limit_min").status,
        SampleStatus::Unavailable
    );
    assert_eq!(
        find_metric(&obs, "gpu", "power_limit_max").status,
        SampleStatus::Unavailable
    );
    assert_eq!(
        find_metric(&obs, "gpu", "total_energy_consumption").status,
        SampleStatus::Unavailable
    );
    for m in ["bar1_total", "bar1_used", "bar1_free"] {
        assert_eq!(
            find_metric(&obs, "memory", m).status,
            SampleStatus::Unavailable,
            "{m}"
        );
    }
    assert_eq!(
        find_metric(&obs, "gpu", "thermal_limit_active").value,
        Some(1.0)
    );
    let all_reasons = [
        "clock_reason_gpu_idle",
        "clock_reason_applications_clocks_setting",
        "clock_reason_software_power_cap",
        "clock_reason_hardware_slowdown",
        "clock_reason_sync_boost",
        "clock_reason_software_thermal_slowdown",
        "clock_reason_hardware_thermal_slowdown",
        "clock_reason_hardware_power_brake",
        "clock_reason_display_clock_setting",
    ];
    for m in all_reasons {
        let row = find_metric(&obs, "gpu", m);
        assert_eq!(
            (row.status, row.value),
            (SampleStatus::Ok, Some(1.0)),
            "{m}"
        );
    }

    // Fan speed >100% is valid per NVML noise-tolerance spec; unsupported reason mask gates all 9 reasons.
    env::set_var("ISG_MOCK_FAN0_SPEED", "105");
    env::set_var("ISG_MOCK_SUPPORTED_REASONS", "0x0");
    let obs2 = gpu.observe_gpu(&cap.identity, 1, boot_ns()).unwrap();
    assert_eq!(
        find_metric(&obs2, "fan0", "driver_speed").value,
        Some(105.0)
    );
    for m in all_reasons {
        let row = find_metric(&obs2, "gpu", m);
        assert_eq!(
            (row.status, row.value),
            (SampleStatus::Unsupported, None),
            "{m}"
        );
    }

    // Unsupported VBIOS query records diagnostic without fabricating vbios.version.
    env::set_var("ISG_MOCK_VBIOS_UNSUPPORTED", "1");
    let refreshed = gpu.devices().unwrap().remove(0);
    assert!(!refreshed.capabilities.contains_key("vbios.version"));
    assert!(refreshed.capabilities["vbios.read"].contains("NVML_ERROR_NOT_SUPPORTED"));
}

#[test]
fn public_nvml_field_values_clock_reasons_and_validation() {
    if let Ok(mode) = env::var("ISG_PUBLIC_ABI_VALIDATION_FIXTURE") {
        validation_fixture(&mode);
        return;
    }
    let sources = tempfile::tempdir().unwrap();
    let source = sources.path().join("public_nvml.c");
    fs::write(&source, include_bytes!("fixtures/public_nvml.c")).unwrap();
    let cases: &[(&str, &[&str])] = &[("fields", &[]), ("mem-v1", &["-DHIDE_MEMORY_V2=1"])];
    for (mode, defs) in cases {
        let root = tempfile::tempdir().unwrap();
        let so = root.path().join("libnvidia-ml.so.1");
        compile_fixture_with(&source, &so, 570, 0, defs);
        let mut cmd = Command::new(env::current_exe().unwrap());
        cmd.args([
            "--exact",
            "public_nvml_field_values_clock_reasons_and_validation",
            "--nocapture",
        ])
        .env("LD_LIBRARY_PATH", root.path())
        .env("ISG_PUBLIC_ABI_VALIDATION_FIXTURE", mode)
        .env_remove("ISG_PUBLIC_ABI_FIXTURE")
        .env_remove("ISG_PUBLIC_ABI_QUANTIZED_FIXTURE")
        .env_remove("ISG_PUBLIC_ABI_MULTI_FIXTURE")
        .env_remove("ISG_PUBLIC_ABI_NEAREST_FIXTURE")
        .env_remove("ISG_FIXTURE_READ_ONLY");
        clear_fixture_env(&mut cmd);
        let child = cmd.output().unwrap();
        assert!(
            child.status.success(),
            "validation mode {mode}: {} {}",
            String::from_utf8_lossy(&child.stdout),
            String::from_utf8_lossy(&child.stderr)
        );
    }
}

fn quantized_nearest_fixture(branch: u32) {
    let mut gpu = RealGpu::open().unwrap();
    let cap = gpu.devices().unwrap().remove(0);
    let bdf = cap.identity.bdf.clone();
    let pstate = if branch == 535 {
        LEGACY_GLOBAL_PSTATE
    } else {
        0
    };
    let gfx = |mhz| Setting::ClockOffset {
        domain: ClockDomain::Graphics,
        pstate,
        mhz,
    };
    let mem = |mhz| Setting::ClockOffset {
        domain: ClockDomain::Memory,
        pstate,
        mhz,
    };

    // 1. Positive nearest-quantization: +1 -> 0, +7 -> 0, +8 -> +15, +15 -> +15.
    for (requested, quantized) in [(1, 0), (7, 0), (8, 15)] {
        gpu.write(&bdf, &gfx(requested)).unwrap();
        assert_eq!(gpu.read(&bdf, &gfx(0).field()).unwrap(), gfx(quantized));
        gpu.write(&bdf, &gfx(0)).unwrap();
        assert_eq!(gpu.read(&bdf, &gfx(0).field()).unwrap(), gfx(0));
    }

    for (tx_id, requested, expected_required) in [
        ("nearest-pos-1", 1, 0),
        ("nearest-pos-7", 7, 0),
        ("nearest-pos-8", 8, 1),
    ] {
        let report = apply_transaction(
            &mut gpu,
            &ApplyParams {
                device: bdf.clone(),
                settings: vec![gfx(requested)],
                transaction: tx_id.into(),
                timeout_s: 30,
            },
        )
        .unwrap();
        assert_eq!(report.outcome, ApplyOutcome::Restored, "{tx_id}");
        assert_eq!(
            (report.restored, report.required),
            (expected_required, expected_required),
            "{tx_id}"
        );
        assert_eq!(gpu.read(&bdf, &gfx(0).field()).unwrap(), gfx(0));
    }

    let aligned_pos = apply_transaction(
        &mut gpu,
        &ApplyParams {
            device: bdf.clone(),
            settings: vec![gfx(15)],
            transaction: "nearest-pos-15".into(),
            timeout_s: 30,
        },
    )
    .unwrap();
    assert_eq!(aligned_pos.outcome, ApplyOutcome::Applied);
    assert_eq!(gpu.read(&bdf, &gfx(0).field()).unwrap(), gfx(15));
    assert_eq!(
        apply_transaction(
            &mut gpu,
            &ApplyParams {
                device: bdf.clone(),
                settings: vec![gfx(0)],
                transaction: "nearest-pos-reset".into(),
                timeout_s: 30,
            },
        )
        .unwrap()
        .outcome,
        ApplyOutcome::Applied
    );

    // 2. Memory domain nearest quantization + aligned apply/reset.
    let mem_quant = apply_transaction(
        &mut gpu,
        &ApplyParams {
            device: bdf.clone(),
            settings: vec![mem(8)],
            transaction: "nearest-mem-8".into(),
            timeout_s: 30,
        },
    )
    .unwrap();
    assert_eq!(mem_quant.outcome, ApplyOutcome::Restored);
    assert_eq!((mem_quant.restored, mem_quant.required), (1, 1));
    assert_eq!(gpu.read(&bdf, &mem(0).field()).unwrap(), mem(0));

    let mem_aligned = apply_transaction(
        &mut gpu,
        &ApplyParams {
            device: bdf.clone(),
            settings: vec![mem(15)],
            transaction: "nearest-mem-15".into(),
            timeout_s: 30,
        },
    )
    .unwrap();
    assert_eq!(mem_aligned.outcome, ApplyOutcome::Applied);
    assert_eq!(gpu.read(&bdf, &mem(0).field()).unwrap(), mem(15));
    assert_eq!(
        apply_transaction(
            &mut gpu,
            &ApplyParams {
                device: bdf.clone(),
                settings: vec![mem(0)],
                transaction: "nearest-mem-reset".into(),
                timeout_s: 30,
            },
        )
        .unwrap()
        .outcome,
        ApplyOutcome::Applied
    );

    // 3. Nearest quantization lo/hi clamp (step 30: +196 -> 210 clamped to +200; -196 -> -210 clamped to -200).
    env::set_var("ISG_FIXTURE_CLOCK_STEP_MHZ", "30");
    for (requested, clamped, tx_id) in [
        (196, 200, "nearest-clamp-hi"),
        (-196, -200, "nearest-clamp-lo"),
    ] {
        gpu.write(&bdf, &gfx(requested)).unwrap();
        assert_eq!(gpu.read(&bdf, &gfx(0).field()).unwrap(), gfx(clamped));
        gpu.write(&bdf, &gfx(0)).unwrap();
        let report = apply_transaction(
            &mut gpu,
            &ApplyParams {
                device: bdf.clone(),
                settings: vec![gfx(requested)],
                transaction: tx_id.into(),
                timeout_s: 30,
            },
        )
        .unwrap();
        assert_eq!(report.outcome, ApplyOutcome::Restored, "{tx_id}");
        assert_eq!((report.restored, report.required), (1, 1), "{tx_id}");
        assert_eq!(gpu.read(&bdf, &gfx(0).field()).unwrap(), gfx(0));
    }
    env::set_var("ISG_FIXTURE_CLOCK_STEP_MHZ", "15");

    // 4. Power nearest rounding (step 5000: 237500 -> 240000, 237499 -> 235000).
    let p_up = apply_transaction(
        &mut gpu,
        &ApplyParams {
            device: bdf.clone(),
            settings: vec![Setting::PowerLimit { mw: 237_500 }],
            transaction: "nearest-power-up".into(),
            timeout_s: 30,
        },
    )
    .unwrap();
    assert_eq!(p_up.outcome, ApplyOutcome::Restored);
    assert_eq!((p_up.restored, p_up.required), (0, 0));

    let p_down = apply_transaction(
        &mut gpu,
        &ApplyParams {
            device: bdf.clone(),
            settings: vec![Setting::PowerLimit { mw: 237_499 }],
            transaction: "nearest-power-down".into(),
            timeout_s: 30,
        },
    )
    .unwrap();
    assert_eq!(p_down.outcome, ApplyOutcome::Restored);
    assert_eq!((p_down.restored, p_down.required), (1, 1));
    assert_eq!(
        gpu.read(&bdf, &Field::PowerLimit).unwrap(),
        Setting::PowerLimit { mw: 240_000 }
    );

    // 5. Two-step aligned power + quantized clock joint rollback restores both steps cleanly.
    let joint = apply_transaction(
        &mut gpu,
        &ApplyParams {
            device: bdf.clone(),
            settings: vec![Setting::PowerLimit { mw: 235_000 }, gfx(8)],
            transaction: "nearest-joint-rollback".into(),
            timeout_s: 30,
        },
    )
    .unwrap();
    assert_eq!(joint.outcome, ApplyOutcome::Restored);
    assert_eq!((joint.restored, joint.required), (2, 2));
    assert_eq!(
        gpu.read(&bdf, &Field::PowerLimit).unwrap(),
        Setting::PowerLimit { mw: 240_000 }
    );
    assert_eq!(gpu.read(&bdf, &gfx(0).field()).unwrap(), gfx(0));

    // 6. EXTERNAL_AFTER_READS=0 injects external value on immediate post-write readback.
    env::set_var("ISG_FIXTURE_EXTERNAL_CLOCK_MHZ", "-30");
    env::set_var("ISG_FIXTURE_EXTERNAL_AFTER_READS", "0");
    let ext0_in_range = apply_transaction(
        &mut gpu,
        &ApplyParams {
            device: bdf.clone(),
            settings: vec![gfx(8)],
            transaction: "nearest-ext0-in-range".into(),
            timeout_s: 30,
        },
    )
    .unwrap();
    assert_eq!(ext0_in_range.outcome, ApplyOutcome::Partial);
    assert_eq!((ext0_in_range.restored, ext0_in_range.required), (0, 1));
    assert_eq!(gpu.read(&bdf, &gfx(0).field()).unwrap(), gfx(-30));
    env::remove_var("ISG_FIXTURE_EXTERNAL_CLOCK_MHZ");
    env::remove_var("ISG_FIXTURE_EXTERNAL_AFTER_READS");

    gpu.write(&bdf, &gfx(0)).unwrap();
    assert_eq!(gpu.read(&bdf, &gfx(0).field()).unwrap(), gfx(0));

    env::set_var("ISG_FIXTURE_EXTERNAL_CLOCK_MHZ", "250");
    env::set_var("ISG_FIXTURE_EXTERNAL_AFTER_READS", "0");
    let ext0_oob = apply_transaction(
        &mut gpu,
        &ApplyParams {
            device: bdf.clone(),
            settings: vec![gfx(8)],
            transaction: "nearest-ext0-oob".into(),
            timeout_s: 30,
        },
    )
    .unwrap();
    assert_eq!(ext0_oob.outcome, ApplyOutcome::Unknown);
    assert_eq!((ext0_oob.restored, ext0_oob.required), (0, 0));
    env::remove_var("ISG_FIXTURE_EXTERNAL_CLOCK_MHZ");
    env::remove_var("ISG_FIXTURE_EXTERNAL_AFTER_READS");
}

#[test]
fn public_nvml_quantized_nearest_and_edge_cases() {
    if let Ok(branch) = env::var("ISG_PUBLIC_ABI_NEAREST_FIXTURE") {
        quantized_nearest_fixture(branch.parse().unwrap());
        return;
    }
    let sources = tempfile::tempdir().unwrap();
    let source = sources.path().join("public_nvml.c");
    fs::write(&source, include_bytes!("fixtures/public_nvml.c")).unwrap();
    for branch in [535, 570, 620] {
        let root = tempfile::tempdir().unwrap();
        let so = root.path().join("libnvidia-ml.so.1");
        compile_fixture(&source, &so, branch, 0);
        let mut cmd = Command::new(env::current_exe().unwrap());
        cmd.args([
            "--exact",
            "public_nvml_quantized_nearest_and_edge_cases",
            "--nocapture",
        ])
        .env("LD_LIBRARY_PATH", root.path())
        .env("ISG_PUBLIC_ABI_NEAREST_FIXTURE", branch.to_string())
        .env_remove("ISG_PUBLIC_ABI_FIXTURE")
        .env_remove("ISG_PUBLIC_ABI_QUANTIZED_FIXTURE")
        .env_remove("ISG_PUBLIC_ABI_MULTI_FIXTURE")
        .env_remove("ISG_PUBLIC_ABI_VALIDATION_FIXTURE")
        .env_remove("ISG_FIXTURE_READ_ONLY");
        clear_fixture_env(&mut cmd);
        cmd.env("ISG_FIXTURE_CLOCK_STEP_MHZ", "15")
            .env("ISG_FIXTURE_POWER_STEP_MW", "5000")
            .env("ISG_FIXTURE_QUANTIZE_MODE", "nearest")
            .env("ISG_FIXTURE_ENFORCED_POWER_MW", "240000");
        let child = cmd.output().unwrap();
        assert!(
            child.status.success(),
            "nearest quantized synthetic branch {branch}: {} {}",
            String::from_utf8_lossy(&child.stdout),
            String::from_utf8_lossy(&child.stderr)
        );
    }
}
