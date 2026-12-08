use crate::args::View;
use isg_protocol::AUTO_CLOCK_PSTATE;
use serde_json::Value;
use std::io::{self, Write};

pub fn json_line(out: &mut impl Write, value: &Value) -> io::Result<()> {
    let bytes = serde_json::to_vec(value).map_err(io::Error::other)?;
    out.write_all(&bytes)?;
    out.write_all(b"\n")?;
    out.flush()
}

pub fn clean(s: &str) -> String {
    let mut result = String::with_capacity(s.len());
    for c in s.chars() {
        if c.is_control() {
            result.extend(c.escape_default());
        } else {
            result.push(c);
        }
    }
    result
}

fn cell(value: &Value) -> String {
    match value {
        Value::String(s) => clean(s),
        v => v.to_string(),
    }
}

fn scope(value: &Value) -> String {
    match value.as_u64().and_then(|n| u32::try_from(n).ok()) {
        Some(u32::MAX) => "global (legacy, all P-states)".into(),
        Some(AUTO_CLOCK_PSTATE) => "auto".into(),
        Some(n) => format!("P{n}"),
        None => cell(value),
    }
}

fn field_cell(path: &str, value: &Value) -> String {
    if path.rsplit('.').next() == Some("pstate") {
        scope(value)
    } else {
        cell(value)
    }
}

pub(crate) fn table(
    out: &mut impl Write,
    headers: &[&str],
    rows: &[Vec<String>],
) -> io::Result<()> {
    let mut widths: Vec<_> = headers.iter().map(|s| s.chars().count()).collect();
    for row in rows {
        for (width, value) in widths.iter_mut().zip(row) {
            // Long diagnostics retain their text without padding every other row to that length.
            *width = (*width).max(value.chars().count().min(80));
        }
    }
    let mut write_row = |values: &[&str]| {
        for (i, value) in values.iter().enumerate() {
            if i + 1 == values.len() {
                write!(out, "{value}")?;
            } else {
                write!(out, "{value:width$}  ", width = widths[i])?;
            }
        }
        writeln!(out)
    };
    write_row(headers)?;
    for row in rows {
        let values: Vec<_> = row.iter().map(String::as_str).collect();
        write_row(&values)?;
    }
    Ok(())
}

fn collect_fields(value: &Value, path: &str, rows: &mut Vec<Vec<String>>) {
    match value {
        Value::Object(map) if !map.is_empty() => {
            for (key, child) in map {
                let key = clean(key);
                let path = if path.is_empty() {
                    key
                } else {
                    format!("{path}.{key}")
                };
                collect_fields(child, &path, rows);
            }
        }
        Value::Array(items) if !items.is_empty() => {
            for (i, child) in items.iter().enumerate() {
                collect_fields(child, &format!("{path}[{i}]"), rows);
            }
        }
        _ => rows.push(vec![
            if path.is_empty() {
                "result".into()
            } else {
                path.into()
            },
            field_cell(path, value),
        ]),
    }
}

fn fields(out: &mut impl Write, value: &Value, skip: &[&str]) -> io::Result<()> {
    let mut rows = Vec::new();
    if let Some(map) = value.as_object().filter(|_| !skip.is_empty()) {
        for (key, child) in map {
            if !skip.contains(&key.as_str()) {
                collect_fields(child, &clean(key), &mut rows);
            }
        }
    } else {
        collect_fields(value, "", &mut rows);
    }
    if !rows.is_empty() {
        table(out, &["FIELD", "VALUE"], &rows)?;
    }
    Ok(())
}

/// Show one telemetry source, fan, clock domain, or curve point per row.
fn records(out: &mut impl Write, title: &str, value: &Value, preferred: &[&str]) -> io::Result<()> {
    writeln!(out, "\n{title}")?;
    let Some(items) = value.as_array().filter(|items| !items.is_empty()) else {
        return fields(out, value, &[]);
    };
    let mut keys = preferred.to_vec();
    for item in items {
        let Some(object) = item.as_object() else {
            return fields(out, value, &[]);
        };
        for key in object.keys() {
            if !keys.contains(&key.as_str()) {
                keys.push(key);
            }
        }
    }
    let headers: Vec<_> = keys.iter().map(|key| clean(key)).collect();
    let headers: Vec<_> = headers.iter().map(String::as_str).collect();
    let rows: Vec<_> = items
        .iter()
        .map(|item| {
            keys.iter()
                .map(|key| {
                    item.get(*key)
                        .map(|v| field_cell(key, v))
                        .unwrap_or_default()
                })
                .collect()
        })
        .collect();
    table(out, &headers, &rows)
}

fn telemetry(out: &mut impl Write, frame: &Value) -> io::Result<()> {
    fields(out, frame, &["samples"])?;
    records(
        out,
        "Samples",
        &frame["samples"],
        &[
            "provider",
            "device_id",
            "channel_id",
            "metric",
            "value",
            "unit",
            "last_status",
            "stale",
            "collected_at_mono_ns",
            "ttl_ns",
            "time_basis",
            "last_attempt_mono_ns",
            "sample_seq",
            "provider_epoch",
            "bus_epoch",
        ],
    )
}

fn setting(value: &Value) -> (String, String) {
    match value["kind"].as_str() {
        Some("power_limit") => ("power limit".into(), format!("{} mW", value["mw"])),
        Some("temperature_limit") => ("temperature limit".into(), format!("{} °C", value["c"])),
        Some("clock_offset") => (
            format!(
                "{} {} offset",
                cell(&value["domain"]),
                scope(&value["pstate"])
            ),
            format!("{} MHz", value["mhz"]),
        ),
        Some("locked_clocks") => {
            let range = &value["range"];
            let target = if range.is_null() {
                "driver default".into()
            } else {
                format!("{}–{} MHz", range["min_mhz"], range["max_mhz"])
            };
            ("locked clocks".into(), target)
        }
        Some("fan") => {
            let percent = &value["percent"];
            let target = if percent.is_null() {
                "automatic".into()
            } else {
                format!("{percent} %")
            };
            (format!("fan {}", value["index"]), target)
        }
        _ => ("setting".into(), cell(value)),
    }
}

fn observed(value: &Value, requested_field: &str) -> String {
    if value.is_null() {
        return "unavailable".into();
    }
    let (field, value) = setting(value);
    if field == requested_field {
        value
    } else {
        format!("{field} {value}")
    }
}

fn trial(out: &mut impl Write, result: &Value) -> io::Result<()> {
    fields(out, result, &["steps"])?;
    let steps = result["steps"]
        .as_array()
        .expect("validated transaction steps");
    let rows: Vec<_> = steps
        .iter()
        .map(|step| {
            let (field, requested) = setting(&step["requested"]);
            let before = observed(&step["before"], &field);
            let readback = observed(&step["readback"], &field);
            vec![
                field,
                requested,
                before,
                readback,
                cell(&step["attempted"]),
                cell(&step["restored"]),
                cell(&step["detail"]),
            ]
        })
        .collect();
    writeln!(out)?;
    table(
        out,
        &[
            "FIELD",
            "REQUESTED",
            "BEFORE",
            "READBACK",
            "ATTEMPTED",
            "RESTORED",
            "DETAIL",
        ],
        &rows,
    )
}

fn devices(out: &mut impl Write, result: &Value, view: View) -> io::Result<()> {
    fields(out, result, &["devices", "telemetry"])?;
    let items = result["devices"].as_array().expect("validated device list");
    let rows: Vec<_> = items
        .iter()
        .map(|d| {
            let identity = &d["identity"];
            let mut fields = vec![
                cell(&identity["bdf"]),
                cell(&identity["uuid"]),
                cell(&identity["generation"]),
                cell(&identity["name"]),
            ];
            if view == View::Probe {
                fields.push(cell(&d["driver"]));
            } else {
                fields.push(cell(&d["maintenance"]));
                fields.push(cell(&d["pending_transaction"]));
            }
            fields
        })
        .collect();
    let mut headers = vec!["BDF", "UUID", "GENERATION", "GPU"];
    if view == View::Probe {
        headers.push("DRIVER");
    } else {
        headers.extend(["MAINTENANCE", "PENDING TRANSACTION"]);
    }
    writeln!(out)?;
    table(out, &headers, &rows)?;
    for d in items {
        writeln!(out, "\nGPU {}", cell(&d["identity"]["bdf"]))?;
        if view == View::Probe {
            fields(out, d, &["identity", "driver", "fans", "offsets"])?;
            records(
                out,
                "Clock offsets",
                &d["offsets"],
                &[
                    "domain",
                    "pstate",
                    "api",
                    "min_mhz",
                    "max_mhz",
                    "current_mhz",
                    "step_mhz",
                    "write_support",
                ],
            )?;
            records(
                out,
                "Fan channels",
                &d["fans"],
                &[
                    "index",
                    "min_percent",
                    "max_percent",
                    "manual",
                    "restore_auto",
                ],
            )?;
        } else {
            fields(
                out,
                d,
                &["identity", "maintenance", "pending_transaction", "settings"],
            )?;
            let current = d["settings"].as_array().expect("validated settings");
            let rows: Vec<_> = current
                .iter()
                .map(|v| {
                    let (field, value) = setting(v);
                    vec![field, value]
                })
                .collect();
            writeln!(out)?;
            table(out, &["SETTING", "CURRENT"], &rows)?;
        }
    }
    if view == View::Status {
        writeln!(out, "\nTelemetry")?;
        telemetry(out, &result["telemetry"])?;
    }
    Ok(())
}

fn vf_plan(out: &mut impl Write, result: &Value) -> io::Result<()> {
    fields(out, result, &["predicted_mhz", "error_mhz"])?;
    let predicted = result["predicted_mhz"]
        .as_array()
        .expect("validated predictions");
    let errors = result["error_mhz"].as_array().expect("validated errors");
    let rows: Vec<_> = predicted
        .iter()
        .zip(errors)
        .enumerate()
        .map(|(i, (prediction, error))| vec![i.to_string(), cell(prediction), cell(error)])
        .collect();
    writeln!(out)?;
    table(out, &["POINT", "PREDICTED MHz", "ERROR MHz"], &rows)
}

fn vf_preview(out: &mut impl Write, result: &Value) -> io::Result<()> {
    fields(out, result, &["voltage_mv", "target_mhz", "plan"])?;
    let plan = &result["plan"];
    fields(out, plan, &["predicted_mhz", "error_mhz"])?;
    let rows = (0..isg_vf_engine::MAX_POINTS)
        .map(|i| {
            vec![
                i.to_string(),
                cell(&result["voltage_mv"][i]),
                cell(&result["target_mhz"][i]),
                cell(&plan["predicted_mhz"][i]),
                cell(&plan["error_mhz"][i]),
            ]
        })
        .collect::<Vec<_>>();
    writeln!(out)?;
    table(
        out,
        &["POINT", "mV", "TARGET MHz", "PREDICTED MHz", "ERROR MHz"],
        &rows,
    )
}

pub fn result(out: &mut impl Write, value: &Value, view: View, json: bool) -> io::Result<()> {
    if json {
        return json_line(out, value);
    }
    match view {
        View::Probe | View::Status => devices(out, value, view)?,
        View::Watch { .. } => telemetry(out, value)?,
        View::Plan => vf_plan(out, value)?,
        View::Preview => vf_preview(out, value)?,
        View::FanPreview => {
            fields(out, value, &["samples"])?;
            records(
                out,
                "Fan controller preview",
                &value["samples"],
                &[
                    "elapsed_ms",
                    "temp_c",
                    "raw_percent",
                    "request",
                    "cached_percent",
                ],
            )?;
        }
        View::Trial | View::Reset => trial(out, value)?,
        View::Curve => {
            fields(out, value, &["points"])?;
            records(
                out,
                "Curve points",
                &value["points"],
                &["mv", "base_mhz", "offset_mhz"],
            )?;
        }
        _ => fields(out, value, &[])?,
    }
    out.flush()
}
