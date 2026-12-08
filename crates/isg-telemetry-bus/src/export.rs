use crate::sample_is_fresh;
use isg_protocol::{IsgError, IsgResult, TelemetryFrame};
use std::fmt::Write;

/// Export the immutable snapshot, including identities, source clocks and availability.
pub fn export_json(frame: &TelemetryFrame) -> IsgResult<String> {
    serde_json::to_string(frame).map_err(|e| IsgError::invalid(e.to_string()))
}

fn escape(label: &str) -> String {
    label
        .replace('\\', "\\\\")
        .replace('\n', "\\n")
        .replace('"', "\\\"")
}

/// Prometheus text exposition. Stale/unavailable values have an explicit
/// freshness gauge and no value series. Monotonic clocks are never wall times.
pub fn export_prometheus(frame: &TelemetryFrame) -> String {
    let mut output = String::from("# TYPE isg_telemetry_fresh gauge\n");
    let mut values = String::from("# TYPE isg_telemetry_value gauge\n");
    for sample in &frame.samples {
        let key = &sample.key;
        let labels = format!(
            "provider=\"{}\",device=\"{}\",channel=\"{}\",metric=\"{}\",unit=\"{}\"",
            escape(&key.provider),
            escape(&key.device_id),
            escape(&key.channel_id),
            escape(&key.metric),
            escape(&key.unit)
        );
        let fresh = sample_is_fresh(sample, frame.published_at_mono_ns);
        writeln!(
            output,
            "isg_telemetry_fresh{{{labels}}} {}",
            u8::from(fresh)
        )
        .unwrap();
        if let Some(value) = sample.value.filter(|v| fresh && v.is_finite()) {
            writeln!(values, "isg_telemetry_value{{{labels}}} {value}").unwrap();
        }
    }
    output.push_str(&values);
    output
}
