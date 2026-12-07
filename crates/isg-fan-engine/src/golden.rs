use super::*;
use isg_protocol::FanPoint;
use serde::Deserialize;
use serde_json::{json, Value};
use std::collections::BTreeMap;

#[derive(Deserialize)]
struct Suite {
    schema_version: u32,
    suite: String,
    cases: Vec<Case>,
}

#[derive(Deserialize)]
struct Case {
    id: String,
    operation: String,
    input: Value,
    expected: Value,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CurveInput {
    points: Vec<[f64; 2]>,
    mode: FanMode,
    query_c: Vec<f64>,
}

#[derive(Debug, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
struct CurveOutput {
    raw_pct: Vec<Option<f64>>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct TickInput {
    mode: String,
    lower_pct: u8,
    upper_pct: u8,
    zero_override: bool,
    force_each: bool,
    channels: Vec<Channel>,
    events: Vec<Event>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Channel {
    enabled: bool,
    points: Vec<[f64; 2]>,
    mode: FanMode,
    hysteresis_c: f64,
    cache: (Option<u8>, f64),
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Event {
    temp_c: f64,
    force: bool,
    driver_ok: bool,
}

#[derive(Debug, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
struct TickOutput {
    history: Vec<Row>,
}

#[derive(Debug, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
struct Row {
    requests: Vec<Value>,
    cache: Vec<(Option<u8>, f64)>,
}

fn points(input: Vec<[f64; 2]>) -> Vec<FanPoint> {
    input
        .into_iter()
        .map(|[temp_c, percent]| FanPoint { temp_c, percent })
        .collect()
}

fn caps(index: u32, min_percent: u8, max_percent: u8) -> FanCaps {
    FanCaps {
        index,
        min_percent,
        max_percent,
        manual: true,
        restore_auto: true,
    }
}

fn run_curve(input: CurveInput) -> CurveOutput {
    let policy = FanPolicy {
        nodes: points(input.points),
        mode: input.mode,
        hysteresis_c: 0.0,
        interval_ms: DEFAULT_INTERVAL_MS,
        force_refresh: false,
        zero_auto: false,
    };
    let controller = FanController::new(policy, caps(0, 0, 0)).unwrap();
    let raw_pct = input
        .query_c
        .into_iter()
        .map(|t| controller.raw_percent(t).unwrap())
        .collect();
    CurveOutput { raw_pct }
}

/// Observe requests on the receiving side, including ones rejected before a
/// hardware change. Only accepted writes change this test driver's targets.
#[derive(Default)]
struct Driver {
    requests: Vec<Value>,
    targets: BTreeMap<u32, Option<u8>>,
}

impl Driver {
    fn submit(&mut self, request: &FanDispatch, accept: bool) -> IsgResult<()> {
        self.requests.push(match request.percent {
            Some(percent) => json!(["duty", request.indices, percent]),
            None => json!(["auto", request.indices]),
        });
        if !accept {
            return Err(IsgError::new(
                ErrorKind::Permission,
                "injected fan write rejection",
            ));
        }
        for setting in request.settings() {
            let Setting::Fan { index, percent } = setting else {
                panic!("unexpected fan operation")
            };
            self.targets.insert(index, percent);
        }
        Ok(())
    }
}

fn run_ticks(input: TickInput) -> TickOutput {
    let mode = match input.mode.as_str() {
        "sync" => FanControlMode::Synchronized,
        "independent" => FanControlMode::Independent,
        other => panic!("unknown fan control mode {other}"),
    };
    let channels = input
        .channels
        .into_iter()
        .enumerate()
        .map(|(index, ch)| {
            let policy = FanPolicy {
                nodes: points(ch.points),
                mode: ch.mode,
                hysteresis_c: ch.hysteresis_c,
                interval_ms: DEFAULT_INTERVAL_MS,
                force_refresh: input.force_each,
                zero_auto: input.zero_override,
            };
            let mut controller =
                FanController::new(policy, caps(index as u32, input.lower_pct, input.upper_pct))
                    .unwrap();
            (controller.last_percent, controller.latched_temp_c) = ch.cache;
            (ch.enabled, controller)
        })
        .collect();
    let mut group = FanGroup::new(mode, channels).unwrap();
    let mut driver = Driver::default();
    let mut history = Vec::new();
    for (i, event) in input.events.into_iter().enumerate() {
        let now_ns = i as u64 * DEFAULT_INTERVAL_MS * NS_PER_MS;
        for request in group.tick(event.temp_c, now_ns, event.force).unwrap() {
            assert_eq!(
                driver.submit(&request, event.driver_ok).is_ok(),
                event.driver_ok
            );
        }
        history.push(Row {
            requests: std::mem::take(&mut driver.requests),
            cache: group.request_caches().collect(),
        });
    }
    TickOutput { history }
}

#[test]
fn replay_all_fan_vectors() {
    let suite: Suite = serde_json::from_str(include_str!(
        "../../../docs/discovery/deep/vectors/fan.json"
    ))
    .unwrap();
    assert_eq!(
        (
            suite.schema_version,
            suite.suite.as_str(),
            suite.cases.len()
        ),
        (1, "fan", 14)
    );
    for case in suite.cases {
        match case.operation.as_str() {
            "curve" => {
                let actual = run_curve(serde_json::from_value(case.input).unwrap());
                let expected: CurveOutput = serde_json::from_value(case.expected).unwrap();
                assert_eq!(actual, expected, "{}", case.id);
            }
            "ticks" => {
                let actual = run_ticks(serde_json::from_value(case.input).unwrap());
                let expected: TickOutput = serde_json::from_value(case.expected).unwrap();
                assert_eq!(actual, expected, "{}", case.id);
            }
            unknown => panic!("unknown fan operation {unknown}"),
        }
        println!("passed {}", case.id);
    }
}
