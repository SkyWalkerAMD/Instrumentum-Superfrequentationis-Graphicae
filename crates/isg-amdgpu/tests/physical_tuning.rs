#![cfg(target_os = "linux")]

use isg_amdgpu::AmdObserver;
use isg_protocol::{
    AmdFanAnchor, AmdRange, AmdTuningCaps, AmdTuningRead, AmdTuningState, ErrorKind, GpuBinding,
    GpuObservation, IsgResult, SampleStatus,
};
use std::collections::BTreeSet;
use std::fs::{self, File, Permissions};
use std::io;
use std::os::unix::fs::{symlink, PermissionsExt};
use std::path::PathBuf;
use tempfile::{tempdir, TempDir};

const BDF: &str = "0000:05:00.0";
const OD: &str = "OD_SCLK:\n0: 500Mhz\n1: 2400Mhz\nOD_VDDGFX_OFFSET:\n-25mV\n";
const OD_RANGE: &str = "OD_RANGE:\nSCLK: 450Mhz 2900Mhz\nVDDGFX_OFFSET: -125mV 35mV\n";
const FAN: &str = "OD_FAN_CURVE:\n0: 31C 11%\n1: 43C 21%\n2: 57C 44%\n3: 68C 62%\n4: 89C 94%\n";
const FAN_RANGE: &str =
    "OD_RANGE:\nFAN_CURVE(hotspot temp): 20C 100C\nFAN_CURVE(fan speed): 0% 100%\n";
const OD_ATTR: &str = "pp_od_clk_voltage";
const FAN_ATTR: &str = "gpu_od/fan_ctrl/fan_curve";
const NOW: u64 = 52_000_000;

struct Fixture {
    root: TempDir,
    device: PathBuf,
    observer: AmdObserver,
    request: AmdTuningRead,
}

impl Fixture {
    fn new() -> Self {
        let root = tempdir().unwrap();
        let pci = root.path().join("bus/pci/devices");
        let driver = root.path().join("bus/pci/drivers/amdgpu");
        let device = root.path().join("devices/pci0000:05").join(BDF);
        fs::create_dir_all(&pci).unwrap();
        fs::create_dir_all(&driver).unwrap();
        fs::create_dir_all(device.join("gpu_od/fan_ctrl")).unwrap();
        symlink(&device, pci.join(BDF)).unwrap();
        symlink(&driver, device.join("driver")).unwrap();
        for (name, value) in [
            ("vendor", "0x1002"),
            ("device", "0x744c"),
            ("class", "0x030000"),
        ] {
            fs::write(device.join(name), value).unwrap();
        }
        fs::write(device.join(OD_ATTR), format!("{OD}{OD_RANGE}")).unwrap();
        fs::write(device.join(FAN_ATTR), format!("{FAN}{FAN_RANGE}")).unwrap();
        let mut observer = AmdObserver::with_root(root.path());
        let [binding]: [GpuBinding; 1] = observer.enumerate().unwrap().try_into().unwrap();
        let request = AmdTuningRead {
            binding,
            require_sim: false,
        };
        Self {
            root,
            device,
            observer,
            request,
        }
    }

    fn read(&mut self) -> IsgResult<AmdTuningState> {
        self.observer.read_tuning(&self.request)
    }

    fn observe(&mut self) -> GpuObservation {
        let batch = self
            .observer
            .observe(&self.request.binding, 9, NOW)
            .unwrap();
        assert_eq!(batch.binding, self.request.binding);
        batch.validate().unwrap();
        batch
    }
}

fn range(min: i32, max: i32) -> Option<AmdRange> {
    Some(AmdRange {
        min,
        max,
        step: None,
        step_origin: None,
    })
}

fn assert_values(batch: &GpuObservation, metric: &str, unit: &str, expected: &[f64]) {
    let mut channels = BTreeSet::new();
    let mut values = Vec::new();
    for reading in batch.readings.iter().filter(|r| r.key.metric == metric) {
        assert!(
            channels.insert(&reading.key.channel_id),
            "duplicate channel for {metric}"
        );
        assert_eq!(reading.key.unit, unit, "{metric}");
        assert_eq!(reading.status, SampleStatus::Ok, "{metric}");
        assert_eq!(reading.collected_at_mono_ns, Some(NOW), "{metric}");
        values.push(reading.value.expect("successful sample has a value"));
    }
    values.sort_by(f64::total_cmp);
    assert_eq!(values, expected, "{metric}");
}

#[test]
fn qualified_physical_tables_preserve_absolute_settings_and_published_ranges() {
    let mut card = Fixture::new();
    let od_path = card.device.join(OD_ATTR);
    let fan_path = card.device.join(FAN_ATTR);
    for file in [&od_path, &fan_path] {
        fs::set_permissions(file, Permissions::from_mode(0o444)).unwrap();
    }
    let state = card.read().unwrap();
    assert!(!state.simulated);
    assert_eq!(state.binding, card.request.binding);
    assert_eq!(state.tuning.core_min_mhz, 500);
    assert_eq!(state.tuning.core_max_mhz, 2400);
    assert_eq!(state.tuning.voltage_offset_mv, -25);
    assert_eq!(
        state.tuning.fan_curve,
        [(31, 11), (43, 21), (57, 44), (68, 62), (89, 94)].map(|(temperature_c, duty_percent)| {
            AmdFanAnchor {
                temperature_c,
                duty_percent,
            }
        })
    );
    assert_eq!(
        state.capabilities,
        AmdTuningCaps {
            core_min_mhz: range(450, 2900),
            core_max_mhz: range(450, 2900),
            voltage_offset_mv: range(-125, 35),
            fan_temperature_c: range(20, 100),
            fan_duty_percent: range(0, 100),
        }
    );

    let batch = card.observe();
    for (metric, unit, value) in [
        ("configured_core_min_clock", "MHz", 500.0),
        ("configured_core_max_clock", "MHz", 2400.0),
        ("configured_voltage_offset", "mV", -25.0),
        ("core_clock_range_min", "MHz", 450.0),
        ("core_clock_range_max", "MHz", 2900.0),
        ("voltage_offset_range_min", "mV", -125.0),
        ("voltage_offset_range_max", "mV", 35.0),
        ("fan_temperature_range_min", "C", 20.0),
        ("fan_temperature_range_max", "C", 100.0),
        ("fan_duty_range_min", "%", 0.0),
        ("fan_duty_range_max", "%", 100.0),
    ] {
        assert_values(&batch, metric, unit, &[value]);
    }
    assert_values(
        &batch,
        "configured_fan_temperature",
        "C",
        &[31.0, 43.0, 57.0, 68.0, 89.0],
    );
    assert_values(
        &batch,
        "configured_fan_duty",
        "%",
        &[11.0, 21.0, 44.0, 62.0, 94.0],
    );
    assert_eq!(
        fs::read_to_string(od_path).unwrap(),
        format!("{OD}{OD_RANGE}")
    );
    assert_eq!(
        fs::read_to_string(fan_path).unwrap(),
        format!("{FAN}{FAN_RANGE}")
    );
}

#[test]
fn absent_ranges_remain_unknown_while_zero_offset_and_signed_fan_temperature_are_real() {
    let mut card = Fixture::new();
    fs::write(card.device.join(OD_ATTR), OD.replace("-25mV", "0mV")).unwrap();
    fs::write(card.device.join(FAN_ATTR), FAN.replace("31C", "-5C")).unwrap();
    let state = card.read().unwrap();
    assert_eq!(state.capabilities, AmdTuningCaps::default());
    assert_eq!(state.tuning.voltage_offset_mv, 0);
    assert_eq!(state.tuning.fan_curve[0].temperature_c, -5);
    let batch = card.observe();
    assert_values(&batch, "configured_voltage_offset", "mV", &[0.0]);
    assert_values(
        &batch,
        "configured_fan_temperature",
        "C",
        &[-5.0, 43.0, 57.0, 68.0, 89.0],
    );
}

#[test]
fn physical_tuning_requires_the_requested_mode_and_the_current_driver_binding() {
    let mut card = Fixture::new();
    let sim_only = AmdTuningRead {
        require_sim: true,
        ..card.request.clone()
    };
    assert!(card.observer.read_tuning(&sim_only).is_err());
    card.read().unwrap();
    let driver = card.root.path().join("bus/pci/drivers/amdgpu");
    let replacement = card.device.join("replacement-driver");
    symlink(driver, &replacement).unwrap();
    fs::rename(replacement, card.device.join("driver")).unwrap();
    assert_eq!(card.read().unwrap_err().kind, ErrorKind::Stale);
    let [current]: [GpuBinding; 1] = card.observer.enumerate().unwrap().try_into().unwrap();
    assert_ne!(current.generation, card.request.binding.generation);
    card.request.binding = current;
    assert_eq!(card.read().unwrap().binding, card.request.binding);
}

#[test]
fn old_voltage_curves_and_partial_or_ambiguous_core_tables_do_not_produce_full_tuning() {
    let mut card = Fixture::new();
    fs::write(card.device.join("pp_dpm_sclk"), "0: 500Mhz\n1: 2400Mhz *\n").unwrap();
    let invalid = [
        (
            "legacy P-state rows",
            "OD_SCLK:\n0: 500Mhz 700mV\n1: 2400Mhz 1100mV\nOD_VDDGFX_OFFSET:\n-25mV\n".to_owned(),
        ),
        (
            "legacy voltage curve",
            "OD_SCLK:\n0: 500Mhz\n1: 2400Mhz\nOD_VDDC_CURVE:\n0: 500Mhz 700mV\n1: 2400Mhz 1100mV\n"
                .to_owned(),
        ),
        (
            "duplicate endpoint",
            OD.replace("1: 2400Mhz", "1: 2400Mhz\n1: 2500Mhz"),
        ),
        (
            "duplicate offset section",
            format!("{OD}OD_VDDGFX_OFFSET:\n-35mV\n"),
        ),
        ("wrong clock unit", OD.replace("2400Mhz", "2400mV")),
        ("wrong offset unit", OD.replace("-25mV", "-25Mhz")),
        ("one core endpoint", OD.replace("0: 500Mhz\n", "")),
    ];
    for (name, table) in invalid {
        fs::write(card.device.join(OD_ATTR), table).unwrap();
        assert!(card.read().is_err(), "{name}");
        assert_values(
            &card.observe(),
            "configured_fan_duty",
            "%",
            &[11.0, 21.0, 44.0, 62.0, 94.0],
        );
    }
    fs::remove_file(card.device.join(OD_ATTR)).unwrap();
    assert!(card.read().is_err());
    let batch = card.observe();
    assert_values(
        &batch,
        "configured_fan_duty",
        "%",
        &[11.0, 21.0, 44.0, 62.0, 94.0],
    );
    let min_clock = batch
        .readings
        .iter()
        .find(|r| r.key.metric == "configured_core_min_clock")
        .unwrap();
    assert_eq!(min_clock.status, SampleStatus::Unsupported);
    assert_eq!(min_clock.value, None);
}

#[test]
fn malformed_offset_preserves_independent_clock_values_and_ranges_in_the_same_table() {
    let mut card = Fixture::new();
    let malformed = OD.replace("-25mV", "-25MHz");
    fs::write(card.device.join(OD_ATTR), format!("{malformed}{OD_RANGE}")).unwrap();
    assert!(card.read().is_err());
    let batch = card.observe();
    assert_values(&batch, "configured_core_min_clock", "MHz", &[500.0]);
    assert_values(&batch, "configured_core_max_clock", "MHz", &[2400.0]);
    assert_values(&batch, "voltage_offset_range_min", "mV", &[-125.0]);
    assert_values(&batch, "voltage_offset_range_max", "mV", &[35.0]);
    let offset = batch
        .readings
        .iter()
        .find(|r| r.key.metric == "configured_voltage_offset")
        .unwrap();
    assert_eq!(offset.status, SampleStatus::Unavailable);
    assert_eq!(
        (offset.value, offset.collected_at_mono_ns, offset.sample_seq),
        (None, None, None)
    );
}

#[test]
fn only_five_ordered_unambiguous_fan_points_produce_full_tuning() {
    let mut card = Fixture::new();
    let invalid = [
        ("four points", FAN.replace("4: 89C 94%\n", "")),
        ("six points", format!("{FAN}5: 98C 98%\n")),
        ("duplicate index", FAN.replace("2: 57C", "1: 57C")),
        ("duty unit", FAN.replace("44%", "44RPM")),
        ("descending temperature", FAN.replace("68C", "56C")),
        ("descending duty", FAN.replace("62%", "40%")),
    ];
    for (name, table) in invalid {
        fs::write(card.device.join(FAN_ATTR), table).unwrap();
        assert!(card.read().is_err(), "{name}");
        let batch = card.observe();
        assert_values(&batch, "configured_core_min_clock", "MHz", &[500.0]);
        assert_values(&batch, "configured_core_max_clock", "MHz", &[2400.0]);
        assert_values(&batch, "configured_voltage_offset", "mV", &[-25.0]);
    }
    fs::remove_file(card.device.join(FAN_ATTR)).unwrap();
    assert!(card.read().is_err());
    assert_values(&card.observe(), "configured_voltage_offset", "mV", &[-25.0]);
}

#[test]
fn nonfive_native_fan_tables_retain_each_reported_point_in_observations() {
    let mut card = Fixture::new();
    let four = FAN.replace("4: 89C 94%\n", "");
    let six = format!("{FAN}5: 98C 98%\n");
    for (table, temperatures, duties) in [
        (
            four,
            &[31.0, 43.0, 57.0, 68.0][..],
            &[11.0, 21.0, 44.0, 62.0][..],
        ),
        (
            six,
            &[31.0, 43.0, 57.0, 68.0, 89.0, 98.0][..],
            &[11.0, 21.0, 44.0, 62.0, 94.0, 98.0][..],
        ),
    ] {
        fs::write(card.device.join(FAN_ATTR), table).unwrap();
        assert!(card.read().is_err());
        let batch = card.observe();
        assert_values(&batch, "driver_fan_point_temperature", "C", temperatures);
        assert_values(&batch, "driver_fan_point_duty", "%", duties);
        assert!(batch.readings.iter().all(|r| {
            !matches!(
                r.key.metric.as_str(),
                "configured_fan_temperature" | "configured_fan_duty"
            ) || r.value.is_none()
        }));
    }
}

#[test]
fn configured_values_outside_reported_capabilities_are_rejected() {
    let mut card = Fixture::new();
    fs::write(
        card.device.join(OD_ATTR),
        format!("{OD}{}", OD_RANGE.replace("2900Mhz", "2300Mhz")),
    )
    .unwrap();
    assert!(card.read().is_err());
    fs::write(card.device.join(OD_ATTR), format!("{OD}{OD_RANGE}")).unwrap();
    fs::write(
        card.device.join(FAN_ATTR),
        format!("{FAN}{}", FAN_RANGE.replace("0% 100%", "0% 90%")),
    )
    .unwrap();
    assert!(card.read().is_err());
}

#[test]
fn denied_clock_table_leaves_fan_telemetry_available_on_an_unprivileged_runner() {
    let mut card = Fixture::new();
    let path = card.device.join(OD_ATTR);
    fs::set_permissions(&path, Permissions::from_mode(0o000)).unwrap();
    match File::open(&path) {
        Err(error) => assert_eq!(error.kind(), io::ErrorKind::PermissionDenied),
        Ok(_) => {
            eprintln!("mode 000 was readable; permission denial requires an unprivileged runner");
            return;
        }
    }
    assert_eq!(card.read().unwrap_err().kind, ErrorKind::Permission);
    let batch = card.observe();
    let offset = batch
        .readings
        .iter()
        .find(|r| r.key.metric == "configured_voltage_offset")
        .unwrap();
    assert_eq!(offset.status, SampleStatus::PermissionDenied);
    assert_eq!(
        (offset.value, offset.collected_at_mono_ns, offset.sample_seq),
        (None, None, None)
    );
    assert_values(
        &batch,
        "configured_fan_duty",
        "%",
        &[11.0, 21.0, 44.0, 62.0, 94.0],
    );
}

#[test]
fn rdna3_and_rdna4_overdrive_mclk_sclk_offset_fan_temp_and_fan_ctrl_siblings() {
    let mut card = Fixture::new();
    let fan_ctrl = card.device.join("gpu_od/fan_ctrl");

    // RDNA4-style pp_od_clk_voltage with OD_SCLK_OFFSET + OD_MCLK + indexed OD_VDDGFX_OFFSET,
    // plus FAN_CURVE(temp) and all six read-only gpu_od/fan_ctrl/* siblings.
    let rdna4_od = "OD_SCLK_OFFSET:\n0: +150 MHz\nOD_MCLK:\n0: 97 Mhz\n1: 1250 MHz\nOD_VDDGFX_OFFSET:\n0: -35 mv\nOD_RANGE:\nSCLK_OFFSET: -500MHz 1000MHz\nMCLK: 97Mhz 1500MHz\nVDDGFX_OFFSET: -200mV 0mV\n";
    let rdna4_fan = "OD_FAN_CURVE:\n0: 30°C 20%\n1: 45 °C 35 %\n2: 60C 55%\n3: 75C 75%\n4: 90C 100%\nOD_RANGE:\nFAN_CURVE(temp): 25°C 100°C\nFAN_CURVE(fan speed): 15% 100%\n";
    fs::write(card.device.join(OD_ATTR), rdna4_od).unwrap();
    fs::write(card.device.join(FAN_ATTR), rdna4_fan).unwrap();
    fs::write(
        fan_ctrl.join("fan_zero_rpm_enable"),
        "FAN_ZERO_RPM_ENABLE:\n1\nOD_RANGE:\nZERO_RPM_ENABLE: 0 1\n",
    )
    .unwrap();
    fs::write(
        fan_ctrl.join("fan_zero_rpm_stop_temperature"),
        "FAN_ZERO_RPM_STOP_TEMPERATURE:\n50C\nOD_RANGE:\nZERO_RPM_STOP_TEMPERATURE: 40C 100C\n",
    )
    .unwrap();
    fs::write(
        fan_ctrl.join("fan_minimum_pwm"),
        "FAN_MINIMUM_PWM:\n20\nOD_RANGE:\nMINIMUM_PWM: 15 100\n",
    )
    .unwrap();
    fs::write(
        fan_ctrl.join("fan_target_temperature"),
        "FAN_TARGET_TEMPERATURE:\n85\nOD_RANGE:\nTARGET_TEMPERATURE: 60 105\n",
    )
    .unwrap();
    fs::write(
        fan_ctrl.join("acoustic_limit_rpm_threshold"),
        "OD_ACOUSTIC_LIMIT:\n2800 RPM\nOD_RANGE:\nACOUSTIC_LIMIT: 500 RPM 3200 RPM\n",
    )
    .unwrap();
    fs::write(
        fan_ctrl.join("acoustic_target_rpm_threshold"),
        "OD_ACOUSTIC_TARGET:\n2100\nOD_RANGE:\nACOUSTIC_TARGET: 500 3200\n",
    )
    .unwrap();

    // Without absolute OD_SCLK, AmdTuningState stays Unsupported rather than fabricating endpoints.
    assert_eq!(card.read().unwrap_err().kind, ErrorKind::Unsupported);
    let batch = card.observe();
    for (metric, unit, val) in [
        ("configured_core_clock_offset", "MHz", 150.0),
        ("core_clock_offset_range_min", "MHz", -500.0),
        ("core_clock_offset_range_max", "MHz", 1000.0),
        ("configured_memory_min_clock", "MHz", 97.0),
        ("configured_memory_max_clock", "MHz", 1250.0),
        ("memory_clock_range_min", "MHz", 97.0),
        ("memory_clock_range_max", "MHz", 1500.0),
        ("configured_voltage_offset", "mV", -35.0),
        ("fan_temperature_range_min", "C", 25.0),
        ("fan_temperature_range_max", "C", 100.0),
        ("fan_zero_rpm_enable", "bool", 1.0),
        ("fan_zero_rpm_stop_temperature", "C", 50.0),
        ("fan_zero_rpm_stop_temperature_range_min", "C", 40.0),
        ("fan_zero_rpm_stop_temperature_range_max", "C", 100.0),
        ("fan_minimum_pwm", "%", 20.0),
        ("fan_minimum_pwm_range_min", "%", 15.0),
        ("fan_minimum_pwm_range_max", "%", 100.0),
        ("fan_target_temperature", "C", 85.0),
        ("fan_target_temperature_range_min", "C", 60.0),
        ("fan_target_temperature_range_max", "C", 105.0),
        ("acoustic_limit_rpm_threshold", "RPM", 2800.0),
        ("acoustic_limit_rpm_threshold_range_min", "RPM", 500.0),
        ("acoustic_limit_rpm_threshold_range_max", "RPM", 3200.0),
        ("acoustic_target_rpm_threshold", "RPM", 2100.0),
        ("acoustic_target_rpm_threshold_range_min", "RPM", 500.0),
        ("acoustic_target_rpm_threshold_range_max", "RPM", 3200.0),
    ] {
        assert_values(&batch, metric, unit, &[val]);
    }
    assert!(batch.readings.iter().any(|r| {
        r.key.metric == "fan_temperature_range_min"
            && r.key.channel_id == "gpu_od/fan_ctrl/fan_curve#OD_RANGE/FAN_CURVE(temp)"
    }));

    // Per-file isolation on gpu_od/fan_ctrl/*: remove one, corrupt another, deny a third (if DAC active).
    fs::remove_file(fan_ctrl.join("fan_zero_rpm_stop_temperature")).unwrap();
    fs::write(fan_ctrl.join("fan_minimum_pwm"), "FAN_MINIMUM_PWM:\n105\n").unwrap();
    let denied_path = fan_ctrl.join("fan_target_temperature");
    fs::set_permissions(&denied_path, Permissions::from_mode(0o000)).unwrap();
    let dac_enforced = File::open(&denied_path).is_err();
    let partial = card.observe();
    let status_of = |metric: &str| {
        partial
            .readings
            .iter()
            .find(|r| r.key.metric == metric)
            .unwrap_or_else(|| panic!("missing {metric}"))
            .status
    };
    assert_eq!(
        status_of("fan_zero_rpm_stop_temperature"),
        SampleStatus::Unsupported
    );
    assert_eq!(status_of("fan_minimum_pwm"), SampleStatus::Unavailable);
    if dac_enforced {
        assert_eq!(
            status_of("fan_target_temperature"),
            SampleStatus::PermissionDenied
        );
    }
    assert_values(&partial, "fan_zero_rpm_enable", "bool", &[1.0]);
    assert_values(&partial, "acoustic_limit_rpm_threshold", "RPM", &[2800.0]);
    fs::set_permissions(&denied_path, Permissions::from_mode(0o644)).unwrap();
}

#[test]
fn stock_rdna3_unprogrammed_all_zero_fan_curve_and_edge_cases() {
    let mut card = Fixture::new();
    let stock_zero_fan = "OD_FAN_CURVE:\n0: 0C 0%\n1: 0C 0%\n2: 0C 0%\n3: 0C 0%\n4: 0C 0%\nOD_RANGE:\nFAN_CURVE(hotspot temp): 25C 100C\nFAN_CURVE(fan speed): 20% 100%\n";
    fs::write(card.device.join(FAN_ATTR), stock_zero_fan).unwrap();
    assert_eq!(card.read().unwrap_err().kind, ErrorKind::Readback);
    let batch = card.observe();
    assert_values(&batch, "configured_core_min_clock", "MHz", &[500.0]);
    assert_values(&batch, "configured_core_max_clock", "MHz", &[2400.0]);
    assert_values(&batch, "configured_voltage_offset", "mV", &[-25.0]);
    assert_values(&batch, "fan_temperature_range_min", "C", &[25.0]);
    assert_values(&batch, "fan_temperature_range_max", "C", &[100.0]);
    assert_values(&batch, "fan_duty_range_min", "%", &[20.0]);
    assert_values(&batch, "fan_duty_range_max", "%", &[100.0]);
    let count = batch
        .readings
        .iter()
        .find(|r| r.key.metric == "fan_curve_point_count")
        .unwrap();
    assert_eq!(count.status, SampleStatus::Unavailable);
    assert_eq!(count.value, None);
    assert!(batch.readings.iter().all(|r| !matches!(
        r.key.metric.as_str(),
        "configured_fan_temperature" | "configured_fan_duty"
    )));

    // Malformed-table edge cases: trailing tokens, inverted/negative SCLK, >32 fan points, >100% duty,
    // duplicate OD_RANGE sections/keys, and reversed range bounds.
    let malformed_od = "OD_SCLK:\n0: 2500Mhz\n1: 500Mhz\nOD_MCLK:\n0: -50Mhz\n1: 1200Mhz\nOD_VDDGFX_OFFSET:\n+15mV extra\nOD_RANGE:\nSCLK: 2900Mhz 450Mhz\nMCLK: 100Mhz 200Mhz\nMCLK: 100Mhz 300Mhz\nOD_RANGE:\nVDDGFX_OFFSET: -100mV 0mV\n";
    let mut thirty_three = String::from("OD_FAN_CURVE:\n");
    for i in 0..33 {
        thirty_three.push_str(&format!("{i}: {}C {}%\n", 20 + i, 10 + i));
    }
    fs::write(card.device.join(OD_ATTR), malformed_od).unwrap();
    fs::write(card.device.join(FAN_ATTR), &thirty_three).unwrap();
    assert!(card.read().is_err());
    let edge = card.observe();
    let status_of = |metric: &str| {
        edge.readings
            .iter()
            .find(|r| r.key.metric == metric)
            .unwrap_or_else(|| panic!("missing {metric}"))
            .status
    };
    assert_eq!(
        status_of("configured_core_min_clock"),
        SampleStatus::Unavailable
    );
    assert_eq!(
        status_of("configured_memory_min_clock"),
        SampleStatus::Unavailable
    );
    assert_eq!(
        status_of("configured_voltage_offset"),
        SampleStatus::Unavailable
    );
    assert_eq!(status_of("core_clock_range_min"), SampleStatus::Unavailable);
    assert_eq!(
        status_of("memory_clock_range_min"),
        SampleStatus::Unavailable
    );
    assert_eq!(
        status_of("voltage_offset_range_min"),
        SampleStatus::Unavailable
    );
    assert_eq!(
        status_of("fan_curve_point_count"),
        SampleStatus::Unsupported
    );

    // Duty > 100% and duplicate FAN_CURVE(temp) + FAN_CURVE(hotspot temp) both map to Unavailable.
    let over_duty = "OD_FAN_CURVE:\n0: 30C 101%\nOD_RANGE:\nFAN_CURVE(temp): 20C 100C\nFAN_CURVE(hotspot temp): 20C 100C\n";
    fs::write(card.device.join(FAN_ATTR), over_duty).unwrap();
    let bad_fan = card.observe();
    for metric in ["fan_curve_point_count", "fan_temperature_range_min"] {
        let r = bad_fan
            .readings
            .iter()
            .find(|r| r.key.metric == metric)
            .unwrap();
        assert_eq!(r.status, SampleStatus::Unavailable, "{metric}");
        assert_eq!(r.value, None, "{metric}");
    }
}
