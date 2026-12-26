use crate::args::View;
use crate::client::{Error, Session};
use crate::offline::StagedFile;
use crate::output;
use clap::ValueEnum;
use isg_protocol::v04::{ComputeBackend, GpuVendor, StressWorkload, TerminationReason};
use isg_protocol::{
    EmptyParams, RecordPage, RecordReadParams, RecordStatus, RecordedObservations, RecordingLine,
    ReplayControl, ReplayedStressRun, TelemetryFrame, RECORDING_VERSION_V1, RECORDING_VERSION_V2,
};
use isg_telemetry_bus::{
    export_json, export_prometheus, export_v2_json, export_v2_prometheus, Replay, MAX_RECORD_BYTES,
    MAX_RECORD_PAGE,
};
use serde::Serialize;
use serde_json::json;
use std::io::{self, Write};
use std::path::{Path, PathBuf};

pub struct Download {
    pub recording_id: Option<u64>,
    pub path: PathBuf,
}

pub(crate) async fn download(
    socket: &Path,
    options: Download,
    as_json: bool,
    out: &mut impl Write,
) -> Result<bool, Error> {
    let staged = StagedFile::private(&options.path).map_err(Error::Output)?;
    let mut session = Session::connect(socket).await?;
    download_with_session(&mut session, staged, options.recording_id, as_json, out).await
}

async fn download_with_session(
    session: &mut Session,
    mut staged: StagedFile,
    recording_id: Option<u64>,
    as_json: bool,
    out: &mut impl Write,
) -> Result<bool, Error> {
    let stopped = if recording_id.is_none() {
        let status: RecordStatus = session.request("record-stop", EmptyParams {}).await?;
        if status.active
            || status.recording_id == 0
            || status.bytes > MAX_RECORD_BYTES
            || status
                .version
                .is_some_and(|v| v != RECORDING_VERSION_V1 && v != RECORDING_VERSION_V2)
        {
            return Err(Error::Protocol(
                "expected a stopped recording with a valid ID, version and size".into(),
            ));
        }
        Some(status)
    } else {
        None
    };
    let id = recording_id
        .or_else(|| stopped.as_ref().map(|s| s.recording_id))
        .ok_or_else(|| Error::Input("missing recording ID".into()))?;
    let mut offset = 0;
    loop {
        let page: RecordPage = session
            .request(
                "record-read",
                RecordReadParams {
                    recording_id: id,
                    offset,
                    limit: MAX_RECORD_PAGE,
                },
            )
            .await?;
        if !valid_page(&page, id, offset) {
            return Err(Error::Protocol(
                "invalid recording page identity, offset or length".into(),
            ));
        }
        staged
            .file()
            .map_err(Error::Output)?
            .write_all(&page.data)
            .map_err(Error::Output)?;
        offset = page.next_offset;
        if page.eof {
            break;
        }
    }
    if stopped.as_ref().is_some_and(|s| s.bytes != offset) {
        return Err(Error::Protocol(
            "download size differs from the stopped recording".into(),
        ));
    }
    // Validate the complete recording before exposing it under the requested name.
    let mut downloaded_version = None;
    if offset > 0 {
        staged
            .file()
            .map_err(Error::Output)?
            .flush()
            .map_err(Error::Output)?;
        let timeline = Replay::open(staged.path())
            .map_err(|e| Error::Protocol(format!("invalid downloaded recording: {e}")))?;
        let version = timeline.version();
        if let Some(status) = &stopped {
            let expected = status.version.unwrap_or(RECORDING_VERSION_V1);
            if version != expected {
                return Err(Error::Protocol(format!(
                    "downloaded recording format v{version} differs from stopped status v{expected}"
                )));
            }
        }
        downloaded_version = Some(version);
    }
    staged.commit().map_err(Error::Output)?;
    let receipt = match stopped {
        Some(status) => serde_json::to_value(status).map_err(|e| Error::Protocol(e.to_string()))?,
        None => match downloaded_version {
            Some(RECORDING_VERSION_V2) => {
                json!({"recording_id": id, "bytes": offset, "version": RECORDING_VERSION_V2})
            }
            _ => json!({"recording_id": id, "bytes": offset}),
        },
    };
    output::result(out, &receipt, View::Fields, as_json).map_err(Error::Output)?;
    Ok(true)
}

fn valid_page(page: &RecordPage, id: u64, offset: u64) -> bool {
    page.recording_id == id
        && page.data.len() <= usize::from(MAX_RECORD_PAGE)
        && page.next_offset <= MAX_RECORD_BYTES
        && offset.checked_add(page.data.len() as u64) == Some(page.next_offset)
        && (page.eof || !page.data.is_empty())
}

#[derive(Clone, Copy, ValueEnum)]
pub enum Export {
    Json,
    Prometheus,
}

pub struct ReplayOptions {
    pub path: PathBuf,
    pub position: Option<u64>,
    pub export: Option<Export>,
}

#[derive(Serialize)]
struct Timeline<'a> {
    version: u32,
    duration_ns: u64,
    entry_count: usize,
    entries: &'a [RecordingLine],
}

#[derive(Serialize)]
struct TimelineV2<'a> {
    version: u32,
    duration_ns: u64,
    entry_count: usize,
    entries: &'a [RecordingLine],
    gpu_observations: Option<RecordedObservations>,
    stress_runs: Vec<ReplayedStressRun>,
}

#[derive(Serialize)]
struct SeekV1<'a> {
    version: u32,
    duration_ns: u64,
    entry_count: usize,
    control: ReplayControl,
    event: Option<&'a RecordingLine>,
    frame: Option<TelemetryFrame>,
}

#[derive(Serialize)]
struct SeekV2<'a> {
    version: u32,
    duration_ns: u64,
    entry_count: usize,
    control: ReplayControl,
    event: Option<&'a RecordingLine>,
    frame: Option<TelemetryFrame>,
    gpu_observations: Option<RecordedObservations>,
    stress_runs: Vec<ReplayedStressRun>,
}

fn write_json_line(out: &mut impl Write, value: &impl Serialize) -> Result<(), Error> {
    serde_json::to_writer(&mut *out, value).map_err(|e| Error::Output(io::Error::other(e)))?;
    writeln!(out).map_err(Error::Output)
}

fn vendor_name(vendor: GpuVendor) -> &'static str {
    match vendor {
        GpuVendor::Nvidia => "nvidia",
        GpuVendor::Amd => "amd",
    }
}

fn workload_name(workload: StressWorkload) -> &'static str {
    match workload {
        StressWorkload::Vram => "vram",
        StressWorkload::Interconnect => "interconnect",
    }
}

fn backend_name(backend: Option<ComputeBackend>) -> &'static str {
    match backend {
        Some(ComputeBackend::Simulator) => "simulator",
        Some(ComputeBackend::VulkanHardware) => "vulkan_hardware",
        Some(ComputeBackend::VulkanSoftware) => "vulkan_software",
        None => "-",
    }
}

fn termination_name(reason: Option<TerminationReason>) -> &'static str {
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

fn format_rate(rate: Option<f64>) -> String {
    rate.map(|v| format!("{v:.3}"))
        .unwrap_or_else(|| "-".into())
}

fn emit_recorded_observations(
    out: &mut impl Write,
    recorded: Option<&RecordedObservations>,
) -> Result<(), Error> {
    let Some(recorded) = recorded else {
        writeln!(
            out,
            "\nGPU observations\nUnavailable (none recorded or invalidated by recording gap)"
        )
        .map_err(Error::Output)?;
        return Ok(());
    };
    let mode = if recorded.observations.simulated {
        "simulator"
    } else {
        "hardware"
    };
    writeln!(
        out,
        "\nGPU observations ({mode})  captured_at_mono_ns {}",
        recorded.captured_at_mono_ns
    )
    .map_err(Error::Output)?;
    if recorded.observations.devices.is_empty() {
        writeln!(out, "No matching GPUs").map_err(Error::Output)?;
        return Ok(());
    }
    for observation in &recorded.observations.devices {
        let binding = &observation.binding;
        let uuid = binding
            .uuid
            .as_deref()
            .map(output::clean)
            .unwrap_or_else(|| "unavailable".into());
        writeln!(
            out,
            "\n{:?} {}  UUID {}  generation {}  provider {}",
            binding.vendor,
            binding.bdf,
            uuid,
            binding.generation,
            output::clean(&observation.provider)
        )
        .map_err(Error::Output)?;
        let rows = observation
            .readings
            .iter()
            .map(|r| {
                vec![
                    output::clean(&r.key.provider),
                    output::clean(&r.key.channel_id),
                    output::clean(&r.key.metric),
                    r.value.map(|n| n.to_string()).unwrap_or_else(|| "-".into()),
                    output::clean(&r.key.unit),
                    format!("{:?}", r.status),
                    r.collected_at_mono_ns
                        .map(|n| n.to_string())
                        .unwrap_or_else(|| "-".into()),
                    r.ttl_ns.to_string(),
                ]
            })
            .collect::<Vec<_>>();
        output::table(
            out,
            &[
                "SOURCE",
                "CHANNEL",
                "METRIC",
                "VALUE",
                "UNIT",
                "STATUS",
                "MONOTONIC ns",
                "TTL ns",
            ],
            &rows,
        )
        .map_err(Error::Output)?;
    }
    Ok(())
}

fn emit_stress_runs(out: &mut impl Write, runs: &[ReplayedStressRun]) -> Result<(), Error> {
    writeln!(out, "\nStandalone stress runs").map_err(Error::Output)?;
    if runs.is_empty() {
        writeln!(out, "None").map_err(Error::Output)?;
        return Ok(());
    }
    let rows = runs
        .iter()
        .map(|run| {
            let s = &run.status;
            vec![
                s.run_id.to_string(),
                s.binding.bdf.as_str().to_owned(),
                vendor_name(s.binding.vendor).to_owned(),
                workload_name(s.workload).to_owned(),
                format!("{}/{}", s.completed_work, s.expected_min_work),
                s.data_errors.to_string(),
                termination_name(s.termination_reason).to_owned(),
                if s.passed() { "true" } else { "false" }.to_owned(),
                format_rate(s.vram_gib_s),
                format_rate(s.interconnect_gb_s),
                backend_name(s.backend).to_owned(),
                if run.gap_after {
                    "yes (gap after)"
                } else {
                    "no"
                }
                .to_owned(),
            ]
        })
        .collect::<Vec<_>>();
    output::table(
        out,
        &[
            "RUN ID",
            "BDF",
            "VENDOR",
            "WORKLOAD",
            "WORK",
            "ERRORS",
            "STATUS",
            "PASSED",
            "VRAM (GiB/s)",
            "INTERCONNECT (GB/s)",
            "BACKEND",
            "GAP AFTER",
        ],
        &rows,
    )
    .map_err(Error::Output)?;
    if runs.iter().any(|run| run.gap_after) {
        writeln!(
            out,
            "Warning: recording gap occurred after one or more non-terminal stress runs; later progress may be missing."
        )
        .map_err(Error::Output)?;
    }
    Ok(())
}

pub(crate) fn replay(
    options: ReplayOptions,
    as_json: bool,
    out: &mut impl Write,
) -> Result<bool, Error> {
    let timeline = Replay::open(&options.path).map_err(|e| Error::Input(e.to_string()))?;
    let version = timeline.version();
    let duration_ns = timeline.duration_ns();
    let at = options.position.unwrap_or(duration_ns).min(duration_ns);
    if let Some(format) = options.export {
        if version == RECORDING_VERSION_V1 {
            let frame = timeline
                .frame_at(at)
                .ok_or_else(|| Error::Input("no telemetry frame at this position".into()))?;
            match format {
                Export::Json => {
                    let content =
                        export_json(&frame).map_err(|e| Error::Protocol(e.to_string()))?;
                    writeln!(out, "{content}").map_err(Error::Output)?;
                }
                Export::Prometheus => {
                    let content = export_prometheus(&frame);
                    if as_json {
                        output::json_line(out, &json!({"format":"prometheus","metrics":content}))
                            .map_err(Error::Output)?;
                    } else {
                        out.write_all(content.as_bytes()).map_err(Error::Output)?;
                    }
                }
            }
        } else {
            let frame = timeline.frame_at(at);
            let observations = timeline.observations_at(at);
            let stress_runs = timeline.stress_runs_at(at);
            if frame.is_none() && observations.is_none() && stress_runs.is_empty() {
                return Err(Error::Input(
                    "no telemetry frame, GPU observations, or stress runs at this position".into(),
                ));
            }
            let cursor_mono_ns = timeline.cursor_mono_ns(at);
            match format {
                Export::Json => {
                    let content = export_v2_json(
                        frame.as_ref(),
                        observations.as_ref(),
                        &stress_runs,
                        cursor_mono_ns,
                    )
                    .map_err(|e| Error::Protocol(e.to_string()))?;
                    writeln!(out, "{content}").map_err(Error::Output)?;
                }
                Export::Prometheus => {
                    let content = export_v2_prometheus(
                        frame.as_ref(),
                        observations.as_ref(),
                        &stress_runs,
                        cursor_mono_ns,
                    );
                    if as_json {
                        output::json_line(out, &json!({"format":"prometheus","metrics":content}))
                            .map_err(Error::Output)?;
                    } else {
                        out.write_all(content.as_bytes()).map_err(Error::Output)?;
                    }
                }
            }
        }
    } else if options.position.is_some() {
        let control = ReplayControl {
            position_ns: at,
            paused: true,
        };
        if version == RECORDING_VERSION_V1 {
            let seek = SeekV1 {
                version: RECORDING_VERSION_V1,
                duration_ns,
                entry_count: timeline.entries().len(),
                control,
                event: timeline.seek(at),
                frame: timeline.frame_at(at),
            };
            if as_json {
                write_json_line(out, &seek)?;
            } else {
                let value =
                    serde_json::to_value(&seek).map_err(|e| Error::Protocol(e.to_string()))?;
                output::result(out, &value, View::Fields, false).map_err(Error::Output)?;
            }
        } else {
            let gpu_observations = timeline.observations_at(at);
            let stress_runs = timeline.stress_runs_at(at);
            if as_json {
                let seek = SeekV2 {
                    version,
                    duration_ns,
                    entry_count: timeline.entries().len(),
                    control,
                    event: timeline.seek(at),
                    frame: timeline.frame_at(at),
                    gpu_observations,
                    stress_runs,
                };
                write_json_line(out, &seek)?;
            } else {
                let base = SeekV1 {
                    version,
                    duration_ns,
                    entry_count: timeline.entries().len(),
                    control,
                    event: timeline.seek(at),
                    frame: timeline.frame_at(at),
                };
                let value =
                    serde_json::to_value(&base).map_err(|e| Error::Protocol(e.to_string()))?;
                output::result(out, &value, View::Fields, false).map_err(Error::Output)?;
                emit_recorded_observations(out, gpu_observations.as_ref())?;
                emit_stress_runs(out, &stress_runs)?;
            }
        }
    } else if as_json {
        // Serialize by reference so a long recording is not cloned into a second JSON tree.
        if version == RECORDING_VERSION_V1 {
            let result = Timeline {
                version: RECORDING_VERSION_V1,
                duration_ns,
                entry_count: timeline.entries().len(),
                entries: timeline.entries(),
            };
            write_json_line(out, &result)?;
        } else {
            let result = TimelineV2 {
                version,
                duration_ns,
                entry_count: timeline.entries().len(),
                entries: timeline.entries(),
                gpu_observations: timeline.observations_at(duration_ns),
                stress_runs: timeline.stress_runs_at(duration_ns),
            };
            write_json_line(out, &result)?;
        }
    } else if version == RECORDING_VERSION_V1 {
        writeln!(
            out,
            "{} events, {} ns",
            timeline.entries().len(),
            duration_ns
        )
        .map_err(Error::Output)?;
        for entry in timeline.entries() {
            let value = serde_json::to_value(entry).map_err(|e| Error::Protocol(e.to_string()))?;
            output::result(out, &value, View::Fields, false).map_err(Error::Output)?;
        }
    } else {
        writeln!(
            out,
            "version {version}, {} events, {} ns",
            timeline.entries().len(),
            duration_ns
        )
        .map_err(Error::Output)?;
        emit_recorded_observations(out, timeline.observations_at(duration_ns).as_ref())?;
        emit_stress_runs(out, &timeline.stress_runs_at(duration_ns))?;
        writeln!(out, "\nEntries").map_err(Error::Output)?;
        for entry in timeline.entries() {
            let value = serde_json::to_value(entry).map_err(|e| Error::Protocol(e.to_string()))?;
            output::result(out, &value, View::Fields, false).map_err(Error::Output)?;
        }
    }
    out.flush().map_err(Error::Output)?;
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;
    use isg_protocol::v04::{
        BandwidthSample, BandwidthTimeBasis, GpuBinding, GpuObservation, GpuObservations,
        StressStatus,
    };
    use isg_protocol::{
        read_frame, write_frame, PciBdf, Reading, RecordingEvent, Request, Response, SampleStatus,
        StreamKey, TimeBasis,
    };
    use serde_json::Value;
    use std::fs;
    use std::sync::atomic::{AtomicU64, Ordering};

    struct TempDir {
        path: PathBuf,
    }

    impl TempDir {
        fn new(label: &str) -> Self {
            static NEXT: AtomicU64 = AtomicU64::new(0);
            let path = std::env::temp_dir().join(format!(
                "isgctl-rec-{label}-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ));
            fs::create_dir(&path).unwrap();
            Self { path }
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.path);
        }
    }

    fn bdf(s: &str) -> PciBdf {
        s.parse().unwrap()
    }

    fn v2_recording_bytes() -> Vec<u8> {
        let nv_binding = GpuBinding {
            bdf: bdf("0000:21:00.0"),
            uuid: Some("GPU-nv-1".into()),
            generation: 1,
            vendor: GpuVendor::Nvidia,
        };
        let obs = RecordingLine {
            version: RECORDING_VERSION_V2,
            at_mono_ns: 1_000,
            event: RecordingEvent::GpuObservations {
                observations: Box::new(GpuObservations {
                    simulated: false,
                    devices: vec![GpuObservation {
                        binding: nv_binding.clone(),
                        provider: "nvml".into(),
                        readings: vec![Reading {
                            key: StreamKey {
                                provider: "nvml".into(),
                                device_id: "0000:21:00.0".into(),
                                channel_id: "card0".into(),
                                metric: "power".into(),
                                unit: "W".into(),
                            },
                            bus_epoch: 1,
                            provider_epoch: "nv1".into(),
                            sample_seq: Some(1),
                            value: Some(0.0),
                            collected_at_mono_ns: Some(1_000),
                            time_basis: TimeBasis::SourceSample,
                            status: SampleStatus::Ok,
                            ttl_ns: 5_000_000_000,
                        }],
                    }],
                }),
            },
        };
        let measurement = BandwidthSample {
            bytes: 4096 * 8,
            elapsed_ns: 64,
            time_basis: BandwidthTimeBasis::DeviceTimestamp,
        };
        let stress = RecordingLine {
            version: RECORDING_VERSION_V2,
            at_mono_ns: 2_000,
            event: RecordingEvent::StressStatus {
                status: Box::new(StressStatus {
                    run_id: u64::MAX,
                    binding: nv_binding,
                    simulated: false,
                    workload: StressWorkload::Vram,
                    expected_min_work: 4096,
                    completed_work: 4096,
                    data_errors: 0,
                    termination_reason: Some(TerminationReason::Completed),
                    vram_gib_s: measurement.rate(StressWorkload::Vram),
                    interconnect_gb_s: None,
                    backend: Some(ComputeBackend::VulkanHardware),
                    measurement: Some(measurement),
                }),
            },
        };
        let mut bytes = Vec::new();
        for line in [obs, stress] {
            serde_json::to_writer(&mut bytes, &line).unwrap();
            bytes.push(b'\n');
        }
        bytes
    }

    async fn read_req(peer: &mut (impl tokio::io::AsyncRead + Unpin)) -> Option<Request> {
        let raw = read_frame(peer).await.unwrap()?;
        Some(serde_json::from_slice(&raw).unwrap())
    }

    async fn send_ok(peer: &mut (impl tokio::io::AsyncWrite + Unpin), id: u64, result: Value) {
        write_frame(peer, &Response::ok(id, result)).await.unwrap();
    }

    #[test]
    fn download_rejects_wrong_ids_rewinds_empty_intermediate_pages_and_size_overflow() {
        let mut p = RecordPage {
            recording_id: 7,
            next_offset: 4,
            data: vec![1, 2],
            eof: true,
        };
        assert!(valid_page(&p, 7, 2));
        assert!(!valid_page(&p, 6, 2));
        assert!(!valid_page(&p, 7, 3));
        p.data.clear();
        p.eof = false;
        assert!(!valid_page(&p, 7, 4));
        p.eof = true;
        assert!(valid_page(&p, 7, 4));
        p.next_offset = MAX_RECORD_BYTES + 1;
        assert!(!valid_page(&p, 7, p.next_offset));
    }

    #[tokio::test]
    async fn download_validates_v2_atomically_and_preserves_target_on_version_or_payload_mismatch()
    {
        let expect_ok = |result: Result<bool, Error>| {
            result.unwrap_or_else(|e| panic!("unexpected error: {}", e.value()))
        };
        let dir = TempDir::new("v2-download");
        let target = dir.path.join("recording.jsonl");
        fs::write(&target, b"existing target").unwrap();
        let payload = v2_recording_bytes();

        // Successful fragmented v2 record-stop --output download.
        let (mut session, mut peer) = Session::pair();
        let expected_bytes = payload.clone();
        let server = tokio::spawn(async move {
            let stop = read_req(&mut peer).await.unwrap();
            assert_eq!(stop.method, "record-stop");
            send_ok(
                &mut peer,
                stop.id,
                json!({"recording_id": 9, "active": false, "bytes": expected_bytes.len(), "dropped": 0, "version": 2}),
            )
            .await;
            let split = expected_bytes.len() / 2;
            for (start, end, eof) in [(0, split, false), (split, expected_bytes.len(), true)] {
                let req = read_req(&mut peer).await.unwrap();
                assert_eq!(req.method, "record-read");
                assert_eq!(
                    req.params,
                    json!({"recording_id": 9, "offset": start, "limit": MAX_RECORD_PAGE})
                );
                send_ok(
                    &mut peer,
                    req.id,
                    json!({
                        "recording_id": 9,
                        "next_offset": end,
                        "data": &expected_bytes[start..end],
                        "eof": eof,
                    }),
                )
                .await;
            }
        });
        let staged = StagedFile::private(&target).unwrap();
        let mut out = Vec::new();
        assert!(expect_ok(
            download_with_session(&mut session, staged, None, true, &mut out).await
        ));
        server.await.unwrap();
        let receipt: Value = serde_json::from_slice(&out).unwrap();
        assert_eq!(receipt["version"], 2);
        assert_eq!(receipt["recording_id"], 9);
        assert_eq!(fs::read(&target).unwrap(), payload);

        // Unsupported status version (v3) fails before reading pages or overwriting target.
        let (mut session, mut peer) = Session::pair();
        let server = tokio::spawn(async move {
            let stop = read_req(&mut peer).await.unwrap();
            send_ok(
                &mut peer,
                stop.id,
                json!({"recording_id": 11, "active": false, "bytes": 32, "dropped": 0, "version": 3}),
            )
            .await;
        });
        let staged = StagedFile::private(&target).unwrap();
        let mut out = Vec::new();
        let err = download_with_session(&mut session, staged, None, true, &mut out)
            .await
            .unwrap_err();
        server.await.unwrap();
        assert!(matches!(err, Error::Protocol(_)));
        assert_eq!(fs::read(&target).unwrap(), payload);

        // Mismatch: status says v2, but downloaded payload is v1 -> fails before commit, preserving target.
        let v1_bytes =
            b"{\"version\":1,\"at_mono_ns\":10,\"kind\":\"gap\",\"dropped\":1}\n".to_vec();
        let (mut session, mut peer) = Session::pair();
        let bad_bytes = v1_bytes.clone();
        let server = tokio::spawn(async move {
            let stop = read_req(&mut peer).await.unwrap();
            send_ok(
                &mut peer,
                stop.id,
                json!({"recording_id": 10, "active": false, "bytes": bad_bytes.len(), "dropped": 1, "version": 2}),
            )
            .await;
            let req = read_req(&mut peer).await.unwrap();
            send_ok(
                &mut peer,
                req.id,
                json!({
                    "recording_id": 10,
                    "next_offset": bad_bytes.len(),
                    "data": bad_bytes,
                    "eof": true,
                }),
            )
            .await;
        });
        let staged = StagedFile::private(&target).unwrap();
        let mut out = Vec::new();
        let err = download_with_session(&mut session, staged, None, true, &mut out)
            .await
            .unwrap_err();
        server.await.unwrap();
        assert!(matches!(err, Error::Protocol(_)));
        assert_eq!(fs::read(&target).unwrap(), payload);

        // Explicit record download by ID for v2 includes version: 2 in receipt.
        let dl_target = dir.path.join("by-id.jsonl");
        let (mut session, mut peer) = Session::pair();
        let expected_bytes = payload.clone();
        let server = tokio::spawn(async move {
            let req = read_req(&mut peer).await.unwrap();
            assert_eq!(req.method, "record-read");
            send_ok(
                &mut peer,
                req.id,
                json!({
                    "recording_id": 9,
                    "next_offset": expected_bytes.len(),
                    "data": expected_bytes,
                    "eof": true,
                }),
            )
            .await;
        });
        let staged = StagedFile::private(&dl_target).unwrap();
        let mut out = Vec::new();
        assert!(expect_ok(
            download_with_session(&mut session, staged, Some(9), true, &mut out).await
        ));
        server.await.unwrap();
        let receipt: Value = serde_json::from_slice(&out).unwrap();
        assert_eq!(
            receipt,
            json!({"recording_id": 9, "bytes": payload.len(), "version": 2})
        );
        assert_eq!(fs::read(&dl_target).unwrap(), payload);
    }

    #[test]
    fn v2_replay_export_supports_amd_only_and_mixed_captures_while_preserving_v1() {
        let dir = TempDir::new("v2-export");
        let v2_path = dir.path.join("amd-only-v2.jsonl");
        let amd_binding = GpuBinding {
            bdf: bdf("0000:7e:00.0"),
            uuid: Some("SIM-AMD-7E00".into()),
            generation: 2,
            vendor: GpuVendor::Amd,
        };
        let obs = RecordingLine {
            version: RECORDING_VERSION_V2,
            at_mono_ns: 1_000_000,
            event: RecordingEvent::GpuObservations {
                observations: Box::new(GpuObservations {
                    simulated: true,
                    devices: vec![GpuObservation {
                        binding: amd_binding.clone(),
                        provider: "sim-amdgpu".into(),
                        readings: vec![
                            Reading {
                                key: StreamKey {
                                    provider: "sim-amdgpu".into(),
                                    device_id: "0000:7e:00.0".into(),
                                    channel_id: "idle".into(),
                                    metric: "gpu_utilization".into(),
                                    unit: "%".into(),
                                },
                                bus_epoch: 1,
                                provider_epoch: "amd1".into(),
                                sample_seq: Some(1),
                                value: Some(0.0),
                                collected_at_mono_ns: Some(1_000_000),
                                time_basis: TimeBasis::DirectRead,
                                status: SampleStatus::Ok,
                                ttl_ns: 1_000_000_000,
                            },
                            Reading {
                                key: StreamKey {
                                    provider: "sim-amdgpu".into(),
                                    device_id: "0000:7e:00.0".into(),
                                    channel_id: "fan0".into(),
                                    metric: "fan_speed".into(),
                                    unit: "rpm".into(),
                                },
                                bus_epoch: 1,
                                provider_epoch: "amd1".into(),
                                sample_seq: None,
                                value: None,
                                collected_at_mono_ns: None,
                                time_basis: TimeBasis::Unknown,
                                status: SampleStatus::Unsupported,
                                ttl_ns: 1_000_000_000,
                            },
                        ],
                    }],
                }),
            },
        };
        let stress = RecordingLine {
            version: RECORDING_VERSION_V2,
            at_mono_ns: 2_500_000_000,
            event: RecordingEvent::StressStatus {
                status: Box::new(StressStatus {
                    run_id: 77,
                    binding: amd_binding,
                    simulated: true,
                    workload: StressWorkload::Interconnect,
                    expected_min_work: 4096,
                    completed_work: 4096,
                    data_errors: 0,
                    termination_reason: Some(TerminationReason::Completed),
                    vram_gib_s: None,
                    interconnect_gb_s: None,
                    backend: Some(ComputeBackend::Simulator),
                    measurement: None,
                }),
            },
        };
        let mut bytes = Vec::new();
        for line in [&obs, &stress] {
            serde_json::to_writer(&mut bytes, line).unwrap();
            bytes.push(b'\n');
        }
        fs::write(&v2_path, &bytes).unwrap();

        // At position 0 (fresh cursor, 0 Frame events):
        let mut out = Vec::new();
        assert!(replay(
            ReplayOptions {
                path: v2_path.clone(),
                position: Some(0),
                export: Some(Export::Json),
            },
            false,
            &mut out,
        )
        .is_ok());
        let exported: Value = serde_json::from_slice(&out).unwrap();
        assert_eq!(exported["version"], 2);
        assert!(exported["frame"].is_null());
        assert_eq!(exported["cursor_mono_ns"], 1_000_000);
        let readings = exported["gpu_observations"]["devices"][0]["readings"]
            .as_array()
            .unwrap();
        assert_eq!(readings[0]["value"], 0.0);
        assert_eq!(readings[0]["fresh"], true);
        assert!(readings[1]["value"].is_null());
        assert_eq!(readings[1]["fresh"], false);

        // Prometheus at position 0 (fresh):
        let mut prom = Vec::new();
        assert!(replay(
            ReplayOptions {
                path: v2_path.clone(),
                position: Some(0),
                export: Some(Export::Prometheus),
            },
            false,
            &mut prom,
        )
        .is_ok());
        let prom_text = String::from_utf8(prom).unwrap();
        assert!(!prom_text.contains("isg_telemetry_fresh"));
        assert!(prom_text.lines().any(|line| {
            line.starts_with("isg_gpu_observation_fresh{")
                && line.contains("metric=\"gpu_utilization\"")
                && line.ends_with("} 1")
        }));
        assert!(prom_text.lines().any(|line| {
            line.starts_with("isg_gpu_observation_value{")
                && line.contains("metric=\"gpu_utilization\"")
                && line.ends_with("} 0")
        }));
        assert!(prom_text.lines().any(|line| {
            line.starts_with("isg_gpu_observation_fresh{")
                && line.contains("metric=\"fan_speed\"")
                && line.contains("status=\"unsupported\"")
                && line.ends_with("} 0")
        }));
        assert!(!prom_text.lines().any(|line| {
            line.starts_with("isg_gpu_observation_value{") && line.contains("metric=\"fan_speed\"")
        }));

        // At end (cursor past 1s TTL): reading is stale, stress run is present.
        let mut end_prom = Vec::new();
        assert!(replay(
            ReplayOptions {
                path: v2_path,
                position: None,
                export: Some(Export::Prometheus),
            },
            true,
            &mut end_prom,
        )
        .is_ok());
        let wrapped: Value = serde_json::from_slice(&end_prom).unwrap();
        assert_eq!(wrapped["format"], "prometheus");
        let metrics = wrapped["metrics"].as_str().unwrap();
        assert!(metrics.lines().any(|line| {
            line.starts_with("isg_gpu_observation_fresh{")
                && line.contains("metric=\"gpu_utilization\"")
                && line.ends_with("} 0")
        }));
        assert!(!metrics.contains("isg_gpu_observation_value{"));
        assert!(metrics.contains("isg_stress_passed{"));
        assert!(metrics.contains("run_id=\"77\""));

        // Gap-only v2 recording fails export cleanly with Error::Input.
        let gap_only = dir.path.join("gap-only-v2.jsonl");
        fs::write(
            &gap_only,
            b"{\"version\":2,\"at_mono_ns\":100,\"kind\":\"gap\",\"dropped\":2}\n",
        )
        .unwrap();
        let mut err_out = Vec::new();
        let err = replay(
            ReplayOptions {
                path: gap_only,
                position: None,
                export: Some(Export::Json),
            },
            false,
            &mut err_out,
        )
        .unwrap_err();
        assert!(matches!(err, Error::Input(_)));
    }
}
