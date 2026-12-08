use isg_plugin_sdk::verify_hid_replay;
use isg_sim::passive_hid::{write_capture, HidScenario};

#[test]
fn standard_streams_match_the_published_fixtures_and_the_sdk_replays_each_alarm() {
    for (scenario, fixture, alarm, disconnected) in [
        (
            HidScenario::Normal,
            include_bytes!("../fixtures/hid/normal.jsonl").as_slice(),
            false,
            false,
        ),
        (
            HidScenario::SinglePinOvercurrent,
            include_bytes!("../fixtures/hid/single-pin-overcurrent.jsonl").as_slice(),
            true,
            false,
        ),
        (
            HidScenario::SixPinImbalance,
            include_bytes!("../fixtures/hid/six-pin-imbalance.jsonl").as_slice(),
            true,
            false,
        ),
        (
            HidScenario::Disconnect,
            include_bytes!("../fixtures/hid/disconnect.jsonl").as_slice(),
            false,
            true,
        ),
    ] {
        let mut generated = Vec::new();
        write_capture(scenario, &mut generated).unwrap();
        // A Windows checkout may use CRLF; each captured JSON record must be identical.
        assert_eq!(
            std::str::from_utf8(&generated)
                .unwrap()
                .lines()
                .collect::<Vec<_>>(),
            std::str::from_utf8(fixture)
                .unwrap()
                .lines()
                .collect::<Vec<_>>()
        );
        let report = verify_hid_replay(generated.as_slice()).unwrap();
        let end = report.events.last().unwrap();
        assert_eq!(end.connected, !disconnected);
        let c = &end.connectors[0];
        assert_eq!(c.software_alarm, Some(alarm));
        assert_eq!(c.firmware_alarm, Some(false));
        assert_eq!(c.currents_stale, disconnected);
        assert_eq!(c.current_at_mono_ns, Some(100_000_000));
        assert_eq!(c.firmware_at_mono_ns, Some(0));
        assert_eq!(end.connectors[1].software_alarm, Some(false));
    }
}
