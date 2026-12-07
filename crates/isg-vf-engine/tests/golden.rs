use isg_protocol::{VfCurve, VfEdit, VfLock, VfPoint};
use isg_vf_engine::{
    decode_rows, drag_mode, edit, edit_in_view, encode_rows, fit_fixed_cap, lookup, prefill,
    LookupMode, MeasuredPoint,
};
use serde::Deserialize;
use serde_json::{json, Value};

#[derive(Deserialize)]
struct Suite {
    schema_version: u32,
    suite: String,
    cases: Vec<Case>,
}

#[derive(Deserialize)]
struct Case {
    id: String,
    #[serde(flatten)]
    run: Operation,
    expected: Value,
}

#[derive(Deserialize)]
#[serde(tag = "operation", content = "input", rename_all = "snake_case")]
enum Operation {
    Capacity {
        initial_count: usize,
        add_count: usize,
    },
    Lookup {
        points: Vec<[f64; 3]>,
        mode: Mode,
        queries_mv: Vec<f64>,
    },
    Edit {
        points: Vec<[f64; 3]>,
        active: usize,
        selection_mv: Option<[f64; 2]>,
        view_mv: [f64; 2],
        bounds_mhz: [f64; 2],
        event: Event,
    },
    Prefill {
        points: Vec<[f64; 3]>,
    },
    Locks {
        points: Vec<[f64; 3]>,
        initial: Value,
        press_indices: Vec<Option<usize>>,
    },
    Decode {
        multiplier: f64,
        rows: Vec<(u32, u32, i32)>,
    },
    Encode {
        multiplier: f64,
        device_rows: Vec<(u32, i32)>,
        edits: Vec<(f64, f64)>,
    },
    Approximate {
        base_mhz: Vec<f64>,
        desired_mhz: Vec<f64>,
        cap_mhz: f64,
        allowed_offsets_mhz: Vec<i32>,
    },
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum Mode {
    Linear,
    Step,
}

#[derive(Deserialize, PartialEq)]
#[serde(rename_all = "snake_case")]
enum Key {
    Alt,
    Shift,
    Ctrl,
}

#[derive(Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
enum Event {
    Drag {
        modifiers: Vec<Key>,
        target_mhz: f64,
    },
    Interpolate {
        other: usize,
    },
    Absolute {
        target_mhz: i32,
    },
    Offset {
        target_mhz: i32,
    },
    Flatten {
        target_mhz: f64,
    },
}

fn curve(points: Vec<[f64; 3]>) -> VfCurve {
    VfCurve {
        points: points
            .into_iter()
            .map(|[mv, base_mhz, offset_mhz]| VfPoint {
                mv,
                base_mhz,
                offset_mhz,
            })
            .collect(),
        ..Default::default()
    }
}

fn frequencies(curve: &VfCurve) -> Vec<f64> {
    curve
        .points
        .iter()
        .map(|p| p.base_mhz + p.offset_mhz)
        .collect()
}

fn lock_state(lock: &VfLock) -> Value {
    match lock {
        VfLock::None => json!(["unlocked"]),
        VfLock::Node { index } => json!(["node", index]),
        VfLock::Frequency { mhz } => json!(["frequency", mhz]),
    }
}

fn parse_lock(input: Value) -> VfLock {
    match input[0].as_str().unwrap() {
        "unlocked" => VfLock::None,
        "node" => VfLock::Node {
            index: serde_json::from_value(input[1].clone()).unwrap(),
        },
        "frequency" => VfLock::Frequency {
            mhz: serde_json::from_value(input[1].clone()).unwrap(),
        },
        other => panic!("unknown initial lock {other}"),
    }
}

// Only the operation and its inputs enter this adapter. No expected value or
// case identifier is available to a production call or used for dispatch.
fn execute(operation: Operation) -> Value {
    match operation {
        Operation::Capacity {
            initial_count,
            add_count,
        } => {
            let mut model = VfCurve::default();
            let mut add = |i: usize| {
                edit(
                    &mut model,
                    &VfEdit::Add {
                        point: VfPoint {
                            mv: i as f64,
                            base_mhz: 1000.0,
                            offset_mhz: 0.0,
                        },
                    },
                )
            };
            for i in 0..initial_count {
                add(i).unwrap();
            }
            let accepted: Vec<_> = (initial_count..initial_count + add_count)
                .map(|i| add(i).is_ok())
                .collect();
            json!({ "accepted": accepted, "count": model.points.len() })
        }
        Operation::Lookup {
            points,
            mode,
            queries_mv,
        } => {
            let curve = curve(points);
            let mode = match mode {
                Mode::Linear => LookupMode::Linear,
                Mode::Step => LookupMode::Step,
            };
            let values: Vec<_> = queries_mv
                .into_iter()
                .map(|mv| lookup(&curve, mv, mode).unwrap())
                .collect();
            json!({ "frequency_mhz": values })
        }
        Operation::Edit {
            points,
            active,
            selection_mv,
            view_mv,
            bounds_mhz,
            event,
        } => {
            let mut curve = curve(points);
            let operation = match event {
                Event::Drag {
                    modifiers,
                    target_mhz,
                } => VfEdit::Drag {
                    index: active,
                    target_mhz,
                    selection_mv,
                    bounds_mhz,
                    mode: drag_mode(
                        modifiers.contains(&Key::Alt),
                        modifiers.contains(&Key::Shift),
                        modifiers.contains(&Key::Ctrl),
                    ),
                },
                Event::Interpolate { other } => VfEdit::Interpolate {
                    from: active,
                    to: other,
                },
                Event::Absolute { target_mhz } => VfEdit::Text {
                    index: active,
                    selection_mv,
                    value_mhz: target_mhz,
                    absolute: true,
                    bounds_mhz,
                },
                Event::Offset { target_mhz } => VfEdit::Text {
                    index: active,
                    selection_mv,
                    value_mhz: target_mhz,
                    absolute: false,
                    bounds_mhz,
                },
                Event::Flatten { target_mhz } => VfEdit::Flatten {
                    selection_mv: selection_mv.unwrap_or([curve.points[active].mv; 2]),
                    target_mhz,
                },
            };
            edit_in_view(&mut curve, &operation, Some(view_mv)).unwrap();
            let offsets: Vec<_> = curve.points.iter().map(|p| p.offset_mhz).collect();
            json!({ "offsets_mhz": offsets, "frequency_mhz": frequencies(&curve) })
        }
        Operation::Prefill { points } => {
            let curve = curve(points);
            let (relative, absolute): (Vec<_>, Vec<_>) =
                curve.points.iter().map(|p| prefill(p).unwrap()).unzip();
            json!({ "relative": relative, "absolute": absolute })
        }
        Operation::Locks {
            points,
            initial,
            press_indices,
        } => {
            let mut curve = curve(points);
            curve.lock = parse_lock(initial);
            let states: Vec<_> = press_indices
                .into_iter()
                .map(|index| {
                    edit(&mut curve, &VfEdit::ToggleLock { index }).unwrap();
                    lock_state(&curve.lock)
                })
                .collect();
            json!({ "states": states })
        }
        Operation::Decode { multiplier, rows } => {
            let measured: Vec<_> = rows
                .into_iter()
                .map(|(voltage_uv, clock_khz, offset_khz)| MeasuredPoint {
                    voltage_uv,
                    clock_khz,
                    offset_khz,
                })
                .collect();
            let curve = decode_rows(&measured, multiplier).unwrap();
            let points: Vec<_> = curve
                .points
                .iter()
                .map(|p| [p.mv, p.base_mhz, p.offset_mhz])
                .collect();
            json!({ "points": points, "frequency_mhz": frequencies(&curve) })
        }
        Operation::Encode {
            multiplier,
            device_rows,
            edits,
        } => {
            let encoded = encode_rows(&device_rows, &edits, multiplier).unwrap();
            json!({ "compare_mv": encoded.compare_mv, "matched_rows": encoded.matched_rows, "offset_khz": encoded.offset_khz })
        }
        Operation::Approximate {
            base_mhz,
            desired_mhz,
            cap_mhz,
            allowed_offsets_mhz,
        } => {
            assert_eq!(base_mhz.len(), desired_mhz.len());
            let points = base_mhz
                .into_iter()
                .zip(desired_mhz)
                .enumerate()
                .map(|(i, (base, desired))| [i as f64, base, desired - base])
                .collect();
            let fit = fit_fixed_cap(&curve(points), &allowed_offsets_mhz, cap_mhz).unwrap();
            json!({
                "offset_mhz": fit.offset_mhz, "predicted_mhz": fit.predicted_mhz, "error_mhz": fit.error_mhz,
                "max_abs_error_mhz": fit.max_abs_error_mhz, "sum_squared_error_mhz2": fit.sum_squared_error_mhz2,
            })
        }
    }
}

fn compare(actual: &Value, expected: &Value, at: &str) {
    match (actual, expected) {
        (Value::Array(got), Value::Array(want)) => {
            assert_eq!(got.len(), want.len(), "{at}");
            for (i, (a, e)) in got.iter().zip(want).enumerate() {
                compare(a, e, &format!("{at}[{i}]"));
            }
        }
        (Value::Object(got), Value::Object(want)) => {
            assert_eq!(got.len(), want.len(), "{at}");
            for (key, e) in want {
                compare(&got[key], e, &format!("{at}.{key}"));
            }
        }
        (Value::Number(a), Value::Number(e)) if a.is_f64() || e.is_f64() => {
            assert!(
                (a.as_f64().unwrap() - e.as_f64().unwrap()).abs() <= 1e-9,
                "{at}: {a} vs {e}"
            );
        }
        (a, e) => assert_eq!(a, e, "{at}"),
    }
}

#[test]
fn published_vf_vectors() {
    let suite: Suite =
        serde_json::from_str(include_str!("../../../docs/discovery/deep/vectors/vf.json")).unwrap();
    assert_eq!(suite.schema_version, 1);
    assert_eq!(suite.suite, "vf");
    assert_eq!(suite.cases.len(), 31);
    for case in suite.cases {
        let actual = execute(case.run);
        compare(&actual, &case.expected, &case.id);
        println!("passed {}", case.id);
    }
}
