#![cfg(target_os = "linux")]

use isg_amdgpu::AmdObserver;
use isg_protocol::{ErrorKind, GpuBinding, GpuObservation, SampleStatus};
use std::fs;
use std::os::unix::fs::symlink;
use std::path::{Path, PathBuf};
use tempfile::{tempdir, TempDir};

const BDF: &str = "0000:03:00.0";
const NOW: u64 = 73_000_000;

struct Fixture {
    root: TempDir,
    device: PathBuf,
    driver: PathBuf,
}

fn install_card(device: &Path, driver: &Path) {
    fs::create_dir_all(device).unwrap();
    for (attr, contents) in [
        ("vendor", "0x1002"),
        ("device", "0x744c"),
        ("class", "0x030000"),
    ] {
        fs::write(device.join(attr), contents).unwrap();
    }
    symlink(driver, device.join("driver")).unwrap();
}

impl Fixture {
    fn new() -> Self {
        let root = tempdir().unwrap();
        let device = root.path().join("devices/pci0000:03").join(BDF);
        let driver = root.path().join("bus/pci/drivers/amdgpu");
        let pci = root.path().join("bus/pci/devices");
        fs::create_dir_all(&driver).unwrap();
        fs::create_dir_all(&pci).unwrap();
        install_card(&device, &driver);
        symlink(&device, pci.join(BDF)).unwrap();
        Self {
            root,
            device,
            driver,
        }
    }

    fn observer(&self) -> AmdObserver {
        AmdObserver::with_root(self.root.path())
    }
}

fn binding(observer: &mut AmdObserver) -> GpuBinding {
    let [card]: [GpuBinding; 1] = observer.enumerate().unwrap().try_into().unwrap();
    assert_eq!(card.bdf.as_str(), BDF);
    card
}

fn assert_replaced(observer: &mut AmdObserver, previous: &GpuBinding) -> GpuBinding {
    // Exercise the control-plane check before enumeration can refresh its inventory.
    assert_eq!(
        observer.verify_binding(previous).unwrap_err().kind,
        ErrorKind::Stale
    );
    assert_eq!(
        observer.observe(previous, 1, NOW).unwrap_err().kind,
        ErrorKind::Stale
    );
    let current = binding(observer);
    assert_eq!(current.bdf, previous.bdf);
    assert_ne!(current.generation, previous.generation);
    observer.verify_binding(&current).unwrap();
    current
}

#[test]
fn unbound_amd_function_disappears_and_rebinding_invalidates_the_old_token() {
    let fixture = Fixture::new();
    let mut observer = fixture.observer();
    let original = binding(&mut observer);
    observer.verify_binding(&original).unwrap();
    assert_eq!(binding(&mut observer), original);

    let driver_link = fixture.device.join("driver");
    fs::remove_file(&driver_link).unwrap();
    assert_eq!(
        observer.verify_binding(&original).unwrap_err().kind,
        ErrorKind::DeviceLost
    );
    assert!(observer.enumerate().unwrap().is_empty());
    symlink(&fixture.driver, driver_link).unwrap();
    assert_replaced(&mut observer, &original);
}

#[test]
fn replacing_the_driver_link_to_the_same_target_between_polls_invalidates_the_binding() {
    let fixture = Fixture::new();
    let mut observer = fixture.observer();
    let original = binding(&mut observer);
    let new_link = fixture.device.join("next-driver");
    symlink(&fixture.driver, &new_link).unwrap();
    fs::rename(new_link, fixture.device.join("driver")).unwrap();
    assert_replaced(&mut observer, &original);
}

#[test]
fn same_model_replacing_card_at_same_pci_path_gets_a_new_generation() {
    let fixture = Fixture::new();
    let mut observer = fixture.observer();
    fs::write(fixture.device.join("gpu_busy_percent"), "25").unwrap();
    let original = binding(&mut observer);
    let initial = observer.observe(&original, 1, NOW).unwrap();
    assert_reading(
        &initial,
        "gpu_utilization",
        "gpu_busy_percent",
        "%",
        Ok(25.0),
    );

    fs::rename(&fixture.device, fixture.root.path().join("removed-card")).unwrap();
    install_card(&fixture.device, &fixture.driver);
    fs::write(fixture.device.join("gpu_busy_percent"), "84").unwrap();
    let current = assert_replaced(&mut observer, &original);
    let replaced = observer.observe(&current, 1, NOW).unwrap();
    assert_reading(
        &replaced,
        "gpu_utilization",
        "gpu_busy_percent",
        "%",
        Ok(84.0),
    );
}

#[test]
fn fresh_observer_rejects_binding_from_a_previous_instance() {
    let fixture = Fixture::new();
    let original = binding(&mut fixture.observer());
    assert_replaced(&mut fixture.observer(), &original);
}

fn assert_reading(
    observation: &GpuObservation,
    metric: &str,
    channel: &str,
    unit: &str,
    expected: Result<f64, SampleStatus>,
) {
    let mut matching = observation
        .readings
        .iter()
        .filter(|reading| reading.key.metric == metric);
    let reading = matching
        .next()
        .unwrap_or_else(|| panic!("missing {metric}"));
    assert!(matching.next().is_none(), "duplicate {metric}");
    assert_eq!(reading.key.channel_id, channel, "{metric}");
    assert_eq!(reading.key.unit, unit, "{metric}");
    assert_eq!(reading.key.device_id, BDF, "{metric}");
    assert_eq!(
        reading.provider_epoch,
        observation.binding.generation.to_string(),
        "{metric}"
    );
    assert_eq!(
        reading.status,
        expected.err().unwrap_or(SampleStatus::Ok),
        "{metric}"
    );
    assert_eq!(reading.value, expected.ok(), "{metric}");
    assert_eq!(
        reading.collected_at_mono_ns,
        expected.is_ok().then_some(NOW),
        "{metric}"
    );
    assert_eq!(reading.sample_seq.is_some(), expected.is_ok(), "{metric}");
}

#[test]
fn negotiated_pcie_link_and_maximum_pcie_link_use_their_own_sources() {
    let fixture = Fixture::new();
    for (attr, raw) in [
        ("current_link_speed", "2.5 GT/s PCIe\n"),
        ("max_link_speed", "16.0 GT/s PCIe\n"),
        ("current_link_width", "8\n"),
        ("max_link_width", "16\n"),
    ] {
        fs::write(fixture.device.join(attr), raw).unwrap();
    }
    let mut observer = fixture.observer();
    let card = binding(&mut observer);
    let before = observer.observe(&card, 1, NOW).unwrap();
    for (attr, unit, value) in [
        ("current_link_speed", "GT/s", 2.5),
        ("max_link_speed", "GT/s", 16.0),
        ("current_link_width", "lanes", 8.0),
        ("max_link_width", "lanes", 16.0),
    ] {
        assert_reading(&before, &format!("pcie_{attr}"), attr, unit, Ok(value));
    }

    fs::write(fixture.device.join("current_link_speed"), "Unknown speed\n").unwrap();
    fs::write(fixture.device.join("max_link_speed"), "16.0 GB/s PCIe\n").unwrap();
    fs::remove_file(fixture.device.join("current_link_width")).unwrap();
    let after = observer.observe(&card, 1, NOW).unwrap();
    for (attr, unit, expected) in [
        ("current_link_speed", "GT/s", Err(SampleStatus::Unavailable)),
        ("max_link_speed", "GT/s", Err(SampleStatus::Unavailable)),
        (
            "current_link_width",
            "lanes",
            Err(SampleStatus::Unsupported),
        ),
        ("max_link_width", "lanes", Ok(16.0)),
    ] {
        assert_reading(&after, &format!("pcie_{attr}"), attr, unit, expected);
    }
}

#[test]
fn hwmon_keeps_power_values_limits_and_fan_settings_on_separate_channels() {
    let fixture = Fixture::new();
    let hwmon = fixture.device.join("hwmon/hwmon7");
    fs::create_dir_all(&hwmon).unwrap();
    fs::write(hwmon.join("name"), "amdgpu\n").unwrap();
    symlink(&fixture.device, hwmon.join("device")).unwrap();
    let vectors = [
        ("power1_input", "power_instant", "112500000", "W", 112.5),
        ("power1_average", "power_average", "95250000", "W", 95.25),
        ("power1_cap", "power_limit", "125000000", "W", 125.0),
        ("power1_cap_min", "power_limit_min", "75500000", "W", 75.5),
        (
            "power1_cap_max",
            "power_limit_max",
            "180250000",
            "W",
            180.25,
        ),
        (
            "power1_cap_default",
            "power_limit_default",
            "130750000",
            "W",
            130.75,
        ),
        ("fan1_input", "fan_speed", "1280", "RPM", 1280.0),
        ("fan1_target", "fan_target", "1500", "RPM", 1500.0),
        ("pwm1_enable", "fan_pwm_mode", "2", "code", 2.0),
    ];
    for (attr, _, raw, _, _) in vectors {
        fs::write(hwmon.join(attr), raw).unwrap();
    }
    let mut observer = fixture.observer();
    let card = binding(&mut observer);
    let batch = observer.observe(&card, 1, NOW).unwrap();
    for (attr, metric, _, unit, expected) in vectors {
        assert_reading(
            &batch,
            metric,
            &format!("hwmon/hwmon7/{attr}"),
            unit,
            Ok(expected),
        );
    }
}
