#![cfg(target_os = "linux")]

use isg_nvml_hal::{
    apply_transaction, guard_power_restore, GpuBackend, RealGpu, DEFAULT_VF_CACHE_MS,
    LEGACY_GLOBAL_PSTATE,
};
use isg_protocol::*;
use std::{env, fs, process::Command};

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
        if branch == 570 {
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
        if branch == 570 {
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
        ("memory", "memory_temperature", "C", PermissionDenied, None),
        ("gpu", "power_instant", "mW", Measured, Some(0.0)),
        ("gpu", "power_average_1s", "mW", Unsupported, None),
        (
            "gpu",
            "clock_reason_gpu_idle",
            "bool",
            Measured,
            Some(f64::from(branch != 535)),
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
            "clock_reason_hardware_power_brake",
            "bool",
            Unsupported,
            None,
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
        metric("ecc", "corrected_aggregate").value,
        (branch == 570).then_some(57.0)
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
    assert!(watchdog
        .iter()
        .all(|r| r.key.channel_id != "ecc" && !r.key.metric.ends_with("_gb_s")));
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
    for (branch, readonly) in [(535, 0), (570, 0), (570, 1), (620, 0)] {
        let root = tempfile::tempdir().unwrap();
        let so = root.path().join("libnvidia-ml.so.1");
        let compile = Command::new("cc")
            .args(["-std=c11", "-shared", "-fPIC", "-O0"])
            .arg(format!("-DBRANCH={branch}"))
            .arg(format!("-DHIDE_MODERN_SETTER={readonly}"))
            .arg(&source)
            .arg("-o")
            .arg(&so)
            .output()
            .unwrap();
        assert!(
            compile.status.success(),
            "{}",
            String::from_utf8_lossy(&compile.stderr)
        );
        let child = Command::new(env::current_exe().unwrap())
            .args(["--exact", "public_nvml_abi", "--nocapture"])
            .env("LD_LIBRARY_PATH", root.path())
            .env_remove("ISG_FIXTURE_REPLACED")
            .env_remove("ISG_FIXTURE_LOST")
            .env_remove("ISG_FIXTURE_P0_GET_DENIED")
            .env_remove("ISG_FIXTURE_P0_SET_DENIED")
            .env("ISG_PUBLIC_ABI_FIXTURE", branch.to_string())
            .env("ISG_FIXTURE_READ_ONLY", readonly.to_string())
            .output()
            .unwrap();
        assert!(
            child.status.success(),
            "synthetic branch {branch}: {} {}",
            String::from_utf8_lossy(&child.stdout),
            String::from_utf8_lossy(&child.stderr)
        );
    }
}
