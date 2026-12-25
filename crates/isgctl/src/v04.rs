use crate::args::View;
use crate::args_v04::Command;
use crate::client::{Error, Session};
use crate::output;
use isg_protocol::v04::{
    GpuBinding, GpuObservations, GpuQuery, StressLookup, StressPlan, StressStatus,
};
use isg_protocol::{EmptyParams, PciBdf, WhoAmI};
use serde::{Deserialize, Serialize};
use std::io::Write;
use std::path::Path;

#[derive(Deserialize, Serialize)]
#[serde(untagged)]
enum BindingInput {
    Binding(GpuBinding),
    Status(Box<StressStatus>),
}

fn parse_binding(
    source: &str,
    device: &PciBdf,
    run_id: u64,
    require_sim: bool,
) -> Result<GpuBinding, Error> {
    let input: BindingInput = crate::input::document(source, "binding").map_err(Error::Input)?;
    let binding = match input {
        BindingInput::Binding(binding) => binding,
        BindingInput::Status(status) => {
            if status.run_id != run_id {
                return Err(Error::Input(format!(
                    "saved stress status is for run {}, not {run_id}",
                    status.run_id
                )));
            }
            if require_sim && !status.simulated {
                return Err(Error::Input(
                    "saved stress status is for a hardware run, not the simulator".into(),
                ));
            }
            status.binding
        }
    };
    binding
        .validate()
        .map_err(|e| Error::Input(e.to_string()))?;
    if &binding.bdf != device {
        return Err(Error::Input(format!(
            "binding is for GPU {}, not {device}",
            binding.bdf
        )));
    }
    Ok(binding)
}

pub(crate) async fn run(
    socket: &Path,
    command: Command,
    require_sim: bool,
    json: bool,
    out: &mut impl Write,
) -> Result<bool, Error> {
    let saved_binding = match &command {
        Command::Status {
            device,
            run_id,
            binding: Some(source),
        }
        | Command::Cancel {
            device,
            run_id,
            binding: Some(source),
        } => Some(parse_binding(source, device, *run_id, require_sim)?),
        _ => None,
    };
    let mut session = Session::connect(socket).await?;
    let status = match command {
        Command::Observations { device } => {
            let all_devices = device.is_none();
            let observations = match observe(&mut session, device, require_sim).await {
                Err(e) if all_devices && e.gpu_observations_exceed_frame_limit() => {
                    observe_inventory(&mut session, require_sim).await?
                }
                result => result?,
            };
            return emit_observations(out, &observations, json);
        }
        Command::Start {
            device,
            workload,
            expected_min_work,
            timeout_ms,
            seed,
        } => {
            let (binding, simulated) = resolve(&mut session, device, require_sim).await?;
            let plan = StressPlan {
                binding,
                workload,
                expected_min_work,
                timeout_ms,
                seed,
                require_sim,
            };
            plan.validate().map_err(|e| Error::Input(e.to_string()))?;
            let status: StressStatus = session.request("stress.start", &plan).await?;
            if status.workload != plan.workload
                || status.expected_min_work != plan.expected_min_work
            {
                return Err(Error::Protocol(
                    "stress start returned a different workload or minimum work".into(),
                ));
            }
            validate_reply(&status, &plan.binding, simulated)?;
            status
        }
        Command::Status {
            device,
            run_id,
            binding: _,
        } => {
            lookup(
                &mut session,
                "stress.status",
                device,
                run_id,
                saved_binding,
                require_sim,
            )
            .await?
        }
        Command::Cancel {
            device,
            run_id,
            binding: _,
        } => {
            lookup(
                &mut session,
                "stress.cancel",
                device,
                run_id,
                saved_binding,
                require_sim,
            )
            .await?
        }
    };
    // A well-formed status is useful even when the workload failed or is still running.
    // StressStatus serializes the independently derived `passed` verdict for both views.
    emit(out, &status, json)
}

async fn daemon_mode(session: &mut Session, require_sim: bool) -> Result<bool, Error> {
    let identity: WhoAmI = session.request("whoami", EmptyParams {}).await?;
    if require_sim && !identity.sim_mode {
        return Err(Error::Protocol(
            "daemon did not use the requested simulator".into(),
        ));
    }
    Ok(identity.sim_mode)
}

async fn observe(
    session: &mut Session,
    device: Option<PciBdf>,
    require_sim: bool,
) -> Result<GpuObservations, Error> {
    let query = GpuQuery {
        device,
        require_sim,
    };
    let observations: GpuObservations = session.request("gpu.observations", &query).await?;
    query
        .validate_response(&observations)
        .map_err(|e| Error::Protocol(e.to_string()))?;
    Ok(observations)
}

async fn inventory(
    session: &mut Session,
    device: Option<PciBdf>,
    require_sim: bool,
) -> Result<GpuObservations, Error> {
    let query = GpuQuery {
        device,
        require_sim,
    };
    let observations: GpuObservations = session.request("gpu.inventory", &query).await?;
    query
        .validate_inventory_response(&observations)
        .map_err(|e| Error::Protocol(e.to_string()))?;
    Ok(observations)
}

/// Keep each RPC inside the frame limit. Publish the combined snapshot only after
/// every device still matches the inventory on this connection.
async fn observe_inventory(
    session: &mut Session,
    require_sim: bool,
) -> Result<GpuObservations, Error> {
    let mut inventory = inventory(session, None, require_sim).await?;
    inventory
        .devices
        .sort_by(|a, b| a.binding.bdf.cmp(&b.binding.bdf));
    for listed in &mut inventory.devices {
        let bdf = &listed.binding.bdf;
        let details = observe(session, Some(bdf.clone()), require_sim).await?;
        if details.simulated != inventory.simulated {
            return Err(Error::Protocol(
                "daemon mode changed during GPU enumeration".into(),
            ));
        }
        // The scoped response has already rejected duplicate or unrequested BDFs.
        let device =
            details.devices.into_iter().next().ok_or_else(|| {
                Error::Protocol(format!("GPU {bdf} disappeared during enumeration"))
            })?;
        if device.binding != listed.binding {
            return Err(Error::Protocol(format!(
                "GPU {bdf} changed identity during enumeration"
            )));
        }
        *listed = device;
    }
    Ok(inventory)
}

fn can_fallback_to_inventory(error: &Error) -> bool {
    matches!(
        error,
        Error::Remote(rpc) if !matches!(rpc.code, -32005 | -32003 | -32601 | -32600 | -32602)
    )
}

async fn resolve(
    session: &mut Session,
    device: PciBdf,
    require_sim: bool,
) -> Result<(GpuBinding, bool), Error> {
    let observations = match observe(session, Some(device.clone()), require_sim).await {
        Ok(observations) => observations,
        Err(error) if can_fallback_to_inventory(&error) => {
            inventory(session, Some(device.clone()), require_sim).await?
        }
        Err(error) => return Err(error),
    };
    // The validated filtered inventory has at most one entry. Its full binding
    // lets the daemon detect replacement between this query and the stress RPC.
    let gpu = observations
        .devices
        .into_iter()
        .next()
        .ok_or_else(|| Error::Input(format!("no GPU is present at {device}")))?;
    if gpu.binding.bdf != device {
        return Err(Error::Protocol(format!(
            "GPU inventory returned {}, not requested {device}",
            gpu.binding.bdf
        )));
    }
    Ok((gpu.binding, observations.simulated))
}

fn validate_reply(
    status: &StressStatus,
    binding: &GpuBinding,
    simulated: bool,
) -> Result<(), Error> {
    status
        .validate()
        .map_err(|e| Error::Protocol(e.to_string()))?;
    if &status.binding != binding || status.simulated != simulated {
        return Err(Error::Protocol(
            "stress reply identifies a different GPU binding or daemon mode".into(),
        ));
    }
    Ok(())
}

fn with_binding_hint(error: Error, device: &PciBdf, run_id: u64) -> Error {
    let hint = format!(
        "Pass --binding @job.json (saved from `stress start` for {device}, run {run_id}) to inspect or cancel a run after GPU loss or replacement."
    );
    let append = |message: &mut String| {
        if !message.is_empty() && !message.ends_with('.') {
            message.push('.');
        }
        if !message.is_empty() {
            message.push(' ');
        }
        message.push_str(&hint);
    };
    match error {
        Error::Remote(mut rpc) if rpc.code == -32005 => {
            append(&mut rpc.message);
            Error::Remote(rpc)
        }
        Error::Input(mut message) => {
            append(&mut message);
            Error::Input(message)
        }
        other => other,
    }
}

async fn lookup(
    session: &mut Session,
    method: &str,
    device: PciBdf,
    run_id: u64,
    binding: Option<GpuBinding>,
    require_sim: bool,
) -> Result<StressStatus, Error> {
    let (binding, simulated) = match binding {
        Some(binding) => (binding, daemon_mode(session, require_sim).await?),
        None => resolve(session, device.clone(), require_sim)
            .await
            .map_err(|error| with_binding_hint(error, &device, run_id))?,
    };
    let request = StressLookup {
        binding,
        run_id,
        require_sim,
    };
    request
        .validate()
        .map_err(|e| Error::Input(e.to_string()))?;
    let status: StressStatus = session.request(method, &request).await?;
    if status.run_id != run_id {
        return Err(Error::Protocol(
            "stress reply identifies a different run".into(),
        ));
    }
    validate_reply(&status, &request.binding, simulated)?;
    Ok(status)
}

fn emit(out: &mut impl Write, value: &impl Serialize, json: bool) -> Result<bool, Error> {
    let value = serde_json::to_value(value).map_err(|e| Error::Protocol(e.to_string()))?;
    output::result(out, &value, View::Fields, json).map_err(Error::Output)?;
    Ok(true)
}

fn emit_observations(
    out: &mut impl Write,
    observations: &GpuObservations,
    json: bool,
) -> Result<bool, Error> {
    if json {
        return emit(out, observations, true);
    }
    let mode = if observations.simulated {
        "simulator"
    } else {
        "hardware"
    };
    writeln!(out, "GPU telemetry ({mode})").map_err(Error::Output)?;
    if observations.devices.is_empty() {
        writeln!(out, "No matching GPUs").map_err(Error::Output)?;
    }
    for observation in &observations.devices {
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
    out.flush().map_err(Error::Output)?;
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;
    use isg_protocol::v04::{ComputeBackend, GpuVendor, StressWorkload, TerminationReason};
    use isg_protocol::{read_frame, write_frame, EffectiveRole, Request, Response, RpcError};
    use serde_json::{json, Value};
    use std::fs;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU64, Ordering};

    const BDF: &str = "0000:21:00.0";
    const OTHER_BDF: &str = "0000:40:00.0";
    const RUN_ID: u64 = u64::MAX;

    struct TempFile {
        path: PathBuf,
    }

    impl TempFile {
        fn new(contents: &str) -> Self {
            static NEXT: AtomicU64 = AtomicU64::new(0);
            let path = std::env::temp_dir().join(format!(
                "isgctl-v04-unit-{}-{}.json",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ));
            fs::write(&path, contents).unwrap();
            Self { path }
        }

        fn at_arg(&self) -> String {
            format!("@{}", self.path.display())
        }
    }

    impl Drop for TempFile {
        fn drop(&mut self) {
            let _ = fs::remove_file(&self.path);
        }
    }

    fn bdf(s: &str) -> PciBdf {
        s.parse().unwrap()
    }

    fn sample_binding() -> GpuBinding {
        GpuBinding {
            bdf: bdf(BDF),
            uuid: Some("GPU-unit-test".into()),
            generation: 99,
            vendor: GpuVendor::Nvidia,
        }
    }

    fn sample_status(simulated: bool, reason: Option<TerminationReason>) -> StressStatus {
        StressStatus {
            run_id: RUN_ID,
            binding: sample_binding(),
            simulated,
            workload: StressWorkload::Interconnect,
            expected_min_work: 32,
            completed_work: 16,
            data_errors: 0,
            termination_reason: reason,
            vram_gib_s: None,
            interconnect_gb_s: None,
            backend: Some(if simulated {
                ComputeBackend::Simulator
            } else {
                ComputeBackend::VulkanHardware
            }),
            measurement: None,
        }
    }

    async fn read_req(peer: &mut (impl tokio::io::AsyncRead + Unpin)) -> Option<Request> {
        let raw = read_frame(peer).await.unwrap()?;
        Some(serde_json::from_slice(&raw).unwrap())
    }

    async fn send_ok(peer: &mut (impl tokio::io::AsyncWrite + Unpin), id: u64, result: Value) {
        write_frame(peer, &Response::ok(id, result)).await.unwrap();
    }

    async fn send_err(peer: &mut (impl tokio::io::AsyncWrite + Unpin), id: u64, error: RpcError) {
        write_frame(peer, &Response::error(Some(id), error))
            .await
            .unwrap();
    }

    fn expect_ok<T>(result: Result<T, Error>) -> T {
        result.unwrap_or_else(|e| panic!("unexpected error: {}", e.value()))
    }

    #[test]
    fn parse_binding_accepts_inline_and_file_binding_or_status_and_rejects_mismatches() {
        let binding = sample_binding();
        let binding_json = serde_json::to_string(&binding).unwrap();
        assert_eq!(
            expect_ok(parse_binding(&binding_json, &bdf(BDF), RUN_ID, true)),
            binding
        );
        let binding_file = TempFile::new(&binding_json);
        assert_eq!(
            expect_ok(parse_binding(
                &binding_file.at_arg(),
                &bdf(BDF),
                RUN_ID,
                false
            )),
            binding
        );

        let sim_status = sample_status(true, None);
        let sim_status_json = serde_json::to_string(&sim_status).unwrap();
        let status_file = TempFile::new(&sim_status_json);
        assert_eq!(
            expect_ok(parse_binding(&sim_status_json, &bdf(BDF), RUN_ID, true)),
            binding
        );
        assert_eq!(
            expect_ok(parse_binding(
                &status_file.at_arg(),
                &bdf(BDF),
                RUN_ID,
                false
            )),
            binding
        );

        let hw_status = sample_status(false, Some(TerminationReason::DeviceLost));
        let hw_status_json = serde_json::to_string(&hw_status).unwrap();
        assert_eq!(
            expect_ok(parse_binding(&hw_status_json, &bdf(BDF), RUN_ID, false)),
            binding
        );

        // Local mismatches must fail with Error::Input before any RPC.
        assert!(matches!(
            parse_binding(&binding_json, &bdf(OTHER_BDF), RUN_ID, false),
            Err(Error::Input(_))
        ));
        assert!(matches!(
            parse_binding(&sim_status_json, &bdf(BDF), RUN_ID - 1, true),
            Err(Error::Input(_))
        ));
        assert!(matches!(
            parse_binding(&hw_status_json, &bdf(BDF), RUN_ID, true),
            Err(Error::Input(_))
        ));
        let mut zero_gen = binding.clone();
        zero_gen.generation = 0;
        let zero_gen_json = serde_json::to_string(&zero_gen).unwrap();
        assert!(matches!(
            parse_binding(&zero_gen_json, &bdf(BDF), RUN_ID, false),
            Err(Error::Input(_))
        ));
    }

    #[tokio::test]
    async fn lookup_with_saved_binding_uses_whoami_and_bypasses_observations() {
        let (mut session, mut peer) = Session::pair();
        let binding = sample_binding();
        let expected = sample_status(false, Some(TerminationReason::DeviceLost));
        let expected_reply = serde_json::to_value(&expected).unwrap();
        let server = tokio::spawn(async move {
            let first = read_req(&mut peer).await.unwrap();
            assert_eq!(first.method, "whoami");
            assert_eq!(first.params, json!({}));
            send_ok(
                &mut peer,
                first.id,
                serde_json::to_value(WhoAmI {
                    can_write: true,
                    effective_role: EffectiveRole::Administrator,
                    sim_mode: false,
                })
                .unwrap(),
            )
            .await;
            let second = read_req(&mut peer).await.unwrap();
            assert_eq!(second.method, "stress.status");
            assert_eq!(
                second.params,
                serde_json::to_value(StressLookup {
                    binding: sample_binding(),
                    run_id: RUN_ID,
                    require_sim: false,
                })
                .unwrap()
            );
            send_ok(&mut peer, second.id, expected_reply).await;
        });

        let got = expect_ok(
            lookup(
                &mut session,
                "stress.status",
                bdf(BDF),
                RUN_ID,
                Some(binding),
                false,
            )
            .await,
        );
        server.await.unwrap();
        assert_eq!(got, expected);
    }

    #[tokio::test]
    async fn lookup_with_saved_binding_rejects_hardware_daemon_under_sim_guard() {
        let (mut session, mut peer) = Session::pair();
        let server = tokio::spawn(async move {
            let first = read_req(&mut peer).await.unwrap();
            assert_eq!(first.method, "whoami");
            send_ok(
                &mut peer,
                first.id,
                serde_json::to_value(WhoAmI {
                    can_write: true,
                    effective_role: EffectiveRole::Administrator,
                    sim_mode: false,
                })
                .unwrap(),
            )
            .await;
            assert!(read_req(&mut peer).await.is_none());
        });

        let err = lookup(
            &mut session,
            "stress.cancel",
            bdf(BDF),
            RUN_ID,
            Some(sample_binding()),
            true,
        )
        .await
        .unwrap_err();
        drop(session);
        server.await.unwrap();
        assert!(matches!(err, Error::Protocol(_)));
    }

    #[tokio::test]
    async fn resolve_falls_back_to_inventory_on_sensor_error_and_fails_closed_on_device_lost() {
        // Non-fatal sensor error falls back to gpu.inventory for the exact requested BDF.
        let (mut session, mut peer) = Session::pair();
        let inv = json!({
            "simulated": false,
            "devices": [{
                "binding": sample_binding(),
                "provider": "nvml",
                "readings": []
            }]
        });
        let server = tokio::spawn(async move {
            let first = read_req(&mut peer).await.unwrap();
            assert_eq!(first.method, "gpu.observations");
            send_err(
                &mut peer,
                first.id,
                RpcError::new(-32013, "sensor read failed"),
            )
            .await;
            let second = read_req(&mut peer).await.unwrap();
            assert_eq!(second.method, "gpu.inventory");
            assert_eq!(second.params, json!({"device": BDF, "require_sim": false}));
            send_ok(&mut peer, second.id, inv).await;
        });

        let (binding, simulated) = expect_ok(resolve(&mut session, bdf(BDF), false).await);
        server.await.unwrap();
        assert_eq!(binding, sample_binding());
        assert!(!simulated);

        // DeviceLost (-32005) must NOT fall back to gpu.inventory and must keep code -32005 + hint.
        let (mut session, mut peer) = Session::pair();
        let server = tokio::spawn(async move {
            let first = read_req(&mut peer).await.unwrap();
            assert_eq!(first.method, "gpu.observations");
            send_err(
                &mut peer,
                first.id,
                RpcError {
                    code: -32005,
                    message: format!("GPU {BDF} is absent"),
                    data: Some(json!({"kind": "device_lost"})),
                },
            )
            .await;
            assert!(read_req(&mut peer).await.is_none());
        });

        let err = lookup(&mut session, "stress.status", bdf(BDF), RUN_ID, None, false)
            .await
            .unwrap_err();
        drop(session);
        server.await.unwrap();
        match err {
            Error::Remote(rpc) => {
                assert_eq!(rpc.code, -32005);
                assert_eq!(rpc.data, Some(json!({"kind": "device_lost"})));
                assert!(
                    rpc.message.contains("--binding @job.json"),
                    "missing hint in {:?}",
                    rpc.message
                );
            }
            other => panic!("expected Remote(-32005), got {}", other.value()),
        }
    }
}
