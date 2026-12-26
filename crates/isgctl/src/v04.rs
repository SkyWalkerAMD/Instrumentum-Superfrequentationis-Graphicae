use crate::args::View;
use crate::args_v04::Command;
use crate::client::{Error, Session};
use crate::output;
use isg_protocol::v04::{
    AmdRange, AmdTuning, AmdTuningRead, AmdTuningState, AmdTuningWrite, GpuBinding,
    GpuObservations, GpuQuery, GpuVendor, StressLookup, StressPlan, StressStatus, VfAdjustment,
    VfDomain, VfRead, VfResult, VfTable, VfWrite, MAX_VF_POINTS,
};
use isg_protocol::{EmptyParams, PciBdf, TimeBasis, VfLock, WhoAmI};
use serde::{Deserialize, Serialize};
use std::io::Write;
use std::path::Path;

#[derive(Deserialize, Serialize)]
#[serde(untagged)]
enum BindingInput {
    Binding(GpuBinding),
    Status(Box<StressStatus>),
}

fn vendor_label(vendor: GpuVendor) -> &'static str {
    match vendor {
        GpuVendor::Nvidia => "nvidia",
        GpuVendor::Amd => "amd",
    }
}

fn domain_label(domain: VfDomain) -> &'static str {
    match domain {
        VfDomain::Graphics => "graphics",
        VfDomain::Memory => "memory",
        VfDomain::Crossbar => "crossbar",
        VfDomain::System => "system",
        VfDomain::Video => "video",
    }
}

fn table_label(table: VfTable) -> &'static str {
    match table {
        VfTable::Current => "current",
        VfTable::Base => "base",
    }
}

fn mode_label(simulated: bool) -> &'static str {
    if simulated {
        "simulator"
    } else {
        "hardware"
    }
}

fn time_basis_label(basis: TimeBasis) -> &'static str {
    match basis {
        TimeBasis::DirectRead => "direct_read",
        TimeBasis::SourceSample => "source_sample",
        TimeBasis::Unknown => "unknown",
    }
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
    run_session(&mut session, command, saved_binding, require_sim, json, out).await
}

async fn run_session(
    session: &mut Session,
    command: Command,
    saved_binding: Option<GpuBinding>,
    require_sim: bool,
    json: bool,
    out: &mut impl Write,
) -> Result<bool, Error> {
    let status = match command {
        Command::Inventory { device } => {
            let observations = inventory(session, device, require_sim).await?;
            return emit_inventory(out, &observations, json);
        }
        Command::Observations { device } => {
            let all_devices = device.is_none();
            let observations = match observe(session, device, require_sim).await {
                Err(e) if all_devices && e.gpu_observations_exceed_frame_limit() => {
                    observe_inventory(session, require_sim).await?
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
            let (binding, simulated) = resolve(session, device, require_sim).await?;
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
                session,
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
                session,
                "stress.cancel",
                device,
                run_id,
                saved_binding,
                require_sim,
            )
            .await?
        }
        Command::VfRead {
            device,
            domain,
            table,
            binding,
        } => {
            let (binding, simulated) =
                resolve_bound(session, device, GpuVendor::Nvidia, binding, require_sim).await?;
            let request = VfRead {
                binding,
                domain,
                table,
                require_sim,
            };
            request
                .validate()
                .map_err(|e| Error::Input(e.to_string()))?;
            let result: VfResult = session.request("vf.read", &request).await?;
            validate_vf_result(&result, &request.binding, simulated, domain, table, None)?;
            return emit_vf_result(out, &result, json);
        }
        Command::VfWrite {
            device,
            domain,
            points,
            binding,
        } => {
            let (binding, simulated) =
                resolve_bound(session, device, GpuVendor::Nvidia, binding, require_sim).await?;
            let request = VfWrite {
                binding,
                domain,
                points,
                require_sim,
            };
            request
                .validate()
                .map_err(|e| Error::Input(e.to_string()))?;
            let result: VfResult = session.request("vf.write", &request).await?;
            validate_vf_result(
                &result,
                &request.binding,
                simulated,
                domain,
                VfTable::Current,
                Some(&request.points),
            )?;
            return emit_vf_result(out, &result, json);
        }
        Command::AmdTuningRead { device, binding } => {
            let (binding, simulated) =
                resolve_bound(session, device, GpuVendor::Amd, binding, require_sim).await?;
            let request = AmdTuningRead {
                binding,
                require_sim,
            };
            request
                .validate()
                .map_err(|e| Error::Input(e.to_string()))?;
            let state: AmdTuningState = session.request("amd.tuning.read", &request).await?;
            validate_amd_tuning_state(&state, &request.binding, simulated, None)?;
            return emit_amd_tuning(out, &state, json);
        }
        Command::AmdTuningWrite {
            device,
            tuning,
            clamp,
            binding,
        } => {
            let (binding, simulated) =
                resolve_bound(session, device, GpuVendor::Amd, binding, require_sim).await?;
            let request = AmdTuningWrite {
                binding,
                require_sim,
                tuning,
                clamp,
            };
            request
                .validate()
                .map_err(|e| Error::Input(e.to_string()))?;
            let state: AmdTuningState = session.request("amd.tuning.write", &request).await?;
            let expected = (!request.clamp).then_some(&request.tuning);
            validate_amd_tuning_state(&state, &request.binding, simulated, expected)?;
            return emit_amd_tuning(out, &state, json);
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

async fn resolve_inventory(
    session: &mut Session,
    device: PciBdf,
    expected_vendor: GpuVendor,
    require_sim: bool,
) -> Result<(GpuBinding, bool), Error> {
    let observations = inventory(session, Some(device.clone()), require_sim).await?;
    let mut devices = observations.devices.into_iter();
    let gpu = devices
        .next()
        .ok_or_else(|| Error::Input(format!("no GPU is present at {device}")))?;
    if devices.next().is_some() {
        return Err(Error::Protocol(format!(
            "GPU inventory returned multiple entries for {device}"
        )));
    }
    if gpu.binding.bdf != device {
        return Err(Error::Protocol(format!(
            "GPU inventory returned {}, not requested {device}",
            gpu.binding.bdf
        )));
    }
    if gpu.binding.vendor != expected_vendor {
        return Err(Error::Input(format!(
            "GPU {device} is a {} device, not {}",
            vendor_label(gpu.binding.vendor),
            vendor_label(expected_vendor),
        )));
    }
    Ok((gpu.binding, observations.simulated))
}

async fn resolve_bound(
    session: &mut Session,
    device: PciBdf,
    expected_vendor: GpuVendor,
    binding: Option<GpuBinding>,
    require_sim: bool,
) -> Result<(GpuBinding, bool), Error> {
    match binding {
        Some(binding) => {
            if binding.vendor != expected_vendor {
                return Err(Error::Input(format!(
                    "binding vendor is {}, expected {}",
                    vendor_label(binding.vendor),
                    vendor_label(expected_vendor),
                )));
            }
            let simulated = daemon_mode(session, require_sim).await?;
            Ok((binding, simulated))
        }
        None => resolve_inventory(session, device, expected_vendor, require_sim).await,
    }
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

fn validate_vf_result(
    reply: &VfResult,
    expected_binding: &GpuBinding,
    expected_simulated: bool,
    expected_domain: VfDomain,
    expected_table: VfTable,
    written_points: Option<&[VfAdjustment]>,
) -> Result<(), Error> {
    reply
        .binding
        .validate()
        .map_err(|e| Error::Protocol(e.to_string()))?;
    if &reply.binding != expected_binding || reply.simulated != expected_simulated {
        return Err(Error::Protocol(
            "V/F reply identifies a different GPU binding or daemon mode".into(),
        ));
    }
    if reply.domain != expected_domain || reply.table != expected_table {
        return Err(Error::Protocol(
            "V/F reply identifies a different clock domain or table".into(),
        ));
    }
    if reply.source.trim().is_empty() {
        return Err(Error::Protocol("V/F reply lacks a source".into()));
    }
    if !(1..=MAX_VF_POINTS).contains(&reply.curve.points.len()) {
        return Err(Error::Protocol(
            "V/F reply must contain 1 to 256 curve points".into(),
        ));
    }
    match reply.curve.lock {
        VfLock::None => {}
        VfLock::Node { index } if index < reply.curve.points.len() => {}
        VfLock::Node { .. } => {
            return Err(Error::Protocol(
                "V/F reply lock references an out-of-range node".into(),
            ));
        }
        VfLock::Frequency { mhz } if mhz > 0 => {}
        VfLock::Frequency { .. } => {
            return Err(Error::Protocol(
                "V/F reply lock frequency must be positive".into(),
            ));
        }
    }
    for (index, point) in reply.curve.points.iter().enumerate() {
        let effective = point.base_mhz + point.offset_mhz;
        if !point.mv.is_finite()
            || point.mv <= 0.0
            || !point.base_mhz.is_finite()
            || point.base_mhz <= 0.0
            || !point.offset_mhz.is_finite()
            || !effective.is_finite()
            || effective <= 0.0
        {
            return Err(Error::Protocol(format!(
                "V/F reply contains invalid coordinates at point {index}"
            )));
        }
    }
    if let Some(written) = written_points {
        if reply.cached {
            return Err(Error::Protocol(
                "V/F write reply must not return a cached table".into(),
            ));
        }
        for adjustment in written {
            let point = reply
                .curve
                .points
                .get(usize::from(adjustment.index))
                .ok_or_else(|| {
                    Error::Protocol(format!(
                        "V/F write reply is missing written index {}",
                        adjustment.index
                    ))
                })?;
            if point.offset_mhz != f64::from(adjustment.offset_mhz) {
                return Err(Error::Protocol(format!(
                    "V/F write reply offset at index {} was {}, expected {}",
                    adjustment.index, point.offset_mhz, adjustment.offset_mhz
                )));
            }
        }
    }
    Ok(())
}

fn validate_amd_range(field: &str, range: Option<AmdRange>, value: i64) -> Result<(), Error> {
    let Some(range) = range else {
        return Ok(());
    };
    let min = i64::from(range.min);
    let max = i64::from(range.max);
    if min > max {
        return Err(Error::Protocol(format!(
            "AMD {field} capability range has reversed bounds"
        )));
    }
    match (range.step, range.step_origin) {
        (None, None) => {}
        (Some(0), _) => {
            return Err(Error::Protocol(format!(
                "AMD {field} capability range has a zero step"
            )));
        }
        (Some(step), Some(origin)) => {
            let step = i64::from(step);
            let origin = i64::from(origin);
            let first = min + (origin - min).rem_euclid(step);
            if first > max {
                return Err(Error::Protocol(format!(
                    "AMD {field} capability range contains no value at step {step}"
                )));
            }
            if (value - origin).rem_euclid(step) != 0 {
                return Err(Error::Protocol(format!(
                    "AMD {field} value {value} does not align with step {step} from {origin}"
                )));
            }
        }
        _ => {
            return Err(Error::Protocol(format!(
                "AMD {field} capability range has incomplete step information"
            )));
        }
    }
    if !(min..=max).contains(&value) {
        return Err(Error::Protocol(format!(
            "AMD {field} value {value} is outside reported range {min}..={max}"
        )));
    }
    Ok(())
}

fn validate_amd_tuning_state(
    reply: &AmdTuningState,
    expected_binding: &GpuBinding,
    expected_simulated: bool,
    expected_tuning: Option<&AmdTuning>,
) -> Result<(), Error> {
    reply
        .binding
        .validate()
        .map_err(|e| Error::Protocol(e.to_string()))?;
    if &reply.binding != expected_binding || reply.simulated != expected_simulated {
        return Err(Error::Protocol(
            "AMD tuning reply identifies a different GPU binding or daemon mode".into(),
        ));
    }
    reply
        .tuning
        .validate()
        .map_err(|e| Error::Protocol(e.to_string()))?;
    let caps = &reply.capabilities;
    validate_amd_range(
        "core_min_mhz",
        caps.core_min_mhz,
        i64::from(reply.tuning.core_min_mhz),
    )?;
    validate_amd_range(
        "core_max_mhz",
        caps.core_max_mhz,
        i64::from(reply.tuning.core_max_mhz),
    )?;
    validate_amd_range(
        "voltage_offset_mv",
        caps.voltage_offset_mv,
        i64::from(reply.tuning.voltage_offset_mv),
    )?;
    for anchor in &reply.tuning.fan_curve {
        validate_amd_range(
            "fan_temperature_c",
            caps.fan_temperature_c,
            i64::from(anchor.temperature_c),
        )?;
        validate_amd_range(
            "fan_duty_percent",
            caps.fan_duty_percent,
            i64::from(anchor.duty_percent),
        )?;
    }
    if expected_tuning.is_some_and(|expected| &reply.tuning != expected) {
        return Err(Error::Protocol(
            "AMD tuning write reply does not match requested tuning".into(),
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

fn emit_inventory(
    out: &mut impl Write,
    observations: &GpuObservations,
    json: bool,
) -> Result<bool, Error> {
    if json {
        return emit(out, observations, true);
    }
    writeln!(
        out,
        "GPU inventory ({})",
        mode_label(observations.simulated)
    )
    .map_err(Error::Output)?;
    if observations.devices.is_empty() {
        writeln!(out, "No matching GPUs").map_err(Error::Output)?;
        out.flush().map_err(Error::Output)?;
        return Ok(true);
    }
    let rows = observations
        .devices
        .iter()
        .map(|gpu| {
            let binding = &gpu.binding;
            let uuid = binding
                .uuid
                .as_deref()
                .map(output::clean)
                .unwrap_or_else(|| "unavailable".into());
            vec![
                vendor_label(binding.vendor).into(),
                binding.bdf.to_string(),
                uuid,
                binding.generation.to_string(),
                output::clean(&gpu.provider),
            ]
        })
        .collect::<Vec<_>>();
    output::table(
        out,
        &["VENDOR", "BDF", "UUID", "GENERATION", "PROVIDER"],
        &rows,
    )
    .map_err(Error::Output)?;
    out.flush().map_err(Error::Output)?;
    Ok(true)
}

fn emit_vf_result(out: &mut impl Write, result: &VfResult, json: bool) -> Result<bool, Error> {
    if json {
        return emit(out, result, true);
    }
    let binding = &result.binding;
    let uuid = binding
        .uuid
        .as_deref()
        .map(output::clean)
        .unwrap_or_else(|| "unavailable".into());
    let lock = match result.curve.lock {
        VfLock::None => "none".into(),
        VfLock::Node { index } => format!("node {index}"),
        VfLock::Frequency { mhz } => format!("{mhz} MHz"),
    };
    writeln!(out, "V/F table ({})", mode_label(result.simulated)).map_err(Error::Output)?;
    let meta = vec![
        vec!["vendor".into(), vendor_label(binding.vendor).into()],
        vec!["bdf".into(), binding.bdf.to_string()],
        vec!["uuid".into(), uuid],
        vec!["generation".into(), binding.generation.to_string()],
        vec!["domain".into(), domain_label(result.domain).into()],
        vec!["table".into(), table_label(result.table).into()],
        vec!["lock".into(), lock],
        vec!["source".into(), output::clean(&result.source)],
        vec!["sampled_at_ns".into(), result.sampled_at_ns.to_string()],
        vec!["cache_age_ms".into(), result.cache_age_ms.to_string()],
        vec!["cached".into(), result.cached.to_string()],
    ];
    output::table(out, &["FIELD", "VALUE"], &meta).map_err(Error::Output)?;
    writeln!(out).map_err(Error::Output)?;
    let rows = result
        .curve
        .points
        .iter()
        .enumerate()
        .map(|(index, point)| {
            vec![
                index.to_string(),
                point.mv.to_string(),
                point.base_mhz.to_string(),
                point.offset_mhz.to_string(),
                (point.base_mhz + point.offset_mhz).to_string(),
            ]
        })
        .collect::<Vec<_>>();
    output::table(
        out,
        &["INDEX", "mV", "BASE MHz", "OFFSET MHz", "EFFECTIVE MHz"],
        &rows,
    )
    .map_err(Error::Output)?;
    out.flush().map_err(Error::Output)?;
    Ok(true)
}

fn amd_cap_row(control: &str, range: Option<AmdRange>) -> Vec<String> {
    match range {
        Some(range) => vec![
            control.into(),
            range.min.to_string(),
            range.max.to_string(),
            range
                .step
                .map(|step| step.to_string())
                .unwrap_or_else(|| "-".into()),
            range
                .step_origin
                .map(|origin| origin.to_string())
                .unwrap_or_else(|| "-".into()),
        ],
        None => vec![
            control.into(),
            "-".into(),
            "-".into(),
            "-".into(),
            "-".into(),
        ],
    }
}

fn emit_amd_tuning(
    out: &mut impl Write,
    state: &AmdTuningState,
    json: bool,
) -> Result<bool, Error> {
    if json {
        return emit(out, state, true);
    }
    let binding = &state.binding;
    let uuid = binding
        .uuid
        .as_deref()
        .map(output::clean)
        .unwrap_or_else(|| "unavailable".into());
    writeln!(out, "AMD tuning ({})", mode_label(state.simulated)).map_err(Error::Output)?;
    let meta = vec![
        vec!["vendor".into(), vendor_label(binding.vendor).into()],
        vec!["bdf".into(), binding.bdf.to_string()],
        vec!["uuid".into(), uuid],
        vec!["generation".into(), binding.generation.to_string()],
        vec![
            "core_min_mhz".into(),
            format!("{} MHz", state.tuning.core_min_mhz),
        ],
        vec![
            "core_max_mhz".into(),
            format!("{} MHz", state.tuning.core_max_mhz),
        ],
        vec![
            "voltage_offset_mv".into(),
            format!("{} mV", state.tuning.voltage_offset_mv),
        ],
    ];
    output::table(out, &["FIELD", "VALUE"], &meta).map_err(Error::Output)?;
    writeln!(out, "\nCapabilities").map_err(Error::Output)?;
    let caps = &state.capabilities;
    let cap_rows = vec![
        amd_cap_row("core_min_mhz", caps.core_min_mhz),
        amd_cap_row("core_max_mhz", caps.core_max_mhz),
        amd_cap_row("voltage_offset_mv", caps.voltage_offset_mv),
        amd_cap_row("fan_temperature_c", caps.fan_temperature_c),
        amd_cap_row("fan_duty_percent", caps.fan_duty_percent),
    ];
    output::table(out, &["CONTROL", "MIN", "MAX", "STEP", "ORIGIN"], &cap_rows)
        .map_err(Error::Output)?;
    writeln!(out, "\nFan curve").map_err(Error::Output)?;
    let fan_rows = state
        .tuning
        .fan_curve
        .iter()
        .enumerate()
        .map(|(index, anchor)| {
            vec![
                index.to_string(),
                anchor.temperature_c.to_string(),
                anchor.duty_percent.to_string(),
            ]
        })
        .collect::<Vec<_>>();
    output::table(out, &["POINT", "TEMP C", "DUTY %"], &fan_rows).map_err(Error::Output)?;
    out.flush().map_err(Error::Output)?;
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
    writeln!(
        out,
        "GPU telemetry ({})",
        mode_label(observations.simulated)
    )
    .map_err(Error::Output)?;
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
                    time_basis_label(r.time_basis).into(),
                    r.sample_seq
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
                "TIME BASIS",
                "SEQ",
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
    use isg_protocol::v04::{
        AmdFanAnchor, AmdTuningCaps, ComputeBackend, GpuObservation, GpuVendor, StressWorkload,
        TerminationReason,
    };
    use isg_protocol::{
        read_frame, write_frame, EffectiveRole, Reading, Request, Response, RpcError, SampleStatus,
        StreamKey, VfCurve, VfPoint,
    };
    use serde_json::{json, Value};
    use std::fs;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU64, Ordering};

    const BDF: &str = "0000:21:00.0";
    const OTHER_BDF: &str = "0000:40:00.0";
    const AMD_BDF: &str = "0000:7e:00.0";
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

    fn sample_amd_binding() -> GpuBinding {
        GpuBinding {
            bdf: bdf(AMD_BDF),
            uuid: Some("SIM-AMD-7E00".into()),
            generation: 9_007_199_254_740_993,
            vendor: GpuVendor::Amd,
        }
    }

    fn sample_vf_result(simulated: bool, cached: bool, offset_mhz: f64) -> VfResult {
        VfResult {
            binding: sample_binding(),
            simulated,
            domain: VfDomain::Graphics,
            table: VfTable::Current,
            curve: VfCurve {
                points: vec![
                    VfPoint {
                        mv: 700.0,
                        base_mhz: 1100.0,
                        offset_mhz,
                    },
                    VfPoint {
                        mv: 800.0,
                        base_mhz: 1350.0,
                        offset_mhz: 0.0,
                    },
                ],
                lock: VfLock::None,
            },
            sampled_at_ns: 6_000_000,
            cache_age_ms: 0,
            cached,
            source: "sim.nvidia.graphics.current".into(),
        }
    }

    fn sample_amd_caps() -> AmdTuningCaps {
        let range = |min, max, step, origin| AmdRange {
            min,
            max,
            step: Some(step),
            step_origin: Some(origin),
        };
        AmdTuningCaps {
            core_min_mhz: Some(range(300, 2500, 25, 300)),
            core_max_mhz: Some(range(500, 3000, 25, 500)),
            voltage_offset_mv: Some(range(-150, 50, 5, 0)),
            fan_temperature_c: Some(range(20, 100, 1, 20)),
            fan_duty_percent: Some(range(0, 100, 1, 0)),
        }
    }

    fn sample_amd_tuning() -> AmdTuning {
        AmdTuning {
            core_min_mhz: 500,
            core_max_mhz: 2400,
            voltage_offset_mv: -25,
            fan_curve: [(35, 0), (50, 25), (65, 50), (80, 75), (95, 100)].map(
                |(temperature_c, duty_percent)| AmdFanAnchor {
                    temperature_c,
                    duty_percent,
                },
            ),
        }
    }

    fn sample_amd_state(simulated: bool, tuning: AmdTuning) -> AmdTuningState {
        AmdTuningState {
            binding: sample_amd_binding(),
            simulated,
            capabilities: sample_amd_caps(),
            tuning,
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

    #[tokio::test]
    async fn resolve_inventory_aborts_on_wrong_vendor_before_sending_target_rpc() {
        let (mut session, mut peer) = Session::pair();
        let inv = json!({
            "simulated": true,
            "devices": [{
                "binding": sample_amd_binding(),
                "provider": "sim-amdgpu",
                "readings": []
            }]
        });
        let server = tokio::spawn(async move {
            let first = read_req(&mut peer).await.unwrap();
            assert_eq!(first.method, "gpu.inventory");
            assert_eq!(
                first.params,
                json!({"device": AMD_BDF, "require_sim": true})
            );
            send_ok(&mut peer, first.id, inv).await;
            assert!(read_req(&mut peer).await.is_none());
        });

        let mut out = Vec::new();
        let err = run_session(
            &mut session,
            Command::VfRead {
                device: bdf(AMD_BDF),
                domain: VfDomain::Graphics,
                table: VfTable::Current,
                binding: None,
            },
            None,
            true,
            true,
            &mut out,
        )
        .await
        .unwrap_err();
        drop(session);
        server.await.unwrap();
        assert!(matches!(err, Error::Input(_)));
        assert!(out.is_empty());
    }

    #[tokio::test]
    async fn vf_and_amd_commands_with_binding_check_whoami_and_abort_under_sim_guard() {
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

        let mut out = Vec::new();
        let err = run_session(
            &mut session,
            Command::AmdTuningRead {
                device: bdf(AMD_BDF),
                binding: Some(sample_amd_binding()),
            },
            None,
            true,
            true,
            &mut out,
        )
        .await
        .unwrap_err();
        drop(session);
        server.await.unwrap();
        assert!(matches!(err, Error::Protocol(_)));
    }

    #[test]
    fn validate_vf_result_rejects_cached_writes_offset_mismatches_and_malformed_curves() {
        let binding = sample_binding();
        let written = [VfAdjustment {
            index: 0,
            offset_mhz: -15,
        }];
        let ok = sample_vf_result(true, false, -15.0);
        expect_ok(validate_vf_result(
            &ok,
            &binding,
            true,
            VfDomain::Graphics,
            VfTable::Current,
            Some(&written),
        ));

        // Cached write reply is rejected, while cached read reply is allowed.
        let cached = sample_vf_result(true, true, -15.0);
        expect_ok(validate_vf_result(
            &cached,
            &binding,
            true,
            VfDomain::Graphics,
            VfTable::Current,
            None,
        ));
        assert!(matches!(
            validate_vf_result(
                &cached,
                &binding,
                true,
                VfDomain::Graphics,
                VfTable::Current,
                Some(&written)
            ),
            Err(Error::Protocol(_))
        ));

        // Wrong offset at written index or missing written index.
        let wrong_offset = sample_vf_result(true, false, -10.0);
        assert!(matches!(
            validate_vf_result(
                &wrong_offset,
                &binding,
                true,
                VfDomain::Graphics,
                VfTable::Current,
                Some(&written)
            ),
            Err(Error::Protocol(_))
        ));
        assert!(matches!(
            validate_vf_result(
                &ok,
                &binding,
                true,
                VfDomain::Graphics,
                VfTable::Current,
                Some(&[VfAdjustment {
                    index: 2,
                    offset_mhz: 0
                }])
            ),
            Err(Error::Protocol(_))
        ));

        // Wrong binding, mode, domain, table, empty source, empty points, invalid point, invalid lock.
        let mut wrong_mode = ok.clone();
        wrong_mode.simulated = false;
        let mut wrong_domain = ok.clone();
        wrong_domain.domain = VfDomain::Memory;
        let mut wrong_table = ok.clone();
        wrong_table.table = VfTable::Base;
        let mut empty_source = ok.clone();
        empty_source.source = "   ".into();
        let mut empty_points = ok.clone();
        empty_points.curve.points.clear();
        let mut non_positive_eff = ok.clone();
        non_positive_eff.curve.points[0].offset_mhz = -1100.0;
        let mut bad_node_lock = ok.clone();
        bad_node_lock.curve.lock = VfLock::Node { index: 5 };
        let mut bad_freq_lock = ok.clone();
        bad_freq_lock.curve.lock = VfLock::Frequency { mhz: 0 };

        for bad in [
            wrong_mode,
            wrong_domain,
            wrong_table,
            empty_source,
            empty_points,
            non_positive_eff,
            bad_node_lock,
            bad_freq_lock,
        ] {
            assert!(matches!(
                validate_vf_result(
                    &bad,
                    &binding,
                    true,
                    VfDomain::Graphics,
                    VfTable::Current,
                    None
                ),
                Err(Error::Protocol(_))
            ));
        }
    }

    #[test]
    fn validate_amd_tuning_state_checks_ranges_step_grid_and_unclamped_equality() {
        let binding = sample_amd_binding();
        let requested = sample_amd_tuning();
        let state = sample_amd_state(true, requested.clone());
        expect_ok(validate_amd_tuning_state(
            &state,
            &binding,
            true,
            Some(&requested),
        ));

        // Clamped write accepts a different valid in-range reply; unclamped write rejects it.
        let mut clamped_tuning = requested.clone();
        clamped_tuning.voltage_offset_mv = -150;
        let clamped_state = sample_amd_state(true, clamped_tuning);
        expect_ok(validate_amd_tuning_state(
            &clamped_state,
            &binding,
            true,
            None,
        ));
        assert!(matches!(
            validate_amd_tuning_state(&clamped_state, &binding, true, Some(&requested)),
            Err(Error::Protocol(_))
        ));

        // Out-of-range value, off-step value, reversed range, zero step, partial step metadata.
        let mut out_of_range = state.clone();
        out_of_range.tuning.voltage_offset_mv = -155;
        let mut off_step = state.clone();
        off_step.tuning.voltage_offset_mv = -23;
        let mut reversed_range = state.clone();
        reversed_range.capabilities.core_min_mhz = Some(AmdRange {
            min: 2500,
            max: 300,
            step: None,
            step_origin: None,
        });
        let mut zero_step = state.clone();
        zero_step.capabilities.core_min_mhz = Some(AmdRange {
            min: 300,
            max: 2500,
            step: Some(0),
            step_origin: Some(300),
        });
        let mut incomplete_step = state.clone();
        incomplete_step.capabilities.core_min_mhz = Some(AmdRange {
            min: 300,
            max: 2500,
            step: Some(25),
            step_origin: None,
        });
        let mut wrong_mode = state.clone();
        wrong_mode.simulated = false;

        for bad in [
            out_of_range,
            off_step,
            reversed_range,
            zero_step,
            incomplete_step,
            wrong_mode,
        ] {
            assert!(matches!(
                validate_amd_tuning_state(&bad, &binding, true, None),
                Err(Error::Protocol(_))
            ));
        }

        // Physical readback may omit optional ranges (None).
        let mut physical = sample_amd_state(false, requested);
        physical.capabilities.voltage_offset_mv = None;
        expect_ok(validate_amd_tuning_state(&physical, &binding, false, None));
    }

    #[test]
    fn human_formatters_escape_control_characters_and_render_tables() {
        let mut inv_out = Vec::new();
        let inv = GpuObservations {
            simulated: true,
            devices: vec![GpuObservation {
                binding: GpuBinding {
                    bdf: bdf(BDF),
                    uuid: Some("GPU\x1b[31m-evil".into()),
                    generation: 7,
                    vendor: GpuVendor::Nvidia,
                },
                provider: "sim\n.nvml".into(),
                readings: Vec::new(),
            }],
        };
        expect_ok(emit_inventory(&mut inv_out, &inv, false));
        let inv_text = String::from_utf8(inv_out).unwrap();
        assert!(!inv_text.contains('\x1b'));
        assert!(inv_text.contains("VENDOR") && inv_text.contains("\\u{1b}[31m"));
        assert!(inv_text.contains("sim\\n.nvml"));

        let mut vf_out = Vec::new();
        let mut vf = sample_vf_result(true, false, -15.0);
        vf.source = "sim\x1b[2J.graphics".into();
        expect_ok(emit_vf_result(&mut vf_out, &vf, false));
        let vf_text = String::from_utf8(vf_out).unwrap();
        assert!(!vf_text.contains('\x1b'));
        assert!(vf_text.contains("EFFECTIVE MHz") && vf_text.contains("1085"));
        assert!(vf_text.contains("\\u{1b}[2J"));

        let mut amd_out = Vec::new();
        let mut amd = sample_amd_state(true, sample_amd_tuning());
        amd.binding.uuid = Some("SIM\r\nAMD".into());
        expect_ok(emit_amd_tuning(&mut amd_out, &amd, false));
        let amd_text = String::from_utf8(amd_out).unwrap();
        assert!(amd_text.contains("Capabilities") && amd_text.contains("Fan curve"));
        assert!(amd_text.contains("SIM\\r\\nAMD"));

        let mut obs_out = Vec::new();
        let obs = GpuObservations {
            simulated: false,
            devices: vec![GpuObservation {
                binding: sample_amd_binding(),
                provider: "amdgpu-sysfs".into(),
                readings: vec![
                    Reading {
                        key: StreamKey {
                            provider: "amdgpu-sysfs".into(),
                            device_id: AMD_BDF.into(),
                            channel_id: "edge".into(),
                            metric: "gpu_temperature".into(),
                            unit: "C".into(),
                        },
                        bus_epoch: 1,
                        provider_epoch: "amd1".into(),
                        sample_seq: Some(42),
                        value: Some(55.5),
                        collected_at_mono_ns: Some(9_000),
                        time_basis: TimeBasis::DirectRead,
                        status: SampleStatus::Ok,
                        ttl_ns: 1_000_000_000,
                    },
                    Reading {
                        key: StreamKey {
                            provider: "nvml".into(),
                            device_id: AMD_BDF.into(),
                            channel_id: "card0".into(),
                            metric: "power".into(),
                            unit: "W".into(),
                        },
                        bus_epoch: 1,
                        provider_epoch: "nv1".into(),
                        sample_seq: Some(7),
                        value: Some(120.0),
                        collected_at_mono_ns: Some(9_001),
                        time_basis: TimeBasis::SourceSample,
                        status: SampleStatus::Ok,
                        ttl_ns: 1_000_000_000,
                    },
                    Reading {
                        key: StreamKey {
                            provider: "amdgpu-sysfs".into(),
                            device_id: AMD_BDF.into(),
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
        };
        expect_ok(emit_observations(&mut obs_out, &obs, false));
        let obs_text = String::from_utf8(obs_out).unwrap();
        for token in [
            "TIME BASIS",
            "SEQ",
            "MONOTONIC ns",
            "TTL ns",
            "direct_read",
            "42",
            "source_sample",
            "7",
            "unknown",
            "Unsupported",
        ] {
            assert!(obs_text.contains(token), "missing {token} in {obs_text:?}");
        }
        let mut obs_json = Vec::new();
        expect_ok(emit_observations(&mut obs_json, &obs, true));
        let parsed: GpuObservations = serde_json::from_slice(&obs_json).unwrap();
        assert_eq!(parsed, obs);
    }
}
