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

#[test]
fn in0_label_guards_voltage_attribution_and_supports_vddnb() {
    let root = tempdir().unwrap();
    let card = add_card(root.path(), FIRST, "hwmon4");

    // 1. Explicit vddgfx label on in0 + vddnb on in1.
    fs::write(card.hwmon.join("in0_label"), "vddgfx\n").unwrap();
    fs::write(card.hwmon.join("in0_input"), "912\n").unwrap();
    fs::write(card.hwmon.join("in1_label"), "vddnb\n").unwrap();
    fs::write(card.hwmon.join("in1_input"), "825\n").unwrap();
    let mut observer = AmdObserver::with_root(root.path());
    let batch = observe(&mut observer, FIRST, NOW);
    assert_value(
        &batch,
        "voltage_input",
        "hwmon/hwmon4/in0_input",
        "mV",
        912.0,
    );
    assert_value(
        &batch,
        "vddnb_voltage",
        "hwmon/hwmon4/in1_input",
        "mV",
        825.0,
    );

    // 2. If in0_label is vddnb (and no vddgfx rail exists), never mislabel vddnb as voltage_input.
    fs::write(card.hwmon.join("in0_label"), "vddnb\n").unwrap();
    fs::write(card.hwmon.join("in0_input"), "850\n").unwrap();
    fs::remove_file(card.hwmon.join("in1_label")).unwrap();
    fs::remove_file(card.hwmon.join("in1_input")).unwrap();
    let batch = observe(&mut observer, FIRST, NOW);
    assert_missing(&batch, "voltage_input", SampleStatus::Unsupported);
    assert_value(
        &batch,
        "vddnb_voltage",
        "hwmon/hwmon4/in0_input",
        "mV",
        850.0,
    );

    // 3. If in0_label is vddnb and in1_label is vddgfx, route each rail accurately.
    fs::write(card.hwmon.join("in1_label"), "vddgfx\n").unwrap();
    fs::write(card.hwmon.join("in1_input"), "1025\n").unwrap();
    let batch = observe(&mut observer, FIRST, NOW);
    assert_value(
        &batch,
        "voltage_input",
        "hwmon/hwmon4/in1_input",
        "mV",
        1025.0,
    );
    assert_value(
        &batch,
        "vddnb_voltage",
        "hwmon/hwmon4/in0_input",
        "mV",
        850.0,
    );

    // 4. Unknown in0_label is not mislabeled as core voltage.
    fs::write(card.hwmon.join("in0_label"), "vddsoc\n").unwrap();
    fs::remove_file(card.hwmon.join("in1_label")).unwrap();
    let batch = observe(&mut observer, FIRST, NOW);
    assert_missing(&batch, "voltage_input", SampleStatus::Unsupported);

    // 5. Missing in0_label retains backward-compatible direct read of in0_input.
    fs::remove_file(card.hwmon.join("in0_label")).unwrap();
    let batch = observe(&mut observer, FIRST, NOW);
    assert_value(
        &batch,
        "voltage_input",
        "hwmon/hwmon4/in0_input",
        "mV",
        850.0,
    );
}

#[test]
fn extended_sysfs_hwmon_dpm_and_ras_attributes_parse_with_strict_statuses() {
    let root = tempdir().unwrap();
    let card = add_card(root.path(), FIRST, "hwmon5");
    for (attr, text) in [
        ("mem_busy_percent", "37\n"),
        ("mem_info_vram_used", "1073741824\n"),
        ("mem_info_vram_total", "25769803776\n"),
        ("mem_info_vis_vram_used", "536870912\n"),
        ("mem_info_vis_vram_total", "25769803776\n"),
        ("mem_info_gtt_used", "268435456\n"),
        ("mem_info_gtt_total", "34359738368\n"),
        ("pcie_replay_count", "0\n"),
        ("pp_dpm_sclk", "0: 500Mhz \n1: 2450Mhz *\n2: 2900Mhz \n"),
        ("pp_dpm_mclk", "0: 97Mhz\n1: 1249MHz *\n"),
        ("pp_dpm_socclk", "0: 600Mhz *\n1: 1200Mhz\n"),
        ("pp_dpm_fclk", "0: 800Mhz\n1: 1800Mhz *\n"),
        ("power_dpm_force_performance_level", "manual\n"),
    ] {
        fs::write(card.device.join(attr), text).unwrap();
    }
    for (attr, text) in [
        ("temp1_label", "edge\n"),
        ("temp1_input", "42000\n"),
        ("temp1_crit", "100000\n"),
        ("temp1_crit_hyst", "-273150\n"),
        ("temp1_emergency", "105000\n"),
        ("temp2_label", "junction\n"),
        ("temp2_input", "55000\n"),
        ("temp2_crit", "110000\n"),
        ("temp2_crit_hyst", "95000\n"),
        ("temp2_emergency", "115000\n"),
        ("temp3_label", "mem\n"),
        ("temp3_input", "60000\n"),
        ("temp3_crit", "105000\n"),
        ("fan1_min", "0\n"),
        ("fan1_max", "3300\n"),
        ("fan1_enable", "1\n"),
        ("pwm1", "128\n"),
        ("pwm1_min", "0\n"),
        ("pwm1_max", "255\n"),
    ] {
        fs::write(card.hwmon.join(attr), text).unwrap();
    }
    let ras = card.device.join("ras");
    fs::create_dir(&ras).unwrap();
    fs::write(ras.join("umc_err_count"), "ue: 0\nce: 3\n").unwrap();
    fs::write(ras.join("gfx_err_count"), "ue: 1\nce: 2\nde: 0\n").unwrap();
    fs::write(
        ras.join("gpu_vram_bad_pages"),
        "0x00001000 : 0x00001000 : R\n0x00002000 : 0x00001000 : P\n",
    )
    .unwrap();

    let mut observer = AmdObserver::with_root(root.path());
    let batch = observe(&mut observer, FIRST, NOW);
    batch.validate().unwrap();
    for (metric, source, unit, val) in [
        ("memory_utilization", "mem_busy_percent", "%", 37.0),
        ("vram_used", "mem_info_vram_used", "bytes", 1_073_741_824.0),
        (
            "vram_total",
            "mem_info_vram_total",
            "bytes",
            25_769_803_776.0,
        ),
        (
            "visible_vram_used",
            "mem_info_vis_vram_used",
            "bytes",
            536_870_912.0,
        ),
        (
            "visible_vram_total",
            "mem_info_vis_vram_total",
            "bytes",
            25_769_803_776.0,
        ),
        ("gtt_used", "mem_info_gtt_used", "bytes", 268_435_456.0),
        ("gtt_total", "mem_info_gtt_total", "bytes", 34_359_738_368.0),
        ("pcie_replay_count", "pcie_replay_count", "count", 0.0),
        ("dpm_sclk_clock", "pp_dpm_sclk", "MHz", 2450.0),
        ("dpm_sclk_level", "pp_dpm_sclk", "index", 1.0),
        ("dpm_mclk_clock", "pp_dpm_mclk", "MHz", 1249.0),
        ("dpm_mclk_level", "pp_dpm_mclk", "index", 1.0),
        ("dpm_socclk_clock", "pp_dpm_socclk", "MHz", 600.0),
        ("dpm_socclk_level", "pp_dpm_socclk", "index", 0.0),
        ("dpm_fclk_clock", "pp_dpm_fclk", "MHz", 1800.0),
        ("dpm_fclk_level", "pp_dpm_fclk", "index", 1.0),
        (
            "dpm_performance_level",
            "power_dpm_force_performance_level",
            "code",
            3.0,
        ),
        (
            "gpu_temperature_crit",
            "hwmon/hwmon5/temp1_crit",
            "C",
            100.0,
        ),
        (
            "gpu_temperature_crit_hyst",
            "hwmon/hwmon5/temp1_crit_hyst",
            "C",
            -273.15,
        ),
        (
            "gpu_temperature_emergency",
            "hwmon/hwmon5/temp1_emergency",
            "C",
            105.0,
        ),
        (
            "hotspot_temperature_crit",
            "hwmon/hwmon5/temp2_crit",
            "C",
            110.0,
        ),
        (
            "hotspot_temperature_crit_hyst",
            "hwmon/hwmon5/temp2_crit_hyst",
            "C",
            95.0,
        ),
        (
            "hotspot_temperature_emergency",
            "hwmon/hwmon5/temp2_emergency",
            "C",
            115.0,
        ),
        (
            "memory_temperature_crit",
            "hwmon/hwmon5/temp3_crit",
            "C",
            105.0,
        ),
        ("fan_min_speed", "hwmon/hwmon5/fan1_min", "RPM", 0.0),
        ("fan_max_speed", "hwmon/hwmon5/fan1_max", "RPM", 3300.0),
        ("fan_enable", "hwmon/hwmon5/fan1_enable", "bool", 1.0),
        ("fan_pwm_setting", "hwmon/hwmon5/pwm1", "PWM", 128.0),
        ("fan_pwm_min", "hwmon/hwmon5/pwm1_min", "PWM", 0.0),
        ("fan_pwm_max", "hwmon/hwmon5/pwm1_max", "PWM", 255.0),
        (
            "ras_umc_corrected_errors",
            "ras/umc_err_count",
            "count",
            3.0,
        ),
        (
            "ras_umc_uncorrected_errors",
            "ras/umc_err_count",
            "count",
            0.0,
        ),
        (
            "ras_gfx_corrected_errors",
            "ras/gfx_err_count",
            "count",
            2.0,
        ),
        (
            "ras_gfx_uncorrected_errors",
            "ras/gfx_err_count",
            "count",
            1.0,
        ),
        ("ras_vram_bad_pages", "ras/gpu_vram_bad_pages", "count", 2.0),
    ] {
        assert_value(&batch, metric, source, unit, val);
    }
    assert_missing(
        &batch,
        "ras_sdma_corrected_errors",
        SampleStatus::Unsupported,
    );
    assert_missing(
        &batch,
        "ras_sdma_uncorrected_errors",
        SampleStatus::Unsupported,
    );
    assert_missing(
        &batch,
        "memory_temperature_emergency",
        SampleStatus::Unsupported,
    );
}

#[test]
fn gpu_metrics_exact_revisions_decode_fields_and_map_sentinels_to_unavailable() {
    let root = tempdir().unwrap();
    let card = add_card(root.path(), FIRST, "hwmon11");
    let path = card.device.join("gpu_metrics");
    let mut observer = AmdObserver::with_root(root.path());

    // v1.3 (120 bytes): edge=48C, hotspot=63C, mem=0xFFFF sentinel, power=210W, gfxclk=2300MHz, link=x16 @ 16.0 GT/s
    let mut v13 = vec![0xff_u8; 120];
    v13[0..2].copy_from_slice(&120_u16.to_le_bytes());
    v13[2] = 1;
    v13[3] = 3;
    v13[4..6].copy_from_slice(&48_u16.to_le_bytes());
    v13[6..8].copy_from_slice(&63_u16.to_le_bytes());
    v13[16..18].copy_from_slice(&0_u16.to_le_bytes());
    v13[22..24].copy_from_slice(&210_u16.to_le_bytes());
    v13[54..56].copy_from_slice(&2300_u16.to_le_bytes());
    v13[74..76].copy_from_slice(&16_u16.to_le_bytes());
    v13[76..78].copy_from_slice(&160_u16.to_le_bytes());
    fs::write(&path, &v13).unwrap();
    let b13 = observe(&mut observer, FIRST, NOW);
    b13.validate().unwrap();
    assert_value(
        &b13,
        "gpu_metrics_format_revision",
        "gpu_metrics",
        "revision",
        1.0,
    );
    assert_value(
        &b13,
        "gpu_metrics_content_revision",
        "gpu_metrics",
        "revision",
        3.0,
    );
    assert_value(
        &b13,
        "gpu_metrics_payload",
        "gpu_metrics",
        "capability",
        1.0,
    );
    assert_value(
        &b13,
        "gpu_metrics_temperature_edge",
        "gpu_metrics",
        "C",
        48.0,
    );
    assert_value(
        &b13,
        "gpu_metrics_temperature_hotspot",
        "gpu_metrics",
        "C",
        63.0,
    );
    assert_missing(
        &b13,
        "gpu_metrics_temperature_mem",
        SampleStatus::Unavailable,
    );
    assert_value(&b13, "gpu_metrics_gfx_activity", "gpu_metrics", "%", 0.0);
    assert_value(&b13, "gpu_metrics_socket_power", "gpu_metrics", "W", 210.0);
    assert_value(&b13, "gpu_metrics_gfxclk", "gpu_metrics", "MHz", 2300.0);
    assert_value(
        &b13,
        "gpu_metrics_pcie_link_width",
        "gpu_metrics",
        "lanes",
        16.0,
    );
    assert_value(
        &b13,
        "gpu_metrics_pcie_link_speed",
        "gpu_metrics",
        "GT/s",
        16.0,
    );
    assert_missing(
        &b13,
        "gpu_metrics_throttle_status",
        SampleStatus::Unavailable,
    );

    // v1.4 (288 bytes) and v1.5 (352 bytes).
    let mut v14 = vec![0xff_u8; 288];
    v14[0..2].copy_from_slice(&288_u16.to_le_bytes());
    v14[2] = 1;
    v14[3] = 4;
    v14[4..6].copy_from_slice(&72_u16.to_le_bytes());
    v14[10..12].copy_from_slice(&320_u16.to_le_bytes());
    v14[240..242].copy_from_slice(&2150_u16.to_le_bytes());
    fs::write(&path, &v14).unwrap();
    let b14 = observe(&mut observer, FIRST, NOW);
    b14.validate().unwrap();
    assert_value(
        &b14,
        "gpu_metrics_payload",
        "gpu_metrics",
        "capability",
        1.0,
    );
    assert_value(
        &b14,
        "gpu_metrics_temperature_hotspot",
        "gpu_metrics",
        "C",
        72.0,
    );
    assert_value(&b14, "gpu_metrics_socket_power", "gpu_metrics", "W", 320.0);
    assert_value(&b14, "gpu_metrics_gfxclk", "gpu_metrics", "MHz", 2150.0);

    let mut v15 = vec![0xff_u8; 352];
    v15[0..2].copy_from_slice(&352_u16.to_le_bytes());
    v15[2] = 1;
    v15[3] = 5;
    v15[24..26].copy_from_slice(&25_u16.to_le_bytes());
    v15[344..346].copy_from_slice(&1400_u16.to_le_bytes());
    fs::write(&path, &v15).unwrap();
    let b15 = observe(&mut observer, FIRST, NOW);
    b15.validate().unwrap();
    assert_value(
        &b15,
        "gpu_metrics_payload",
        "gpu_metrics",
        "capability",
        1.0,
    );
    assert_value(&b15, "gpu_metrics_jpeg0_activity", "gpu_metrics", "%", 25.0);
    assert_value(&b15, "gpu_metrics_uclk", "gpu_metrics", "MHz", 1400.0);

    // v2.1 (120B), v2.2 (128B), v2.3 (152B), v2.4 (168B).
    for (content, size) in [(1_u8, 120_usize), (2, 128), (3, 152), (4, 168)] {
        let mut buf = vec![0xff_u8; size];
        buf[0..2].copy_from_slice(&(size as u16).to_le_bytes());
        buf[2] = 2;
        buf[3] = content;
        buf[4..6].copy_from_slice(&4650_u16.to_le_bytes());
        buf[28..30].copy_from_slice(&5000_u16.to_le_bytes());
        buf[40..42].copy_from_slice(&18_250_u16.to_le_bytes());
        if content >= 2 {
            buf[120..128].copy_from_slice(&0x03_u64.to_le_bytes());
        }
        if content >= 3 {
            buf[128..130].copy_from_slice(&4500_u16.to_le_bytes());
        }
        if content >= 4 {
            buf[156..158].copy_from_slice(&920_u16.to_le_bytes());
        }
        fs::write(&path, &buf).unwrap();
        let b2 = observe(&mut observer, FIRST, NOW);
        b2.validate().unwrap();
        assert_value(&b2, "gpu_metrics_payload", "gpu_metrics", "capability", 1.0);
        assert_value(&b2, "gpu_metrics_temperature_gfx", "gpu_metrics", "C", 46.5);
        assert_value(&b2, "gpu_metrics_gfx_activity", "gpu_metrics", "%", 50.0);
        assert_value(&b2, "gpu_metrics_socket_power", "gpu_metrics", "W", 18.25);
        if content >= 2 {
            assert_value(
                &b2,
                "gpu_metrics_indep_throttle_status",
                "gpu_metrics",
                "mask",
                3.0,
            );
        }
        if content >= 3 {
            assert_value(
                &b2,
                "gpu_metrics_average_temperature_gfx",
                "gpu_metrics",
                "C",
                45.0,
            );
        }
        if content >= 4 {
            assert_value(&b2, "gpu_metrics_voltage_gfx", "gpu_metrics", "mV", 920.0);
        }
    }

    // v3.0 (264 bytes): centi-Celsius temps, mW u32 powers, MHz clocks, u32 sentinel.
    let mut v30 = vec![0xff_u8; 264];
    v30[0..2].copy_from_slice(&264_u16.to_le_bytes());
    v30[2] = 3;
    v30[3] = 0;
    v30[4..6].copy_from_slice(&5250_u16.to_le_bytes());
    v30[42..44].copy_from_slice(&44_u16.to_le_bytes());
    v30[112..116].copy_from_slice(&35_500_u32.to_le_bytes());
    v30[174..176].copy_from_slice(&2100_u16.to_le_bytes());
    fs::write(&path, &v30).unwrap();
    let b30 = observe(&mut observer, FIRST, NOW);
    b30.validate().unwrap();
    assert_value(
        &b30,
        "gpu_metrics_payload",
        "gpu_metrics",
        "capability",
        1.0,
    );
    assert_value(
        &b30,
        "gpu_metrics_temperature_gfx",
        "gpu_metrics",
        "C",
        52.5,
    );
    assert_value(&b30, "gpu_metrics_gfx_activity", "gpu_metrics", "%", 44.0);
    assert_value(&b30, "gpu_metrics_socket_power", "gpu_metrics", "W", 35.5);
    assert_value(&b30, "gpu_metrics_gfxclk", "gpu_metrics", "MHz", 2100.0);
    assert_missing(&b30, "gpu_metrics_apu_power", SampleStatus::Unavailable);

    // Known revision (1, 3) with wrong structure_size (128 != 120) stays Unsupported.
    let mut mismatch = vec![0_u8; 128];
    mismatch[0..2].copy_from_slice(&128_u16.to_le_bytes());
    mismatch[2] = 1;
    mismatch[3] = 3;
    fs::write(&path, &mismatch).unwrap();
    let bm = observe(&mut observer, FIRST, NOW);
    assert_value(
        &bm,
        "gpu_metrics_format_revision",
        "gpu_metrics",
        "revision",
        1.0,
    );
    assert_value(
        &bm,
        "gpu_metrics_content_revision",
        "gpu_metrics",
        "revision",
        3.0,
    );
    assert_missing(&bm, "gpu_metrics_payload", SampleStatus::Unsupported);
}

#[test]
fn sensor_bounds_hwmon_selection_and_duplicate_temperature_labels() {
    let root = tempdir().unwrap();
    let card = add_card(root.path(), FIRST, "hwmon3");

    // Precision guard (> 2^53), below absolute zero, out-of-range percent/pwm, negative freq/power.
    fs::write(card.device.join("mem_info_vram_used"), "9007199254740993\n").unwrap();
    fs::write(card.device.join("gpu_busy_percent"), "101\n").unwrap();
    fs::write(card.device.join("current_link_speed"), "16.0 GT/s\n").unwrap();
    fs::write(card.device.join("max_link_speed"), "0 GT/s\n").unwrap();
    fs::write(card.device.join("current_link_width"), "3\n").unwrap();
    fs::write(card.device.join("max_link_width"), "64\n").unwrap();
    fs::write(card.hwmon.join("pwm1"), "256\n").unwrap();
    fs::write(card.hwmon.join("freq1_input"), "-1000\n").unwrap();
    fs::write(card.hwmon.join("power1_input"), "-500\n").unwrap();
    fs::write(card.hwmon.join("temp1_label"), "edge\n").unwrap();
    fs::write(card.hwmon.join("temp1_input"), "-273151\n").unwrap();

    // Non-amdgpu hwmon and leading-zero hwmon01 must be ignored.
    let other_hwmon = card.device.join("hwmon/hwmon8");
    fs::create_dir(&other_hwmon).unwrap();
    fs::write(other_hwmon.join("name"), "k10temp\n").unwrap();
    let padded_hwmon = card.device.join("hwmon/hwmon01");
    fs::create_dir(&padded_hwmon).unwrap();
    fs::write(padded_hwmon.join("name"), "amdgpu\n").unwrap();

    let mut observer = AmdObserver::with_root(root.path());
    let batch = observe(&mut observer, FIRST, NOW);
    assert_missing(&batch, "vram_used", SampleStatus::Unavailable);
    assert_missing(&batch, "gpu_utilization", SampleStatus::Unavailable);
    assert_value(
        &batch,
        "pcie_current_link_speed",
        "current_link_speed",
        "GT/s",
        16.0,
    );
    assert_missing(&batch, "pcie_max_link_speed", SampleStatus::Unavailable);
    assert_missing(&batch, "pcie_current_link_width", SampleStatus::Unavailable);
    assert_missing(&batch, "pcie_max_link_width", SampleStatus::Unavailable);
    assert_missing(&batch, "fan_pwm_setting", SampleStatus::Unavailable);
    assert_missing(&batch, "graphics_clock", SampleStatus::Unavailable);
    assert_missing(&batch, "power_instant", SampleStatus::Unavailable);
    assert_missing(&batch, "gpu_temperature", SampleStatus::Unavailable);

    // Duplicate temperature labels -> named metric Unavailable + generic "temperature" fallback.
    fs::write(card.hwmon.join("temp1_input"), "41000\n").unwrap();
    fs::write(card.hwmon.join("temp2_label"), "edge\n").unwrap();
    fs::write(card.hwmon.join("temp2_input"), "43000\n").unwrap();
    fs::write(card.hwmon.join("temp5_input"), "51000\n").unwrap();
    let dup = observe(&mut observer, FIRST, NOW);
    dup.validate().unwrap();
    assert_missing(&dup, "gpu_temperature", SampleStatus::Unavailable);
    let generic: Vec<(&str, Option<f64>)> = dup
        .readings
        .iter()
        .filter(|r| r.key.metric == "temperature")
        .map(|r| (r.key.channel_id.as_str(), r.value))
        .collect();
    assert!(generic.contains(&("hwmon/hwmon3/temp1_input", Some(41.0))));
    assert!(generic.contains(&("hwmon/hwmon3/temp2_input", Some(43.0))));
    assert!(generic.contains(&("hwmon/hwmon3/temp5_input", Some(51.0))));

    // Duplicate amdgpu hwmon -> hwmon sensors Unavailable, PCI device counters remain Ok.
    fs::write(card.device.join("gpu_busy_percent"), "22\n").unwrap();
    let second_amd = card.device.join("hwmon/hwmon9");
    fs::create_dir(&second_amd).unwrap();
    fs::write(second_amd.join("name"), "amdgpu\n").unwrap();
    symlink(&card.device, second_amd.join("device")).unwrap();
    let dup_hw = observe(&mut observer, FIRST, NOW);
    assert_missing(&dup_hw, "graphics_clock", SampleStatus::Unavailable);
    assert_value(&dup_hw, "gpu_utilization", "gpu_busy_percent", "%", 22.0);

    // Non-symlink hwmon/device owner node is refused.
    fs::remove_dir_all(&second_amd).unwrap();
    fs::remove_file(card.hwmon.join("device")).unwrap();
    fs::write(card.hwmon.join("device"), "not-a-link\n").unwrap();
    let bad_owner = observe(&mut observer, FIRST, NOW);
    assert_missing(&bad_owner, "graphics_clock", SampleStatus::Unavailable);
}

#[test]
fn denied_labels_and_ras_propagate_permission_denied_when_dac_is_enforced() {
    let root = tempdir().unwrap();
    let card = add_card(root.path(), FIRST, "hwmon12");
    let ras = card.device.join("ras");
    fs::create_dir(&ras).unwrap();
    let temp_label = card.hwmon.join("temp1_label");
    let in0_label = card.hwmon.join("in0_label");
    let umc = ras.join("umc_err_count");
    fs::write(&temp_label, "edge\n").unwrap();
    fs::write(card.hwmon.join("temp1_input"), "45000\n").unwrap();
    fs::write(&in0_label, "vddgfx\n").unwrap();
    fs::write(card.hwmon.join("in0_input"), "900\n").unwrap();
    fs::write(&umc, "ue: 0\nce: 0\n").unwrap();
    for path in [&temp_label, &in0_label, &umc] {
        fs::set_permissions(path, fs::Permissions::from_mode(0o000)).unwrap();
    }
    if fs::File::open(&temp_label).is_ok() {
        for path in [&temp_label, &in0_label, &umc] {
            fs::set_permissions(path, fs::Permissions::from_mode(0o644)).unwrap();
        }
        return;
    }
    let batch = observe(&mut AmdObserver::with_root(root.path()), FIRST, NOW);
    assert_missing(&batch, "gpu_temperature", SampleStatus::PermissionDenied);
    assert_missing(&batch, "voltage_input", SampleStatus::PermissionDenied);
    assert_missing(
        &batch,
        "ras_umc_corrected_errors",
        SampleStatus::PermissionDenied,
    );
    for path in [&temp_label, &in0_label, &umc] {
        fs::set_permissions(path, fs::Permissions::from_mode(0o644)).unwrap();
    }
}
