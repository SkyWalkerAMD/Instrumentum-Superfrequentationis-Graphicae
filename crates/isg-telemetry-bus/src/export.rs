use crate::{reading_is_fresh, sample_is_fresh};
use isg_protocol::v04::{ComputeBackend, GpuVendor, StressWorkload, TerminationReason};
use isg_protocol::{
    IsgError, IsgResult, RecordedObservations, ReplayedStressRun, SampleStatus, TelemetryFrame,
    RECORDING_VERSION_V2,
};
use serde_json::{json, Map, Value};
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

fn vendor_label(vendor: GpuVendor) -> &'static str {
    match vendor {
        GpuVendor::Nvidia => "nvidia",
        GpuVendor::Amd => "amd",
    }
}

fn status_label(status: SampleStatus) -> &'static str {
    match status {
        SampleStatus::Ok => "ok",
        SampleStatus::Pending => "pending",
        SampleStatus::Timeout => "timeout",
        SampleStatus::Unavailable => "unavailable",
        SampleStatus::Unsupported => "unsupported",
        SampleStatus::PermissionDenied => "permission_denied",
        SampleStatus::UnknownTime => "unknown_time",
    }
}

fn workload_label(workload: StressWorkload) -> &'static str {
    match workload {
        StressWorkload::Vram => "vram",
        StressWorkload::Interconnect => "interconnect",
    }
}

fn backend_label(backend: Option<ComputeBackend>) -> &'static str {
    match backend {
        Some(ComputeBackend::Simulator) => "simulator",
        Some(ComputeBackend::VulkanHardware) => "vulkan_hardware",
        Some(ComputeBackend::VulkanSoftware) => "vulkan_software",
        None => "unreported",
    }
}

fn termination_label(reason: Option<TerminationReason>) -> &'static str {
    match reason {
        Some(TerminationReason::Completed) => "completed",
        Some(TerminationReason::Cancelled) => "cancelled",
        Some(TerminationReason::TimedOut) => "timed_out",
        Some(TerminationReason::GpuHang) => "gpu_hang",
        Some(TerminationReason::DeviceLost) => "device_lost",
        Some(TerminationReason::DriverReset) => "driver_reset",
        Some(TerminationReason::OutOfMemory) => "out_of_memory",
        Some(TerminationReason::DataMismatch) => "data_mismatch",
        Some(TerminationReason::WorkerExit) => "worker_exit",
        Some(TerminationReason::ProtocolError) => "protocol_error",
        Some(TerminationReason::Unsupported) => "unsupported",
        Some(TerminationReason::InsufficientWork) => "insufficient_work",
        None => "running",
    }
}

/// Export a v2 replay slice as JSON, including optional legacy `TelemetryFrame`,
/// optional `GpuObservations` with cursor-evaluated reading freshness, and
/// `ReplayedStressRun` projections. Preserves `0.0` vs `null` and keeps
/// `vram_gib_s` strictly separate from `interconnect_gb_s`.
pub fn export_v2_json(
    frame: Option<&TelemetryFrame>,
    observations: Option<&RecordedObservations>,
    stress_runs: &[ReplayedStressRun],
    cursor_mono_ns: Option<u64>,
) -> IsgResult<String> {
    let frame_value = match frame {
        Some(frame) => {
            if frame
                .samples
                .iter()
                .any(|s| s.value.is_some_and(|v| !v.is_finite()))
            {
                return Err(IsgError::invalid("telemetry sample has a non-finite value"));
            }
            let eval_now = cursor_mono_ns.unwrap_or(frame.published_at_mono_ns);
            let mut evaluated = frame.clone();
            for sample in &mut evaluated.samples {
                sample.stale = !sample_is_fresh(sample, eval_now);
            }
            serde_json::to_value(&evaluated).map_err(|e| IsgError::invalid(e.to_string()))?
        }
        None => Value::Null,
    };

    let observations_value = match observations {
        Some(recorded) => {
            let eval_now = cursor_mono_ns.unwrap_or(recorded.captured_at_mono_ns);
            let mut devices = Vec::with_capacity(recorded.observations.devices.len());
            for device in &recorded.observations.devices {
                let mut readings = Vec::with_capacity(device.readings.len());
                for reading in &device.readings {
                    if reading.value.is_some_and(|v| !v.is_finite()) {
                        return Err(IsgError::invalid("GPU reading has a non-finite value"));
                    }
                    let mut obj = serde_json::to_value(reading)
                        .map_err(|e| IsgError::invalid(e.to_string()))?;
                    let map = obj.as_object_mut().ok_or_else(|| {
                        IsgError::invalid("serialized GPU reading must be a JSON object")
                    })?;
                    map.insert(
                        "fresh".to_owned(),
                        Value::Bool(reading_is_fresh(reading, eval_now)),
                    );
                    readings.push(obj);
                }
                let binding = serde_json::to_value(&device.binding)
                    .map_err(|e| IsgError::invalid(e.to_string()))?;
                devices.push(json!({
                    "binding": binding,
                    "provider": device.provider,
                    "readings": readings,
                }));
            }
            json!({
                "captured_at_mono_ns": recorded.captured_at_mono_ns,
                "evaluated_at_mono_ns": eval_now,
                "simulated": recorded.observations.simulated,
                "devices": devices,
            })
        }
        None => Value::Null,
    };

    let stress_value =
        serde_json::to_value(stress_runs).map_err(|e| IsgError::invalid(e.to_string()))?;

    let mut root = Map::new();
    root.insert("version".to_owned(), json!(RECORDING_VERSION_V2));
    root.insert("cursor_mono_ns".to_owned(), json!(cursor_mono_ns));
    root.insert("frame".to_owned(), frame_value);
    root.insert("gpu_observations".to_owned(), observations_value);
    root.insert("stress_runs".to_owned(), stress_value);

    serde_json::to_string(&Value::Object(root)).map_err(|e| IsgError::invalid(e.to_string()))
}

/// Prometheus text exposition for a v2 replay slice. Works cleanly when `frame`
/// is `None` (e.g. AMD-only v2 captures), evaluates sample and reading freshness
/// at `cursor_mono_ns`, escapes all label values, omits value series for stale or
/// missing values while preserving finite `0`, and keeps `isg_stress_vram_gib_s`
/// strictly separate from `isg_stress_interconnect_gb_s`.
pub fn export_v2_prometheus(
    frame: Option<&TelemetryFrame>,
    observations: Option<&RecordedObservations>,
    stress_runs: &[ReplayedStressRun],
    cursor_mono_ns: Option<u64>,
) -> String {
    let mut output = String::new();

    if let Some(frame) = frame {
        let eval_now = cursor_mono_ns.unwrap_or(frame.published_at_mono_ns);
        let mut fresh_lines = String::from("# TYPE isg_telemetry_fresh gauge\n");
        let mut value_lines = String::from("# TYPE isg_telemetry_value gauge\n");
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
            let fresh = sample_is_fresh(sample, eval_now);
            writeln!(
                fresh_lines,
                "isg_telemetry_fresh{{{labels}}} {}",
                u8::from(fresh)
            )
            .unwrap();
            if let Some(value) = sample.value.filter(|v| fresh && v.is_finite()) {
                writeln!(value_lines, "isg_telemetry_value{{{labels}}} {value}").unwrap();
            }
        }
        output.push_str(&fresh_lines);
        output.push_str(&value_lines);
    }

    if let Some(recorded) = observations {
        let eval_now = cursor_mono_ns.unwrap_or(recorded.captured_at_mono_ns);
        let simulated = if recorded.observations.simulated {
            "true"
        } else {
            "false"
        };
        let mut fresh_lines = String::from("# TYPE isg_gpu_observation_fresh gauge\n");
        let mut value_lines = String::from("# TYPE isg_gpu_observation_value gauge\n");
        for device in &recorded.observations.devices {
            let vendor = vendor_label(device.binding.vendor);
            let bdf = escape(device.binding.bdf.as_str());
            for reading in &device.readings {
                let key = &reading.key;
                let labels = format!(
                    "vendor=\"{vendor}\",bdf=\"{bdf}\",provider=\"{}\",device=\"{}\",channel=\"{}\",metric=\"{}\",unit=\"{}\",status=\"{}\",simulated=\"{simulated}\"",
                    escape(&key.provider),
                    escape(&key.device_id),
                    escape(&key.channel_id),
                    escape(&key.metric),
                    escape(&key.unit),
                    status_label(reading.status),
                );
                let fresh = reading_is_fresh(reading, eval_now);
                writeln!(
                    fresh_lines,
                    "isg_gpu_observation_fresh{{{labels}}} {}",
                    u8::from(fresh)
                )
                .unwrap();
                if let Some(value) = reading.value.filter(|v| fresh && v.is_finite()) {
                    writeln!(value_lines, "isg_gpu_observation_value{{{labels}}} {value}").unwrap();
                }
            }
        }
        output.push_str(&fresh_lines);
        output.push_str(&value_lines);
    }

    if !stress_runs.is_empty() {
        let mut passed_lines = String::from("# TYPE isg_stress_passed gauge\n");
        let mut completed_lines = String::from("# TYPE isg_stress_completed_work gauge\n");
        let mut expected_lines = String::from("# TYPE isg_stress_expected_min_work gauge\n");
        let mut error_lines = String::from("# TYPE isg_stress_data_errors gauge\n");
        let mut gap_lines = String::from("# TYPE isg_stress_gap_after gauge\n");
        let mut vram_lines = String::new();
        let mut interconnect_lines = String::new();

        for run in stress_runs {
            let s = &run.status;
            let labels = format!(
                "run_id=\"{}\",vendor=\"{}\",bdf=\"{}\",workload=\"{}\",backend=\"{}\",status=\"{}\",simulated=\"{}\"",
                s.run_id,
                vendor_label(s.binding.vendor),
                escape(s.binding.bdf.as_str()),
                workload_label(s.workload),
                backend_label(s.backend),
                termination_label(s.termination_reason),
                if s.simulated { "true" } else { "false" },
            );
            writeln!(
                passed_lines,
                "isg_stress_passed{{{labels}}} {}",
                u8::from(s.passed())
            )
            .unwrap();
            writeln!(
                completed_lines,
                "isg_stress_completed_work{{{labels}}} {}",
                s.completed_work
            )
            .unwrap();
            writeln!(
                expected_lines,
                "isg_stress_expected_min_work{{{labels}}} {}",
                s.expected_min_work
            )
            .unwrap();
            writeln!(
                error_lines,
                "isg_stress_data_errors{{{labels}}} {}",
                s.data_errors
            )
            .unwrap();
            writeln!(
                gap_lines,
                "isg_stress_gap_after{{{labels}}} {}",
                u8::from(run.gap_after)
            )
            .unwrap();
            match s.workload {
                StressWorkload::Vram => {
                    if let Some(rate) = s.vram_gib_s.filter(|v| v.is_finite()) {
                        writeln!(vram_lines, "isg_stress_vram_gib_s{{{labels}}} {rate}").unwrap();
                    }
                }
                StressWorkload::Interconnect => {
                    if let Some(rate) = s.interconnect_gb_s.filter(|v| v.is_finite()) {
                        writeln!(
                            interconnect_lines,
                            "isg_stress_interconnect_gb_s{{{labels}}} {rate}"
                        )
                        .unwrap();
                    }
                }
            }
        }

        output.push_str(&passed_lines);
        output.push_str(&completed_lines);
        output.push_str(&expected_lines);
        output.push_str(&error_lines);
        output.push_str(&gap_lines);
        if !vram_lines.is_empty() {
            output.push_str("# TYPE isg_stress_vram_gib_s gauge\n");
            output.push_str(&vram_lines);
        }
        if !interconnect_lines.is_empty() {
            output.push_str("# TYPE isg_stress_interconnect_gb_s gauge\n");
            output.push_str(&interconnect_lines);
        }
    }

    output
}
