//! Replay the public observations separately from the Linux device control path.
//! The operation receives only the basis and inputs. Expected JSON is compared
//! after the entire operation has run.

use super::*;
use serde::de::DeserializeOwned;
use serde::Deserialize;
use serde_json::{json, Value};

const SUITE: &str = include_str!("../../../docs/discovery/deep/vectors/safeguard.json");

#[derive(Deserialize)]
struct Suite {
    schema_version: u32,
    suite: String,
    cases: Vec<Vector>,
}

#[derive(Deserialize)]
struct Vector {
    id: String,
    basis: String,
    operation: String,
    input: Value,
    expected: Value,
}

fn parse<T: DeserializeOwned>(value: Value) -> T {
    serde_json::from_value(value).unwrap()
}

fn number(value: f64) -> Value {
    if value.fract() == 0.0 {
        json!(value as i64)
    } else {
        json!(value)
    }
}

type Port = [Option<f64>; 6];

fn milliamps(value: f64) -> u32 {
    let ma = value * 1000.0;
    assert!(ma.is_finite() && (0.0..=f64::from(u32::MAX)).contains(&ma));
    assert!((ma - ma.round()).abs() < 1e-9);
    ma.round() as u32
}

#[derive(Deserialize)]
struct Thresholds {
    pin_limit_a: f64,
    spread_limit_a: f64,
}

impl Thresholds {
    fn alarm(&self, port: &Port) -> u8 {
        u8::from(pin_alarm(
            &port.map(|a| a.map(milliamps)),
            milliamps(self.pin_limit_a),
            milliamps(self.spread_limit_a),
        ))
    }
}

#[derive(Deserialize)]
struct PinInput {
    #[serde(flatten)]
    thresholds: Thresholds,
    ports_a: Vec<Port>,
}

fn pins(input: PinInput) -> Value {
    json!({ "alarm": input.ports_a.iter().map(|p| input.thresholds.alarm(p)).collect::<Vec<_>>() })
}

#[derive(Deserialize)]
struct HidCache {
    timestamp_ms: u64,
    pins_a: Vec<Port>,
    firmware: Vec<i32>,
}

#[derive(Deserialize)]
struct HidEvent {
    at_ms: u64,
    pins_a: Option<Vec<Port>>,
    firmware: Option<Vec<i32>>,
}

#[derive(Deserialize)]
struct HidInput {
    mode: AlarmSource,
    #[serde(flatten)]
    thresholds: Thresholds,
    initial: HidCache,
    events: Vec<HidEvent>,
}

fn observed_hid(input: HidInput) -> Value {
    let mut cache = input.initial;
    let mut frames = Vec::new();
    for event in input.events {
        let mut queries = Vec::new();
        if event.at_ms != cache.timestamp_ms {
            cache.timestamp_ms = event.at_ms;
            queries.push("telemetry");
            if let Some(pins) = event.pins_a {
                cache.pins_a = pins;
                if input.mode == AlarmSource::Firmware {
                    queries.push("firmware");
                    if let Some(flags) = event.firmware {
                        cache.firmware = flags;
                    }
                }
            }
        }
        let first: Vec<_> = cache
            .pins_a
            .iter()
            .map(|port| port[0].map(number))
            .collect();
        let alarm: Vec<_> = match input.mode {
            AlarmSource::Firmware => cache.firmware.iter().map(|&v| u8::from(v != 0)).collect(),
            AlarmSource::Software => cache
                .pins_a
                .iter()
                .map(|p| input.thresholds.alarm(p))
                .collect(),
            AlarmSource::Either => panic!("the observed plugin selects one alarm source"),
        };
        frames.push(json!({ "queries": queries, "first_pin_a": first, "alarm": alarm }));
    }
    json!({ "frames": frames })
}

fn guard(ttl_ms: u64) -> Safeguard {
    Safeguard::new(SafeguardPolicy {
        connector: "c0".into(),
        source: AlarmSource::Firmware,
        pin_limit_ma: 12_000,
        spread_limit_ma: 5_500,
        hold_ms: 0,
        recovery_ms: 0,
        ttl_ms,
        average_four: false,
    })
    .unwrap()
}

#[derive(Deserialize)]
struct Capture(Option<u32>, Option<u64>, bool);

impl Capture {
    fn read(&mut self, operation: &[Value], at_ms: u64) {
        match operation[0].as_str().unwrap() {
            "ok" => *self = Self(Some(parse(operation[1].clone())), Some(at_ms), false),
            "error" => self.2 = true,
            "reuse" => (),
            other => panic!("unknown capture operation {other}"),
        }
    }

    fn at_ns(&self) -> Option<u64> {
        self.1.map(|time| milliseconds(time).unwrap())
    }
}

#[derive(Deserialize)]
struct Captures {
    current: Capture,
    firmware: Capture,
}
#[derive(Deserialize)]
struct CaptureEvent {
    at_ms: u64,
    current: Vec<Value>,
    firmware: Vec<Value>,
}
#[derive(Deserialize)]
struct FreshInput {
    ttl_ms: u64,
    initial: Captures,
    events: Vec<CaptureEvent>,
}

fn freshness(input: FreshInput) -> Value {
    let mut captures = input.initial;
    let mut guard = guard(input.ttl_ms);
    let caps = PowerCaps {
        min_mw: 100,
        default_mw: 200,
        max_mw: 300,
        step_mw: Some(1),
    };
    let mut frames = Vec::new();
    for event in input.events {
        captures.current.read(&event.current, event.at_ms);
        captures.firmware.read(&event.firmware, event.at_ms);
        let frame = PsuFrame {
            connector: "c0".into(),
            pins_ma: [captures.current.0.map(|a| a * 1000); 6],
            currents_at_ns: captures.current.at_ns(),
            currents_stale: captures.current.2,
            firmware_alarm: captures.firmware.0.map(|v| v != 0),
            alarm_at_ns: captures.firmware.at_ns(),
            alarm_stale: captures.firmware.2,
        };
        let now = milliseconds(event.at_ms).unwrap();
        guard.observe(&frame, now, &caps, 200).unwrap();
        let current = guard.currents.sample.as_ref();
        let firmware = guard.firmware.sample.as_ref();
        frames.push(json!({
            "current": [current.and_then(|(_, pins)| pins[0]).map(|ma| ma / 1000),
                current.map(|(t, _)| t / NS_PER_MS), guard.currents.usable(now, guard.ttl_ns).is_none()],
            "firmware": [firmware.map(|(_, flag)| u8::from(*flag)), firmware.map(|(t, _)| t / NS_PER_MS),
                guard.firmware.usable(now, guard.ttl_ns).is_none()],
            "usable_alarm": guard.signal(now).map(|s| u8::from(s.alarm))
        }));
    }
    json!({ "frames": frames })
}

#[derive(Deserialize)]
struct HostEvent {
    at_ms: u64,
    sample: Option<f64>,
    launch_ok: bool,
}
#[derive(Deserialize)]
struct HostInput {
    filter: String,
    initial_window: Vec<f64>,
    initial_value: f64,
    delay_ms: u64,
    high_threshold: f64,
    events: Vec<HostEvent>,
}

fn observed_host(input: HostInput) -> Value {
    let mut window = Window::default();
    for sample in input.initial_window {
        window.push(sample);
    }
    let mut value = input.initial_value;
    let mut episode = Episode::default();
    let mut monitored = Vec::new();
    let mut attempts = Vec::new();
    for event in input.events {
        if let Some(sample) = event.sample {
            window.push(sample);
            value = match input.filter.as_str() {
                "off" => sample,
                "mean4" => window.mean(),
                other => panic!("unknown filter {other}"),
            };
        }
        monitored.push(number(value));
        if episode.check(
            value >= input.high_threshold,
            event.at_ms,
            input.delay_ms,
            0,
        ) {
            attempts.push((event.at_ms, event.launch_ok));
        }
    }
    json!({ "monitored": monitored, "attempts": attempts })
}

#[derive(Deserialize)]
struct Limit {
    unit: String,
    min: i32,
    max: i32,
    current: Option<i32>,
    capable: bool,
}
#[derive(Deserialize)]
struct PowerInput {
    limits: Vec<Limit>,
}

fn power(basis: &str, input: PowerInput) -> Value {
    let mut outcomes = Vec::new();
    for row in input.limits {
        let seed = if row.min < 0 { -25 } else { 75 };
        let candidate = row.capable.then_some(row.min.max(seed));
        let field_target = match basis {
            "observed" => candidate.filter(|&value| value <= row.max),
            "isg" => row.current.filter(|_| row.capable).and_then(|current| {
                // Convert percentage points to an absolute synthetic GPU domain.
                // The public production path obtains a strictly lower mW setting.
                let origin = match row.unit.as_str() {
                    "pct" => 0,
                    "pp" => 100,
                    unit => panic!("unknown power unit {unit}"),
                };
                let mw = |v: i32| u32::try_from(v + origin).unwrap() * 1000;
                let caps = PowerCaps {
                    min_mw: mw(row.min),
                    max_mw: mw(row.max),
                    default_mw: 100_000,
                    step_mw: Some(1000),
                };
                let frame = PsuFrame {
                    connector: "c0".into(),
                    pins_ma: [None; 6],
                    currents_at_ns: None,
                    currents_stale: true,
                    firmware_alarm: Some(true),
                    alarm_at_ns: Some(0),
                    alarm_stale: false,
                };
                guard(100)
                    .observe(&frame, 0, &caps, mw(current))
                    .unwrap()
                    .map(|v| (v / 1000) as i32 - origin)
            }),
            other => panic!("unknown power basis {other}"),
        };
        outcomes.push(json!({ "candidate": candidate, "field_target": field_target }));
    }
    json!({ "outcomes": outcomes })
}

fn run(operation: &str, basis: &str, input: Value) -> Value {
    match (operation, basis) {
        ("pin_alarm", "observed") => pins(parse(input)),
        ("hid", "observed") => observed_hid(parse(input)),
        ("freshness", "isg") => freshness(parse(input)),
        ("host_alarm", "observed") => observed_host(parse(input)),
        ("power_cap", _) => power(basis, parse(input)),
        _ => panic!("unknown safeguard operation {operation}/{basis}"),
    }
}

fn replay(id: &str) {
    let suite: Suite = serde_json::from_str(SUITE).unwrap();
    assert_eq!(
        (
            suite.schema_version,
            suite.suite.as_str(),
            suite.cases.len()
        ),
        (1, "safeguard", 12)
    );
    let vector = suite.cases.into_iter().find(|case| case.id == id).unwrap();
    let actual = run(&vector.operation, &vector.basis, vector.input);
    assert_eq!(actual, vector.expected, "{id}");
}

macro_rules! golden_cases {
    ($($case:ident),+ $(,)?) => { $(#[test] fn $case() { replay(&stringify!($case).replace('_', "-")); })+ };
}

golden_cases!(
    safeguard_strict_thresholds,
    safeguard_over_thresholds,
    safeguard_invalid_pins,
    safeguard_ports_isolated,
    safeguard_firmware_cache,
    safeguard_software_cache,
    safeguard_independent_freshness,
    safeguard_timer_equality_rearm,
    safeguard_timer_reset_before_due,
    safeguard_mean_window_before_timer,
    safeguard_emergency_floor,
    safeguard_never_relax_cap,
);
