#[cfg(target_os = "linux")]
mod common;
#[cfg(target_os = "linux")]
use isg_nvml_hal::GpuBackend;
#[cfg(target_os = "linux")]
use isg_protocol::*;
use isg_sim::scanner::{driver_blackbox, stress, DriverEvent, LibraryInput, LibraryModel};
#[cfg(target_os = "linux")]
use isg_sim::{Effect, Program, Rule, VirtualHardware};
#[cfg(target_os = "linux")]
use isg_telemetry_bus::TelemetryBus;
use serde_json::{json, Value};
#[cfg(target_os = "linux")]
use tempfile::TempDir;

#[cfg(target_os = "linux")]
fn fixture(driver: u32) -> (TempDir, VirtualHardware, PciBdf, PciBdf) {
    let dir = common::private_dir();
    let hw = VirtualHardware::open(dir.path(), "modern-pair", driver).unwrap();
    (
        dir,
        hw,
        "0000:21:00.0".parse().unwrap(),
        "0000:42:00.0".parse().unwrap(),
    )
}
#[cfg(target_os = "linux")]
fn clock(domain: ClockDomain, pstate: u32, mhz: i32) -> Setting {
    Setting::ClockOffset {
        domain,
        pstate,
        mhz,
    }
}
#[cfg(target_os = "linux")]
fn field(s: &Setting) -> Field {
    s.field()
}
fn published_case(id: &str) -> Value {
    let spec = include_str!("../../../docs/discovery/deep/14-virtual-hardware-simulator-spec.md")
        .replace("\r\n", "\n");
    let body = spec
        .split_once("```json\n")
        .unwrap()
        .1
        .split_once("\n```")
        .unwrap()
        .0;
    let suite: Value = serde_json::from_str(body).unwrap();
    suite["cases"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["id"] == id)
        .unwrap()
        .clone()
}

#[test]
#[cfg(target_os = "linux")]
fn bus_trace_replays_the_published_mixed_status_scenario() {
    let case = published_case("sim-mixed-status");
    let (_dir, mut hw, a, _) = fixture(570);
    let mut bus = TelemetryBus::new(1);
    let mut rows = vec![];
    for e in case["input"]["events"].as_array().unwrap() {
        let at = e["at_ms"].as_u64().unwrap();
        let stream = e["stream"].as_str().unwrap();
        hw.program(&a, &Program::At { at_ms: at }).unwrap();
        let (connector, metric) = stream.split_once('.').unwrap();
        match e["event"].as_str().unwrap() {
            "capture" => {
                let (currents_ma, alarm) = if metric == "currents" {
                    (
                        Some(std::array::from_fn(|i| {
                            Some((e["value"][i].as_f64().unwrap() * 1000.0).round() as u32)
                        })),
                        None,
                    )
                } else {
                    (None, Some(e["value"].as_u64().unwrap() != 0))
                };
                hw.program(
                    &a,
                    &Program::HidCapture {
                        connector: connector.into(),
                        currents_ma,
                        alarm,
                    },
                )
                .unwrap();
            }
            "fail" => {
                hw.program(
                    &a,
                    &Program::HidFail {
                        connector: connector.into(),
                        stream: metric.into(),
                        status: serde_json::from_value(e["status"].clone()).unwrap(),
                    },
                )
                .unwrap();
            }
            "observe" => {
                let snapshot = bus.snapshot(at * 1_000_000);
                let s = snapshot
                    .samples
                    .iter()
                    .find(|s| format!("{}.{}", s.key.channel_id, s.key.metric) == stream)
                    .unwrap();
                let measured = s.value.unwrap();
                let integer = measured as u32;
                assert_eq!(
                    measured,
                    f64::from(integer),
                    "this vector reports integer amperes and alarm bits"
                );
                rows.push(json!([
                    at,
                    stream,
                    integer,
                    s.collected_at_mono_ns,
                    s.sample_seq,
                    s.last_status,
                    s.stale
                ]));
                continue;
            }
            v => panic!("unexpected event {v}"),
        }
        for r in hw
            .readings(&a, 1, at * 1_000_000)
            .unwrap()
            .into_iter()
            .filter(|r| r.key.provider == "sim.hid-psu")
        {
            bus.ingest(r, at * 1_000_000).unwrap()
        }
    }
    assert_eq!(json!({"rows":rows}), case["expected"]);
}
#[test]
fn scanner_four_anchors_replays_each_published_result_field() {
    let case = published_case("sim-scanner-four-anchors");
    let input: LibraryInput = serde_json::from_value(case["input"].clone()).unwrap();
    let result = json!(LibraryModel::default().run("gpu-a", &input).unwrap());
    for (key, expected) in case["expected"].as_object().unwrap() {
        assert_eq!(&result[key], expected, "{key}")
    }
    assert_eq!(result["status"], "completed");
}
#[test]
fn scanner_models_load_errors_cancel_and_restore_separately() {
    let case = published_case("sim-scanner-four-anchors");
    let mut input = case["input"].clone();
    input["faults"] = json!({"load_faults":[{"anchor":0,"round":1,"outcome":"fail"},{"anchor":0,"round":2,"outcome":"fail"}],"duplicate_start":true});
    let mut model = LibraryModel::default();
    let r = model
        .run("a", &serde_json::from_value(input.clone()).unwrap())
        .unwrap();
    assert_eq!(r.status, "load_unavailable");
    assert!(r.restored_initial_offsets);
    assert!(r.events.contains(&"duplicate_start_rejected".into()));
    input["faults"] =
        json!({"load_faults":[{"anchor":1,"round":1,"outcome":"cancel"}],"restore_refused":true});
    let r = model
        .run("a", &serde_json::from_value(input.clone()).unwrap())
        .unwrap();
    assert_eq!(r.status, "cancelled");
    assert!(!r.restore_ack);
    assert!(
        r.events.iter().position(|s| s == "cancel_acknowledged")
            < r.events.iter().position(|s| s == "finished")
    );
    input["faults"] = json!({"stuck_readback":true});
    input["max_probe_requests"] = json!(42);
    let r = model
        .run("b", &serde_json::from_value(input.clone()).unwrap())
        .unwrap();
    assert_eq!(r.status, "quantum_unknown");
    input["faults"] = json!({"read_failure_at":3});
    let r = model
        .run("c", &serde_json::from_value(input).unwrap())
        .unwrap();
    assert_eq!(
        (r.phase.as_str(), r.status.as_str()),
        ("measure_quantum", "readback_failed")
    );
    for (success, percent) in [(8, 80), (9, 90), (10, 90)] {
        assert_eq!(
            stress(&(0..10).map(|i| i < success).collect::<Vec<_>>()),
            Some(percent)
        )
    }
    assert_eq!(stress(&[]), None);
    let events:Vec<DriverEvent>=serde_json::from_value(json!([{"event":"start","accepted":true},{"event":"callback","registered":false},
        {"event":"progress","percent":33},{"event":"cancel","accepted":true},{"event":"complete","status":"cancelled","summary":{"vendor":123}}])).unwrap();
    let black = driver_blackbox(&events).unwrap();
    assert_eq!(
        black["events"],
        json!([
            "started",
            "callback_failed",
            "cancel_acknowledged",
            "finished"
        ])
    );
    assert_eq!(black["progress"], json!([33]));
    assert!(black.get("result_offsets_mhz").is_none());
    assert_eq!(black["driver_summary"], json!({"vendor":123}));
}
#[test]
#[cfg(target_os = "linux")]
fn clock_offset_getter_capability_tracks_the_resolved_symbol() {
    let (_legacy_dir, mut legacy, _, _) = fixture(535);
    let key = "nvml.clock_offsets.getter";
    assert_eq!(
        legacy.devices().unwrap()[0].capabilities[key],
        "symbol_missing"
    );

    let (_modern_dir, mut modern, a, b) = fixture(570);
    let getter = "nvmlDeviceGetClockOffsets";
    let probe = |hw: &mut VirtualHardware, expected: &str| {
        let cards = hw.devices().unwrap();
        assert_eq!(cards.len(), 2);
        for device in cards {
            assert_eq!(device.capabilities[key], expected);
        }
    };
    probe(&mut modern, "available");
    modern
        .program(
            &b,
            &Program::Scope {
                field: Field::ClockOffset {
                    domain: ClockDomain::Memory,
                    pstate: 0,
                },
                write: false,
                status: Some(ErrorKind::Permission),
            },
        )
        .unwrap();
    assert_eq!(
        modern
            .read(
                &b,
                &Field::ClockOffset {
                    domain: ClockDomain::Memory,
                    pstate: 0
                }
            )
            .unwrap_err()
            .kind,
        ErrorKind::Permission
    );
    probe(&mut modern, "available");
    modern
        .inject(
            &a,
            &SimFault::DropSymbol {
                name: getter.into(),
            },
        )
        .unwrap();
    probe(&mut modern, "symbol_missing");
    modern
        .inject(
            &a,
            &SimFault::RestoreSymbol {
                name: getter.into(),
            },
        )
        .unwrap();
    probe(&mut modern, "available");
}

#[test]
#[cfg(target_os = "linux")]
fn profiles_resolve_symbols_before_calls_and_scope_queries() {
    for (driver, version) in [
        (535, "535.104.05"),
        (570, "570.86.16"),
        (590, "590.48.01"),
        (620, "620.85.02"),
    ] {
        let (_d, mut hw, a, b) = fixture(driver);
        let caps = hw.devices().unwrap();
        assert_eq!(caps[0].driver, version);
        assert_eq!(caps.len(), if driver == 535 { 1 } else { 2 });
        assert!(hw.inspect()["writes"].as_array().unwrap().is_empty());
        let c = clock(ClockDomain::Memory, 0, 100);
        if driver == 535 {
            assert!(caps[0]
                .offsets
                .iter()
                .all(|o| o.pstate == u32::MAX && o.api == OffsetApi::LegacyVfOffset));
            assert_eq!(hw.write(&a, &c).unwrap_err().kind, ErrorKind::Unsupported);
            hw.write(&a, &clock(ClockDomain::Memory, u32::MAX, 100))
                .unwrap();
            continue;
        }
        hw.inject(
            &b,
            &SimFault::DropSymbol {
                name: "nvmlDeviceSetClockOffsets".into(),
            },
        )
        .unwrap();
        assert!(hw
            .write(&b, &c)
            .unwrap_err()
            .message
            .contains("symbol_missing"));
        assert_eq!(hw.inspect()["writes"][0]["called"], false);
        hw.inject(
            &b,
            &SimFault::RestoreSymbol {
                name: "nvmlDeviceSetClockOffsets".into(),
            },
        )
        .unwrap();
        assert_eq!(hw.write(&b, &c).unwrap_err().kind, ErrorKind::Unsupported);
        assert_eq!(hw.inspect()["writes"][1]["called"], true);
        assert_eq!(hw.inspect()["writes"][1]["changed"], false);
        hw.inject(&a, &SimFault::RejectNext { field: field(&c) })
            .unwrap();
        assert_eq!(hw.write(&a, &c).unwrap_err().kind, ErrorKind::Permission);
        assert_eq!(
            hw.read(&b, &field(&c)).unwrap(),
            clock(ClockDomain::Memory, 0, 0)
        );
        hw.program(
            &b,
            &Program::Scope {
                field: c.field(),
                write: true,
                status: None,
            },
        )
        .unwrap();
        hw.write(&b, &c).unwrap();
        assert_eq!(hw.read(&b, &c.field()).unwrap(), c);
        let p2 = clock(ClockDomain::Graphics, 2, 15);
        hw.program(
            &a,
            &Program::Scope {
                field: p2.field(),
                write: true,
                status: None,
            },
        )
        .unwrap();
        assert!(hw
            .devices()
            .unwrap()
            .iter()
            .find(|d| d.identity.bdf == a)
            .unwrap()
            .offsets
            .iter()
            .any(|o| o.pstate == 2));
        hw.write(&a, &p2).unwrap();
        assert_eq!(hw.read(&a, &p2.field()).unwrap(), p2);
    }
}
#[test]
#[cfg(target_os = "linux")]
fn typed_faults_distinguish_ack_read_and_truth() {
    let (dir, mut hw, a, _) = fixture(570);
    let setting = clock(ClockDomain::Graphics, 0, 127);
    let f = setting.field();
    hw.write(&a, &setting).unwrap();
    assert_eq!(
        hw.read(&a, &f).unwrap(),
        clock(ClockDomain::Graphics, 0, 125)
    );
    assert!(hw.write(&a, &clock(ClockDomain::Graphics, 0, 241)).is_err());
    hw.inject(
        &a,
        &SimFault::WrongRead {
            setting: clock(ClockDomain::Graphics, 0, 100),
        },
    )
    .unwrap();
    assert_eq!(
        hw.read(&a, &f).unwrap(),
        clock(ClockDomain::Graphics, 0, 125)
    );
    hw.write(&a, &setting).unwrap();
    assert_eq!(
        hw.read(&a, &f).unwrap(),
        clock(ClockDomain::Graphics, 0, 100)
    );
    assert_eq!(
        hw.read(&a, &f).unwrap(),
        clock(ClockDomain::Graphics, 0, 125)
    );
    hw.inject(&a, &SimFault::ReadbackFailure { field: f.clone() })
        .unwrap();
    hw.write(&a, &setting).unwrap();
    assert_eq!(hw.read(&a, &f).unwrap_err().kind, ErrorKind::Timeout);
    let power = Setting::PowerLimit { mw: 200_000 };
    hw.inject(
        &a,
        &SimFault::CommitDropAck {
            field: Field::PowerLimit,
        },
    )
    .unwrap();
    hw.set_context("try-1");
    assert_eq!(hw.write(&a, &power).unwrap_err().kind, ErrorKind::Timeout);
    assert_eq!(hw.read(&a, &Field::PowerLimit).unwrap(), power);
    let obs = hw.inspect();
    let last = obs["writes"].as_array().unwrap().last().unwrap();
    assert_eq!(last["tx_id"], "try-1");
    assert_eq!(last["changed"], true);
    assert_eq!(last["reply_ns"], Value::Null);
    assert_eq!(last["readback_status"], "ok");
    assert_eq!(
        VirtualHardware::open(dir.path(), "modern-pair", 535)
            .unwrap()
            .read(&a, &Field::PowerLimit)
            .unwrap(),
        power
    );
    let range = Setting::LockedClocks {
        range: Some(ClockRange {
            min_mhz: 900,
            max_mhz: 1800,
        }),
    };
    hw.write(&a, &range).unwrap();
    assert_eq!(
        hw.read(&a, &range.field()).unwrap_err().kind,
        ErrorKind::Unsupported
    );
    hw.inject(&a, &SimFault::LockReadback { available: true })
        .unwrap();
    assert_eq!(hw.read(&a, &range.field()).unwrap(), range);
    assert!(hw
        .write(
            &a,
            &Setting::LockedClocks {
                range: Some(ClockRange {
                    min_mhz: 901,
                    max_mhz: 1800
                })
            }
        )
        .is_err());
}
#[test]
#[cfg(target_os = "linux")]
fn bound_hid_separate_limits_sensor_freshness_and_epochs() {
    let (_d, mut hw, a, b) = fixture(570);
    let id = hw.devices().unwrap()[0].identity.clone();
    hw.inject(&a, &SimFault::ReorderDevices).unwrap();
    assert_eq!(hw.psu(&a, 0).unwrap().unwrap().pins_ma[1], Some(6250));
    assert!(hw.psu(&b, 0).unwrap().is_none());
    hw.inject(
        &a,
        &SimFault::PsuBinding {
            connector: "c1".into(),
            device: Some(b.clone()),
        },
    )
    .unwrap();
    assert_eq!(hw.psu(&b, 0).unwrap().unwrap().connector, "c1");
    hw.inject(&a, &SimFault::EnforcedPower { mw: 180000 })
        .unwrap();
    hw.write(&a, &Setting::PowerLimit { mw: 200000 }).unwrap();
    hw.inject(&a, &SimFault::Temperature { c: 88 }).unwrap();
    hw.inject(&a, &SimFault::Xid { code: 43 }).unwrap();
    hw.program(
        &a,
        &Program::Capture {
            stream: "fan0.mechanical_rpm".into(),
            value: 0.0,
        },
    )
    .unwrap();
    let readings = hw.readings(&a, 1, 0).unwrap();
    for (metric, v) in [
        ("power_limit", 200000.),
        ("enforced_power_limit", 180000.),
        ("power_usage", 120000.),
        ("gpu_temperature", 88.),
        ("xid", 43.),
        ("mechanical_rpm", 0.),
    ] {
        assert!(readings
            .iter()
            .any(|r| r.key.metric == metric && r.value == Some(v)));
    }
    hw.inject(&a, &SimFault::Advance { ms: 200 }).unwrap();
    let r = hw.readings(&a, 1, 200000000).unwrap();
    assert_eq!(
        r.iter()
            .find(|s| s.key.metric == "xid")
            .unwrap()
            .collected_at_mono_ns,
        Some(0)
    );
    assert!(hw.psu(&a, 0).unwrap().unwrap().alarm_stale);
    hw.inject(&a, &SimFault::LoseDevice).unwrap();
    assert_eq!(
        hw.read(&a, &Field::PowerLimit).unwrap_err().kind,
        ErrorKind::DeviceLost
    );
    hw.inject(&a, &SimFault::Reconnect).unwrap();
    assert!(hw.verify_identity(&id).is_err());
    assert!(hw.write(&a, &Setting::PowerLimit { mw: 210000 }).is_err());
    hw.devices().unwrap();
    hw.inject(
        &a,
        &SimFault::ReplaceDevice {
            uuid: "another".into(),
        },
    )
    .unwrap();
    hw.devices().unwrap();
    assert!(hw.psu(&a, 0).unwrap().is_none());
}
#[test]
#[cfg(target_os = "linux")]
fn call_count_conflict_delay_and_unconsumed_rules() {
    let (_d, mut hw, a, _) = fixture(620);
    let rule = Rule {
        device_epoch: 1,
        operation: "set_power_limit".into(),
        field: Field::PowerLimit,
        nth: 2,
        effect: Effect::DelayReply { delay_ms: 30 },
        role: None,
        required: true,
    };
    hw.program(&a, &Program::Rule { rule: rule.clone() })
        .unwrap();
    assert_eq!(
        hw.program(&a, &Program::Rule { rule }).unwrap_err().kind,
        ErrorKind::Conflict
    );
    assert!(hw.program(&a, &Program::AssertRulesConsumed).is_err());
    hw.write(&a, &Setting::PowerLimit { mw: 201000 }).unwrap();
    assert_eq!(
        hw.write(&a, &Setting::PowerLimit { mw: 202000 })
            .unwrap_err()
            .kind,
        ErrorKind::Timeout
    );
    hw.program(&a, &Program::AssertRulesConsumed).unwrap();
    assert_eq!(
        hw.read(&a, &Field::PowerLimit).unwrap(),
        Setting::PowerLimit { mw: 201000 }
    );
    assert_eq!(hw.inspect()["writes"][1]["reply_ns"], 30000000);
    assert!(hw.inspect()["late_replies"][0]["reason"].is_null());
    hw.inject(&a, &SimFault::LoseDevice).unwrap();
    hw.inject(&a, &SimFault::Reconnect).unwrap();
    hw.program(&a, &Program::At { at_ms: 30 }).unwrap();
    assert_eq!(
        hw.inspect()["late_replies"][0]["reason"],
        "old_device_epoch"
    );
}

#[test]
#[cfg(target_os = "linux")]
fn hid_report_validation_preserves_successful_source_time_and_separate_firmware_state() {
    use isg_sim::{HidPacket, HidReport};
    let (_d, mut hw, a, _) = fixture(570);
    let packet = |seq, at, pins| {
        Program::HidReport(HidPacket {
            serial: "SIM-PSU-A".into(),
            provider_epoch: 1,
            connector: "c0".into(),
            seq,
            collected_at_ms: at,
            report: HidReport::Currents { pins_ma: pins },
        })
    };
    hw.program(&a, &packet(1, 0, vec![Some(0); 6])).unwrap();
    hw.program(
        &a,
        &Program::HidCapture {
            connector: "c0".into(),
            currents_ma: None,
            alarm: Some(true),
        },
    )
    .unwrap();
    hw.program(&a, &Program::At { at_ms: 40 }).unwrap();
    assert!(hw.program(&a, &packet(2, 40, vec![Some(0); 4])).is_err());
    assert!(hw.psu(&a, 0).unwrap().unwrap().currents_stale);
    hw.program(&a, &Program::At { at_ms: 60 }).unwrap();
    hw.program(&a, &packet(1, 0, vec![Some(0); 6])).unwrap();
    let stale = hw.psu(&a, 0).unwrap().unwrap();
    assert!(stale.currents_stale);
    assert!(!stale.alarm_stale);
    assert_eq!(stale.currents_at_ns, Some(0));
    hw.program(&a, &Program::At { at_ms: 80 }).unwrap();
    hw.program(&a, &packet(2, 80, vec![Some(0); 6])).unwrap();
    let r = hw
        .readings(&a, 1, 0)
        .unwrap()
        .into_iter()
        .find(|r| r.key.channel_id == "c0.pin1")
        .unwrap();
    assert_eq!(
        (r.value, r.sample_seq, r.collected_at_mono_ns),
        (Some(0.0), Some(2), Some(80_000_000))
    );
    hw.program(&a, &Program::PsuOnline { online: false })
        .unwrap();
    hw.program(&a, &Program::PsuOnline { online: true })
        .unwrap();
    assert_eq!(
        hw.program(&a, &packet(3, 80, vec![Some(5); 6]))
            .unwrap_err()
            .kind,
        ErrorKind::Stale
    );
    let r = hw
        .readings(&a, 2, 0)
        .unwrap()
        .into_iter()
        .find(|r| r.key.channel_id == "c0.pin1")
        .unwrap();
    assert_eq!((r.value, r.sample_seq), (None, None));
}

#[test]
#[cfg(target_os = "linux")]
fn compact_public_rule_and_initialization_failures_are_distinct() {
    let (_d, mut hw, a, _) = fixture(620);
    let (device,event)=isg_sim::parse_event(json!({"device":"gpu-a","device_epoch":1,"operation":"set_power_limit","nth":1,"effect":"commit_drop_ack"})).unwrap();
    assert_eq!(device.as_deref(), Some("gpu-a"));
    hw.program(&a, &event).unwrap();
    assert_eq!(
        hw.write(&a, &Setting::PowerLimit { mw: 170000 })
            .unwrap_err()
            .kind,
        ErrorKind::Timeout
    );
    assert_eq!(
        hw.read(&a, &Field::PowerLimit).unwrap(),
        Setting::PowerLimit { mw: 170000 }
    );
    hw.program(&a, &Program::Library { available: false })
        .unwrap();
    assert_eq!(hw.devices().unwrap_err().kind, ErrorKind::Unavailable);
    hw.program(&a, &Program::Library { available: true })
        .unwrap();
    hw.program(
        &a,
        &Program::Initialization {
            error: Some(ErrorKind::Permission),
        },
    )
    .unwrap();
    assert_eq!(hw.devices().unwrap_err().kind, ErrorKind::Permission);
}
