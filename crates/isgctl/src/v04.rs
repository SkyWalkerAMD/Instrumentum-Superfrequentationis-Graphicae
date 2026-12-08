use crate::args::View;
use crate::args_v04::Command;
use crate::client::{Error, Session};
use crate::output;
use isg_protocol::v04::{
    GpuBinding, GpuObservations, GpuQuery, StressLookup, StressPlan, StressStatus,
};
use isg_protocol::PciBdf;
use serde::Serialize;
use std::io::Write;
use std::path::Path;

pub(crate) async fn run(
    socket: &Path,
    command: Command,
    require_sim: bool,
    json: bool,
    out: &mut impl Write,
) -> Result<bool, Error> {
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
        Command::Status { device, run_id } => {
            lookup(&mut session, "stress.status", device, run_id, require_sim).await?
        }
        Command::Cancel { device, run_id } => {
            lookup(&mut session, "stress.cancel", device, run_id, require_sim).await?
        }
    };
    // A well-formed status is useful even when the workload failed or is still running.
    // StressStatus serializes the independently derived `passed` verdict for both views.
    emit(out, &status, json)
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

/// Keep each RPC inside the frame limit. Publish the combined snapshot only after
/// every device still matches the inventory on this connection.
async fn observe_inventory(
    session: &mut Session,
    require_sim: bool,
) -> Result<GpuObservations, Error> {
    let query = GpuQuery {
        device: None,
        require_sim,
    };
    let mut inventory: GpuObservations = session.request("gpu.inventory", &query).await?;
    query
        .validate_inventory_response(&inventory)
        .map_err(|e| Error::Protocol(e.to_string()))?;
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

async fn resolve(
    session: &mut Session,
    device: PciBdf,
    require_sim: bool,
) -> Result<(GpuBinding, bool), Error> {
    let observations = observe(session, Some(device.clone()), require_sim).await?;
    // The validated filtered inventory has at most one entry. Its full binding
    // lets the daemon detect replacement between this query and the stress RPC.
    let gpu = observations
        .devices
        .into_iter()
        .next()
        .ok_or_else(|| Error::Input(format!("no GPU is present at {device}")))?;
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

async fn lookup(
    session: &mut Session,
    method: &str,
    device: PciBdf,
    run_id: u64,
    require_sim: bool,
) -> Result<StressStatus, Error> {
    let (binding, simulated) = resolve(session, device, require_sim).await?;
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
