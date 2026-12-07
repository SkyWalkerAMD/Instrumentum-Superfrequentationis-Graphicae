use crate::args::{Call, View};
use crate::live;
use crate::output;
use isg_protocol::{
    parse_json, read_frame, write_frame, ApplyOutcome, ApplyReport, GuardDetail, Notification,
    PciBdf, ProbeResult, Response, RpcError, ScenarioResult, StatusResult, TelemetryFrame, VfCurve,
    VfPlan, VfPreview, WhoAmI,
};
use serde::de::DeserializeOwned;
use serde_json::{json, Value};
use std::io::{self, IsTerminal, Write};
use std::path::Path;
use std::time::Duration;
use tokio::io::AsyncRead;
use tokio::net::UnixStream;
use tokio::time::timeout;

const REPLY_WAIT: Duration = Duration::from_secs(30);

pub enum Error {
    Input(String),
    Connection(String),
    Protocol(String),
    Remote(RpcError),
    Output(io::Error),
}

impl Error {
    fn after_send(mut self, call: &Call) -> Self {
        let transaction = call
            .request
            .params
            .get("transaction")
            .and_then(Value::as_str);
        if let (Some(tx), Self::Connection(message) | Self::Protocol(message)) =
            (transaction, &mut self)
        {
            message.push_str(&format!(". Completion of transaction {tx:?} is unknown"));
        }
        self
    }

    pub fn value(&self) -> Value {
        let (source, message) = match self {
            Self::Input(s) => ("input", s.as_str()),
            Self::Connection(s) => ("transport", s.as_str()),
            Self::Protocol(s) => ("protocol", s.as_str()),
            Self::Remote(rpc) => return json!({"error":rpc, "source":"daemon"}),
            Self::Output(e) => return json!({"error":{"message":e.to_string()}, "source":"output"}),
        };
        json!({"error":{"message":message}, "source":source})
    }
}

async fn receive(
    stream: &mut (impl AsyncRead + Unpin),
    expected: &str,
    wait: Duration,
) -> Result<Value, Error> {
    let raw = timeout(wait, read_frame(stream))
        .await
        .map_err(|_| Error::Connection(format!("timed out waiting for {expected}")))?
        .map_err(|e| match e.kind() {
            io::ErrorKind::InvalidData | io::ErrorKind::UnexpectedEof => {
                Error::Protocol(format!("invalid {expected} frame: {e}"))
            }
            _ => Error::Connection(format!("reading {expected}: {e}")),
        })?
        .ok_or_else(|| Error::Connection(format!("daemon closed the socket before {expected}")))?;
    parse_json(&raw, 32).map_err(|e| Error::Protocol(format!("invalid {expected} JSON: {e}")))
}

fn decoded<T: DeserializeOwned>(value: &Value, label: &str) -> Result<T, Error> {
    T::deserialize(value).map_err(|e| Error::Protocol(format!("invalid {label}: {e}")))
}

fn response(value: Value, id: u64) -> Result<Value, Error> {
    let envelope: Response = serde_json::from_value(value)
        .map_err(|e| Error::Protocol(format!("invalid response envelope: {e}")))?;
    let (version, received_id, result) = match envelope {
        Response::Success(s) => (s.jsonrpc, Some(s.id), Ok(s.result)),
        Response::Failure(f) => (f.jsonrpc, f.id, Err(Error::Remote(f.error))),
    };
    if version != "2.0" {
        return Err(Error::Protocol(
            "unexpected JSON-RPC response version".into(),
        ));
    }
    if received_id != Some(id) {
        return Err(Error::Protocol(format!(
            "response id {received_id:?} does not match request {id}"
        )));
    }
    result
}

fn matches_device(call: &Call, bdf: &PciBdf) -> bool {
    call.request
        .params
        .get("device")
        .and_then(Value::as_str)
        .is_none_or(|requested| requested == bdf.as_str())
}

fn check_result(call: &Call, result: &Value) -> Result<bool, Error> {
    match call.view {
        View::Probe => {
            let probe: ProbeResult = decoded(result, "capability result")?;
            if probe
                .devices
                .iter()
                .any(|d| !matches_device(call, &d.identity.bdf))
            {
                return Err(Error::Protocol(
                    "capability result contains an unrequested GPU".into(),
                ));
            }
        }
        View::Status => {
            let status: StatusResult = decoded(result, "status result")?;
            if status
                .devices
                .iter()
                .any(|d| !matches_device(call, &d.identity.bdf))
            {
                return Err(Error::Protocol(
                    "status result contains an unrequested GPU".into(),
                ));
            }
        }
        View::Trial | View::Reset => {
            let report: ApplyReport = decoded(result, "transaction report")?;
            if !matches_device(call, &report.bdf)
                || call
                    .request
                    .params
                    .get("transaction")
                    .and_then(Value::as_str)
                    .is_some_and(|id| id != report.transaction)
            {
                return Err(Error::Protocol(
                    "report identifies a different GPU or transaction".into(),
                ));
            }
            return Ok(report.outcome == ApplyOutcome::Applied
                || (call.view == View::Reset && report.outcome == ApplyOutcome::Restored));
        }
        View::Confirm => {
            if result.get("transaction") != call.request.params.get("transaction") {
                return Err(Error::Protocol(
                    "confirmation identifies a different transaction".into(),
                ));
            }
            return result["confirmed"]
                .as_bool()
                .ok_or_else(|| Error::Protocol("missing boolean confirmation result".into()));
        }
        View::Curve => {
            decoded::<VfCurve>(result, "edited curve")?;
        }
        View::Plan => {
            let plan: VfPlan = decoded(result, "V/F plan")?;
            if plan.point_count != plan.predicted_mhz.len()
                || plan.point_count != plan.error_mhz.len()
            {
                return Err(Error::Protocol(
                    "V/F predictions and errors must cover each point".into(),
                ));
            }
        }
        View::Whoami => {
            decoded::<WhoAmI>(result, "connection identity")?;
        }
        View::GuardDetail => {
            let detail: GuardDetail = decoded(result, "safeguard detail")?;
            if !matches_device(call, &detail.device) {
                return Err(Error::Protocol(
                    "safeguard result identifies a different GPU".into(),
                ));
            }
        }
        View::Scenario => {
            let scenario: ScenarioResult = decoded(result, "scenario result")?;
            if !matches_device(call, &scenario.device)
                || result["scenario"] != call.request.params["scenario"]
            {
                return Err(Error::Protocol(
                    "scenario result identifies a different GPU or scenario".into(),
                ));
            }
        }
        View::Preview => {
            let preview: VfPreview = decoded(result, "V/F preview")?;
            let n = isg_vf_engine::MAX_POINTS;
            if !matches_device(call, &preview.device)
                || preview.voltage_mv.len() != n
                || preview.target_mhz.len() != n
                || preview.plan.point_count != n
                || preview.plan.predicted_mhz.len() != n
                || preview.plan.error_mhz.len() != n
            {
                return Err(Error::Protocol(
                    "expected 256 target, prediction and error points for the requested GPU".into(),
                ));
            }
        }
        View::Fields | View::FanPreview => {}
        View::Watch { .. } => {
            if result.get("subscribed").and_then(Value::as_bool) != Some(true) {
                return Err(Error::Protocol(
                    "watch acknowledgement must contain subscribed=true".into(),
                ));
            }
        }
    }
    Ok(true)
}

pub(crate) async fn next_frame(
    stream: &mut (impl AsyncRead + Unpin),
    wait: Duration,
) -> Result<(Value, TelemetryFrame), Error> {
    let value = receive(stream, "telemetry notification", wait).await?;
    let notification: Notification = serde_json::from_value(value)
        .map_err(|e| Error::Protocol(format!("invalid notification envelope: {e}")))?;
    if notification.jsonrpc != "2.0" || notification.method != "telemetry" {
        return Err(Error::Protocol(
            "expected a JSON-RPC 2.0 telemetry notification".into(),
        ));
    }
    let frame = decoded(&notification.params, "telemetry frame")?;
    Ok((notification.params, frame))
}

pub async fn run(
    socket: &Path,
    call: &Call,
    json: bool,
    out: &mut impl Write,
) -> Result<bool, Error> {
    let mut stream = timeout(REPLY_WAIT, UnixStream::connect(socket))
        .await
        .map_err(|_| Error::Connection(format!("timed out connecting to {socket:?}")))?
        .map_err(|e| Error::Connection(format!("connecting to {socket:?}: {e}")))?;
    timeout(REPLY_WAIT, write_frame(&mut stream, &call.request))
        .await
        .map_err(|_| Error::Connection("timed out sending the request".into()).after_send(call))?
        .map_err(|e| Error::Connection(format!("sending the request: {e}")).after_send(call))?;
    let result = receive(&mut stream, "response", REPLY_WAIT)
        .await
        .and_then(|value| response(value, call.request.id))
        .map_err(|e| e.after_send(call))?;
    let success = check_result(call, &result).map_err(|e| e.after_send(call))?;
    let View::Watch {
        count,
        interval_ms,
        live,
    } = call.view
    else {
        output::result(out, &result, call.view, json).map_err(Error::Output)?;
        return Ok(success);
    };

    let wait = Duration::from_millis(interval_ms).saturating_add(REPLY_WAIT);
    if live && !json && io::stdout().is_terminal() {
        let device = call.request.params["device"]
            .as_str()
            .unwrap_or("all devices");
        return live::watch(out, &mut stream, device, wait, count).await;
    }
    let mut seen = 0;
    while count.is_none_or(|limit| seen < limit) {
        let (value, _) = next_frame(&mut stream, wait).await?;
        output::result(out, &value, call.view, json).map_err(Error::Output)?;
        seen += 1;
    }
    Ok(true)
}
