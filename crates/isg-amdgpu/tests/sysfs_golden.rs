#![cfg(target_os = "linux")]

use isg_amdgpu::AmdObserver;
use isg_protocol::{GpuObservation, GpuVendor, Reading, SampleStatus, TimeBasis};
use std::fs;
use std::io::ErrorKind;
use std::os::unix::fs::{symlink, PermissionsExt};
use std::path::{Path, PathBuf};
use tempfile::tempdir;

const FIRST: &str = "0000:00:01.0";
const SECOND: &str = "0001:00:01.0";
const BUS_EPOCH: u64 = 17;
const NOW: u64 = 8_000_000_000;

struct Card {
    device: PathBuf,
    hwmon: PathBuf,
}

fn add_card(root: &Path, bdf: &str, monitor: &str) -> Card {
    let pci_devices = root.join("bus/pci/devices");
    let driver = root.join("bus/pci/drivers/amdgpu");
    let class_hwmon = root.join("class/hwmon");
    let (root_bus, _) = bdf.rsplit_once(':').unwrap();
    let device = root
        .join("devices")
        .join(format!("pci{root_bus}"))
        .join(bdf);
    let hwmon = device.join("hwmon").join(monitor);
    for directory in [&pci_devices, &driver, &class_hwmon, &hwmon] {
        fs::create_dir_all(directory).unwrap();
    }
    symlink(&device, pci_devices.join(bdf)).unwrap();
    symlink(&driver, device.join("driver")).unwrap();
    symlink(&device, hwmon.join("device")).unwrap();
    symlink(&hwmon, class_hwmon.join(monitor)).unwrap();
    fs::write(device.join("vendor"), "0x1002\n").unwrap();
    fs::write(device.join("device"), "0x744c\n").unwrap();
    fs::write(device.join("class"), "0x030000\n").unwrap();
    fs::write(hwmon.join("name"), "amdgpu\n").unwrap();
    Card { device, hwmon }
}

fn observe(observer: &mut AmdObserver, bdf: &str, now: u64) -> GpuObservation {
    let binding = observer
        .enumerate()
        .unwrap()
        .into_iter()
        .find(|binding| binding.bdf.as_str() == bdf)
        .expect("fixture card must enumerate");
    assert_eq!(binding.vendor, GpuVendor::Amd);
    let observation = observer.observe(&binding, BUS_EPOCH, now).unwrap();
    assert_eq!(observation.provider, "amdgpu-sysfs");
    assert_eq!(observation.binding, binding);
    for reading in &observation.readings {
        assert_eq!(reading.key.provider, observation.provider);
        assert_eq!(reading.key.device_id, bdf);
        assert_eq!(reading.bus_epoch, BUS_EPOCH);
        assert_eq!(reading.provider_epoch, binding.generation.to_string());
    }
    observation
}

fn reading<'a>(observation: &'a GpuObservation, metric: &str) -> &'a Reading {
    let mut matches = observation
        .readings
        .iter()
        .filter(|r| r.key.metric == metric);
    let result = matches.next().unwrap_or_else(|| panic!("missing {metric}"));
    assert!(matches.next().is_none(), "duplicate {metric}");
    result
}

fn assert_value(observation: &GpuObservation, metric: &str, source: &str, unit: &str, value: f64) {
    let r = reading(observation, metric);
    assert_eq!(r.key.channel_id, source, "{metric}");
    assert_eq!(r.key.unit, unit, "{metric}");
    assert_eq!(r.status, SampleStatus::Ok, "{metric}");
    assert_eq!(r.value, Some(value), "{metric}");
    assert_eq!(r.time_basis, TimeBasis::DirectRead, "{metric}");
    assert_eq!(r.collected_at_mono_ns, Some(NOW), "{metric}");
    assert!(r.sample_seq.is_some(), "{metric}");
    assert!(r.ttl_ns > 0, "{metric}");
}

fn assert_missing(observation: &GpuObservation, metric: &str, status: SampleStatus) {
    let r = reading(observation, metric);
    assert_eq!(r.status, status, "{metric}");
    assert_eq!(r.value, None, "{metric}");
    assert_eq!(r.collected_at_mono_ns, None, "{metric}");
    assert_eq!(r.sample_seq, None, "{metric}");
}

#[test]
fn hwmon_converts_native_units_and_uses_temperature_labels() {
    let root = tempdir().unwrap();
    let card = add_card(root.path(), FIRST, "hwmon9");
    for (attr, text) in [
        ("freq1_input", "2350500000\n"),
        ("power1_input", "253125000\n"),
        ("fan1_input", "0\n"),
        ("temp1_label", "junction\n"),
        ("temp1_input", "62500\n"),
        ("temp2_label", "mem\n"),
        ("temp2_input", "0\n"),
        ("temp4_label", "edge\n"),
        ("temp4_input", "-1250\n"),
    ] {
        fs::write(card.hwmon.join(attr), text).unwrap();
    }
    let batch = observe(&mut AmdObserver::with_root(root.path()), FIRST, NOW);
    for (metric, attr, unit, value) in [
        ("graphics_clock", "freq1_input", "MHz", 2350.5),
        ("power_instant", "power1_input", "W", 253.125),
        ("fan_speed", "fan1_input", "RPM", 0.0),
        ("gpu_temperature", "temp4_input", "C", -1.25),
        ("hotspot_temperature", "temp1_input", "C", 62.5),
        ("memory_temperature", "temp2_input", "C", 0.0),
    ] {
        assert_value(&batch, metric, &format!("hwmon/hwmon9/{attr}"), unit, value);
    }
}

#[test]
fn missing_and_malformed_sources_clear_time_and_sequence() {
    let root = tempdir().unwrap();
    let card = add_card(root.path(), FIRST, "hwmon3");
    let mut observer = AmdObserver::with_root(root.path());
    fs::write(card.device.join("gpu_busy_percent"), "45\n").unwrap();
    fs::write(card.hwmon.join("freq2_input"), "1500000000\n").unwrap();
    let before = observe(&mut observer, FIRST, NOW);
    assert_value(&before, "gpu_utilization", "gpu_busy_percent", "%", 45.0);
    assert_value(
        &before,
        "memory_clock",
        "hwmon/hwmon3/freq2_input",
        "MHz",
        1500.0,
    );

    fs::remove_file(card.hwmon.join("freq2_input")).unwrap();
    fs::write(card.device.join("gpu_busy_percent"), "broken\n").unwrap();
    fs::write(card.hwmon.join("temp6_input"), "45000\n").unwrap();
    let after = observe(&mut observer, FIRST, NOW + 1);
    assert_missing(&after, "memory_clock", SampleStatus::Unsupported);
    assert_missing(&after, "gpu_utilization", SampleStatus::Unavailable);
    assert_missing(&after, "gpu_temperature", SampleStatus::Unsupported);
}

#[test]
fn unknown_gpu_metrics_revision_preserves_header_and_leaves_payload_unavailable() {
    let root = tempdir().unwrap();
    let card = add_card(root.path(), FIRST, "hwmon10");
    let path = card.device.join("gpu_metrics");
    fs::write(&path, [8, 0, 250, 197, 0xff, 0, 0x78, 0x56]).unwrap();
    let mut observer = AmdObserver::with_root(root.path());
    let batch = observe(&mut observer, FIRST, NOW);
    assert_value(
        &batch,
        "gpu_metrics_format_revision",
        "gpu_metrics",
        "revision",
        250.0,
    );
    assert_value(
        &batch,
        "gpu_metrics_content_revision",
        "gpu_metrics",
        "revision",
        197.0,
    );
    assert_missing(&batch, "gpu_metrics_payload", SampleStatus::Unsupported);
    assert_missing(&batch, "graphics_clock", SampleStatus::Unsupported);

    fs::write(path, [8, 0, 250, 197]).unwrap();
    let truncated = observe(&mut observer, FIRST, NOW + 1);
    for metric in [
        "gpu_metrics_format_revision",
        "gpu_metrics_content_revision",
        "gpu_metrics_payload",
    ] {
        assert_missing(&truncated, metric, SampleStatus::Unavailable);
    }
}

#[test]
fn each_pci_domain_uses_only_its_own_hwmon() {
    let root = tempdir().unwrap();
    let first = add_card(root.path(), FIRST, "hwmon15");
    let second = add_card(root.path(), SECOND, "hwmon2");
    fs::write(first.hwmon.join("freq1_input"), "1250000000\n").unwrap();
    fs::write(second.hwmon.join("freq1_input"), "2500000000\n").unwrap();
    fs::write(second.hwmon.join("power1_input"), "32000000\n").unwrap();

    // A monitor nested under the first BDF still belongs to the device its owner link names.
    let foreign = first.device.join("hwmon/hwmon1");
    fs::create_dir(&foreign).unwrap();
    fs::write(foreign.join("name"), "amdgpu\n").unwrap();
    fs::write(foreign.join("power1_input"), "99000000\n").unwrap();
    symlink(&second.device, foreign.join("device")).unwrap();

    let mut observer = AmdObserver::with_root(root.path());
    let a = observe(&mut observer, FIRST, NOW);
    let b = observe(&mut observer, SECOND, NOW);
    assert_value(
        &a,
        "graphics_clock",
        "hwmon/hwmon15/freq1_input",
        "MHz",
        1250.0,
    );
    assert_missing(&a, "power_instant", SampleStatus::Unsupported);
    assert_value(
        &b,
        "graphics_clock",
        "hwmon/hwmon2/freq1_input",
        "MHz",
        2500.0,
    );
    assert_value(&b, "power_instant", "hwmon/hwmon2/power1_input", "W", 32.0);
}

#[test]
fn denied_attribute_has_no_value_or_timestamp_when_dac_is_enforced() {
    let root = tempdir().unwrap();
    let card = add_card(root.path(), FIRST, "hwmon6");
    let path = card.hwmon.join("power1_input");
    fs::write(&path, "253125000\n").unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o000)).unwrap();
    match fs::File::open(&path) {
        Err(e) => assert_eq!(e.kind(), ErrorKind::PermissionDenied),
        Ok(_) => {
            eprintln!(
                "runner can read mode 000 files; permission denial requires an unprivileged runner"
            );
            return;
        }
    }
    fs::write(card.device.join("gpu_busy_percent"), "0\n").unwrap();
    let batch = observe(&mut AmdObserver::with_root(root.path()), FIRST, NOW);
    assert_missing(&batch, "power_instant", SampleStatus::PermissionDenied);
    assert_value(&batch, "gpu_utilization", "gpu_busy_percent", "%", 0.0);
}
