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

#[test]
fn sysfs_tree_and_pci_filters_reject_symlinks_escapes_wrong_vendor_class_and_driver() {
    use isg_protocol::GpuVendor;
    use std::os::unix::fs::PermissionsExt;

    // 1. Missing root returns empty inventory; symlinked core sysfs subtrees fail with Io.
    let missing = tempdir().unwrap();
    let mut observer = AmdObserver::with_root(missing.path().join("absent"));
    assert!(observer.enumerate().unwrap().is_empty());

    for symlinked in ["bus/pci/devices", "devices", "bus/pci/drivers/amdgpu"] {
        let root = tempdir().unwrap();
        let target = root.path().join("real-target");
        fs::create_dir_all(&target).unwrap();
        fs::create_dir_all(root.path().join("bus/pci/devices")).unwrap();
        fs::create_dir_all(root.path().join("devices")).unwrap();
        fs::create_dir_all(root.path().join("bus/pci/drivers/amdgpu")).unwrap();
        let victim = root.path().join(symlinked);
        fs::remove_dir(&victim).unwrap();
        symlink(&target, &victim).unwrap();
        let mut obs = AmdObserver::with_root(root.path());
        assert_eq!(
            obs.enumerate().unwrap_err().kind,
            ErrorKind::Io,
            "symlinked {symlinked}"
        );
    }

    // 2. Unreadable sysfs root returns Permission when DAC is enforced.
    let denied = tempdir().unwrap();
    fs::create_dir_all(denied.path().join("bus/pci/devices")).unwrap();
    fs::create_dir_all(denied.path().join("devices")).unwrap();
    fs::create_dir_all(denied.path().join("bus/pci/drivers/amdgpu")).unwrap();
    let locked = denied.path().join("bus/pci/devices");
    fs::set_permissions(&locked, fs::Permissions::from_mode(0o000)).unwrap();
    let dac_enforced = fs::read_dir(&locked).is_err();
    if dac_enforced {
        let mut obs = AmdObserver::with_root(denied.path());
        assert_eq!(obs.enumerate().unwrap_err().kind, ErrorKind::Permission);
    }
    fs::set_permissions(&locked, fs::Permissions::from_mode(0o755)).unwrap();

    // 3. Partial-failure isolation + vendor/class/driver/escape/hex/unique_id filters.
    let fixture = Fixture::new();
    let pci = fixture.root.path().join("bus/pci/devices");
    let vfio = fixture.root.path().join("bus/pci/drivers/vfio-pci");
    fs::create_dir_all(&vfio).unwrap();

    // Escaping PCI symlink (outside <root>/devices).
    let outside = fixture.root.path().join("escaped/0000:04:00.0");
    install_card(&outside, &fixture.driver);
    symlink(&outside, pci.join("0000:04:00.0")).unwrap();

    // Mismatched basename symlink.
    let mismatch = fixture.root.path().join("devices/pci0000:05/0000:05:00.1");
    install_card(&mismatch, &fixture.driver);
    symlink(&mismatch, pci.join("0000:05:00.0")).unwrap();

    // Non-AMD vendor (NVIDIA 0x10de & Intel 0x8086).
    for (bdf, vendor) in [("0000:06:00.0", "0x10de"), ("0000:07:00.0", "0x8086")] {
        let dev = fixture.root.path().join("devices/pci0000:06").join(bdf);
        install_card(&dev, &fixture.driver);
        fs::write(dev.join("vendor"), vendor).unwrap();
        symlink(&dev, pci.join(bdf)).unwrap();
    }

    // Non-GPU PCI class (AMD HD Audio 0x040300) vs valid CDNA accelerator class (0x120000).
    let audio = fixture.root.path().join("devices/pci0000:08/0000:08:00.1");
    install_card(&audio, &fixture.driver);
    fs::write(audio.join("class"), "0x040300").unwrap();
    symlink(&audio, pci.join("0000:08:00.1")).unwrap();

    let cdna = fixture.root.path().join("devices/pci0000:09/0000:09:00.0");
    install_card(&cdna, &fixture.driver);
    fs::write(cdna.join("class"), "0x120000").unwrap();
    symlink(&cdna, pci.join("0000:09:00.0")).unwrap();

    // Non-amdgpu driver (vfio-pci).
    let passthrough = fixture.root.path().join("devices/pci0000:0a/0000:0a:00.0");
    install_card(&passthrough, &vfio);
    symlink(&passthrough, pci.join("0000:0a:00.0")).unwrap();

    // Malformed hex vendor/device/class siblings must not hide valid AMD cards.
    let bad_hex = fixture.root.path().join("devices/pci0000:0b/0000:0b:00.0");
    install_card(&bad_hex, &fixture.driver);
    fs::write(bad_hex.join("device"), "0x10000").unwrap();
    symlink(&bad_hex, pci.join("0000:0b:00.0")).unwrap();

    let mut observer = fixture.observer();
    let found = observer.enumerate().unwrap();
    let bdfs: Vec<&str> = found.iter().map(|b| b.bdf.as_str()).collect();
    assert_eq!(bdfs, vec![BDF, "0000:09:00.0"]);

    // verify_binding rejects GpuVendor::Nvidia.
    let nv = GpuBinding {
        vendor: GpuVendor::Nvidia,
        ..found[0].clone()
    };
    assert_eq!(
        observer.verify_binding(&nv).unwrap_err().kind,
        ErrorKind::Invalid
    );

    // unique_id sentinel values (0 and u64::MAX) do not churn identity, while real mutation invalidates binding.
    let card0 = found[0].clone();
    for sentinel in ["0\n", "0x0\n", "0xffffffffffffffff\n"] {
        fs::write(fixture.device.join("unique_id"), sentinel).unwrap();
        observer.verify_binding(&card0).unwrap();
    }
    fs::write(fixture.device.join("unique_id"), "0x1122334455667788\n").unwrap();
    assert_eq!(
        observer.verify_binding(&card0).unwrap_err().kind,
        ErrorKind::Stale
    );
    let refreshed = observer
        .enumerate()
        .unwrap()
        .into_iter()
        .find(|b| b.bdf.as_str() == BDF)
        .unwrap();
    assert_ne!(refreshed.generation, card0.generation);
    fs::write(fixture.device.join("unique_id"), "0x1122334455667789\n").unwrap();
    assert_eq!(
        observer.verify_binding(&refreshed).unwrap_err().kind,
        ErrorKind::Stale
    );
}

#[test]
fn dir_bytes_enforces_no_follow_special_files_attribute_limit_and_utf8() {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;

    let fixture = Fixture::new();
    let mut observer = fixture.observer();
    let card = binding(&mut observer);

    // 1. Symlinked attribute is refused (O_NOFOLLOW).
    let secret = fixture.root.path().join("outside-secret");
    fs::write(&secret, "42\n").unwrap();
    symlink(&secret, fixture.device.join("gpu_busy_percent")).unwrap();
    let obs = observer.observe(&card, 1, NOW).unwrap();
    assert_reading(
        &obs,
        "gpu_utilization",
        "gpu_busy_percent",
        "%",
        Err(SampleStatus::Unavailable),
    );
    fs::remove_file(fixture.device.join("gpu_busy_percent")).unwrap();

    // 2. FIFO special file is refused without blocking.
    let fifo = fixture.device.join("gpu_busy_percent");
    let c_fifo = CString::new(fifo.as_os_str().as_bytes()).unwrap();
    assert_eq!(unsafe { libc::mkfifo(c_fifo.as_ptr(), 0o600) }, 0);
    let obs = observer.observe(&card, 1, NOW).unwrap();
    assert_reading(
        &obs,
        "gpu_utilization",
        "gpu_busy_percent",
        "%",
        Err(SampleStatus::Unavailable),
    );
    fs::remove_file(&fifo).unwrap();

    // 3. Directory masquerading as an attribute is refused.
    fs::create_dir(fixture.device.join("gpu_busy_percent")).unwrap();
    let obs = observer.observe(&card, 1, NOW).unwrap();
    assert_reading(
        &obs,
        "gpu_utilization",
        "gpu_busy_percent",
        "%",
        Err(SampleStatus::Unavailable),
    );
    fs::remove_dir(fixture.device.join("gpu_busy_percent")).unwrap();

    // 4. Invalid UTF-8 bytes are refused.
    fs::write(fixture.device.join("gpu_busy_percent"), [0xff, 0xfe, b'\n']).unwrap();
    let obs = observer.observe(&card, 1, NOW).unwrap();
    assert_reading(
        &obs,
        "gpu_utilization",
        "gpu_busy_percent",
        "%",
        Err(SampleStatus::Unavailable),
    );

    // 5. Exact 4096-byte attribute passes; 4097-byte attribute is refused.
    let mut exact = vec![b' '; 4094];
    exact.extend_from_slice(b"77");
    assert_eq!(exact.len(), 4096);
    fs::write(fixture.device.join("gpu_busy_percent"), &exact).unwrap();
    let obs = observer.observe(&card, 1, NOW).unwrap();
    assert_reading(&obs, "gpu_utilization", "gpu_busy_percent", "%", Ok(77.0));

    exact.insert(0, b' ');
    assert_eq!(exact.len(), 4097);
    fs::write(fixture.device.join("gpu_busy_percent"), &exact).unwrap();
    let obs = observer.observe(&card, 1, NOW).unwrap();
    assert_reading(
        &obs,
        "gpu_utilization",
        "gpu_busy_percent",
        "%",
        Err(SampleStatus::Unavailable),
    );
}
