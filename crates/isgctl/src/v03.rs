use crate::accept::Options;
use crate::args::{Call, Task, View};
use crate::client::{decoded, Error};
use crate::offline::LocalResult;
use crate::recording::{Download, Export, ReplayOptions};
use clap::{ArgGroup, Args, Subcommand, ValueEnum};
use isg_protocol::*;
use serde_json::Value;
use std::fs::File;
use std::io::{self, BufReader};
use std::path::{Path, PathBuf};

#[derive(Clone, Copy, ValueEnum)]
pub enum Mode {
    Sim,
    Hardware,
}

#[derive(Args)]
#[command(group(ArgGroup::new("accept_mode").args(["mode", "sim", "hardware"])))]
pub struct AcceptArgs {
    /// Required daemon mode, checked on the live connection before any write.
    #[arg(long, value_enum)]
    mode: Option<Mode>,
    /// Run against hardware. Multiple physical GPUs require explicit selection.
    #[arg(long)]
    hardware: bool,
    /// Select a GPU by its full PCI address.
    #[arg(long, value_name = "BDF")]
    device: Option<PciBdf>,
    /// Run read-only v0.4 checks without reversible writes or compute stress workloads.
    #[arg(long)]
    readonly: bool,
    /// Minimum verified work units for AMD v0.4 compute stress steps.
    #[arg(
        long,
        value_name = "N",
        conflicts_with = "readonly",
        value_parser = clap::value_parser!(u64).range(1..=MAX_EXPECTED_WORK)
    )]
    stress_work: Option<u64>,
    /// Stress workload deadline in milliseconds for AMD v0.4 compute stress steps.
    #[arg(
        long,
        value_name = "MS",
        conflicts_with = "readonly",
        value_parser = clap::value_parser!(u64)
            .range(crate::accept::MIN_STRESS_TIMEOUT_MS..=MAX_STRESS_TIMEOUT_MS)
    )]
    stress_timeout_ms: Option<u64>,
    /// Duration of the unconfirmed reversible trial in seconds.
    #[arg(
        long,
        conflicts_with = "readonly",
        value_parser = clap::value_parser!(u32).range(1..)
    )]
    reversible_trial_secs: Option<u32>,
}

impl AcceptArgs {
    pub fn options(self, sim: bool) -> Result<Options, String> {
        // A global flag can precede `accept`, outside the subcommand's local group.
        let mode = match (self.mode, sim, self.hardware) {
            (Some(Mode::Sim), false, false) | (None, true, false) => AcceptanceMode::Sim,
            (Some(Mode::Hardware), false, false) | (None, false, true) => AcceptanceMode::Hardware,
            _ => return Err("accept requires exactly one of --sim, --hardware or --mode".into()),
        };
        Ok(Options {
            mode,
            device: self.device,
            seconds: self.reversible_trial_secs.unwrap_or(15),
            readonly: self.readonly,
            stress_work: self
                .stress_work
                .unwrap_or(crate::accept::DEFAULT_STRESS_WORK),
            stress_timeout_ms: self
                .stress_timeout_ms
                .unwrap_or(crate::accept::DEFAULT_STRESS_TIMEOUT_MS),
        })
    }
}

#[derive(Subcommand)]
pub enum Scan {
    /// Start a reversible scan with optional lower safety limits.
    Start {
        #[arg(long, value_name = "BDF")]
        device: PciBdf,
        #[arg(long, default_value_t = ScanLimits::default().max_temp_mc, value_parser = clap::value_parser!(u32).range(1..))]
        max_temp_mc: u32,
        #[arg(long, default_value_t = ScanLimits::default().max_power_mw, value_parser = clap::value_parser!(u32).range(1..))]
        max_power_mw: u32,
        #[arg(long, default_value_t = ScanLimits::default().max_voltage_mv, value_parser = clap::value_parser!(u32).range(1..))]
        max_voltage_mv: u32,
    },
    /// Read the most recent progress and restoration result for one GPU.
    Status {
        #[arg(long, value_name = "BDF")]
        device: PciBdf,
    },
    /// Request cancellation. Observe status until baseline restoration completes.
    Cancel {
        #[arg(long, value_name = "BDF")]
        device: PciBdf,
        #[arg(long, value_parser = clap::value_parser!(u64).range(1..))]
        job_id: u64,
    },
    /// Try a completed scan candidate through the normal V/F transaction watchdog.
    ApplyResult {
        #[arg(long, value_name = "BDF")]
        device: PciBdf,
        #[arg(long, value_parser = clap::value_parser!(u64).range(1..))]
        job_id: u64,
        #[arg(long, value_name = "ID")]
        transaction: String,
    },
}

impl Scan {
    pub fn prepare(self) -> Result<Task, String> {
        match self {
            Self::Start {
                device,
                max_temp_mc,
                max_power_mw,
                max_voltage_mv,
            } => Call::rpc(
                "scan-start",
                ScanStartParams {
                    device,
                    limits: ScanLimits {
                        max_temp_mc,
                        max_power_mw,
                        max_voltage_mv,
                    },
                },
                View::Fields,
            ),
            Self::Status { device } => {
                Call::rpc("scan-status", DeviceParams { device }, View::Fields)
            }
            Self::Cancel { device, job_id } => Call::rpc(
                "scan-cancel",
                ScanJobParams { device, job_id },
                View::Fields,
            ),
            Self::ApplyResult {
                device,
                job_id,
                transaction,
            } => Call::rpc(
                "scan-apply-result",
                ScanApplyParams {
                    device,
                    job_id,
                    transaction,
                },
                View::Trial,
            ),
        }
    }
}

#[derive(Args)]
pub struct InputFile {
    /// Local file, or - for stdin when verifying a HID capture.
    #[arg(
        value_name = "FILE",
        required_unless_present = "input",
        conflicts_with = "input"
    )]
    file: Option<PathBuf>,
    /// Read input from this file.
    #[arg(long, value_name = "FILE", required_unless_present = "file")]
    input: Option<PathBuf>,
}

impl InputFile {
    fn path(self) -> Result<PathBuf, String> {
        self.file
            .or(self.input)
            .ok_or_else(|| "input file required".to_owned())
    }
}

#[derive(Subcommand)]
pub enum Plugin {
    /// List the configured telemetry providers and their connection state.
    List,
    /// Read health and freshness for one provider.
    Status {
        #[arg(long)]
        provider: String,
    },
    /// Activate a provider from the administrator-approved manifest.
    Register {
        #[arg(long)]
        provider: String,
    },
    /// Verify and decode a passive HID JSONL capture offline.
    VerifyHidReplay(InputFile),
    /// Serve a passive HID binding or replay to the authenticated plugin host.
    Serve(Serve),
}

#[derive(Args)]
#[command(group(ArgGroup::new("bridge_source").required(true).args(["replay", "hid_binding"])))]
pub struct Serve {
    #[arg(long)]
    provider: String,
    /// Device identity in the administrator-approved binding.
    #[arg(long)]
    device: String,
    #[arg(long, value_name = "FILE")]
    replay: Option<PathBuf>,
    #[arg(long, value_name = "FILE")]
    hid_binding: Option<PathBuf>,
}

impl Plugin {
    pub fn prepare(self) -> Result<Task, String> {
        match self {
            Self::List => Call::rpc("plugin-list", EmptyParams {}, View::Fields),
            Self::Status { provider } => {
                Call::rpc("plugin-status", ProviderParams { provider }, View::Fields)
            }
            Self::Register { provider } => {
                Call::rpc("plugin-register", ProviderParams { provider }, View::Fields)
            }
            Self::Serve(args) => Ok(Task::Serve(args)),
            Self::VerifyHidReplay(input) => {
                let path = input.path()?;
                let report = if path == Path::new("-") {
                    isg_plugin_sdk::verify_hid_replay(io::stdin().lock())
                } else {
                    let file = File::open(path).map_err(|e| format!("opening HID capture: {e}"))?;
                    isg_plugin_sdk::verify_hid_replay(BufReader::new(file))
                }
                .map_err(|e| format!("invalid HID capture: {e}"))?;
                let value = serde_json::to_value(report).map_err(|e| e.to_string())?;
                Ok(Task::Local(LocalResult::Show {
                    value,
                    view: View::Fields,
                }))
            }
        }
    }
}

pub async fn serve(socket: Option<&Path>, args: Serve) -> Result<bool, Error> {
    let socket =
        socket.ok_or_else(|| Error::Input("plugin serve requires a provider socket".into()))?;
    let source = match (args.replay.as_deref(), args.hid_binding.as_deref()) {
        (Some(path), None) => isg_plugin_sdk::HidBridgeSource::Replay(path),
        (None, Some(path)) => isg_plugin_sdk::HidBridgeSource::Passive(path),
        _ => return Err(Error::Input("expected one provider source".into())),
    };
    isg_plugin_sdk::run_hid_bridge(socket, &args.provider, &args.device, source)
        .await
        .map_err(|e| Error::Connection(e.to_string()))?;
    Ok(true)
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, ValueEnum)]
pub enum RecordFormat {
    #[default]
    V1,
    V2,
}

impl RecordFormat {
    fn version(self) -> u32 {
        match self {
            Self::V1 => RECORDING_VERSION_V1,
            Self::V2 => RECORDING_VERSION_V2,
        }
    }
}

#[derive(Subcommand)]
pub enum Record {
    /// Start a bounded JSONL recording in the daemon's private storage.
    Start {
        #[arg(long, default_value_t = RecordStartParams::default().max_duration_secs, value_parser = clap::value_parser!(u32).range(1..))]
        max_duration_secs: u32,
        #[arg(long, default_value_t = RecordStartParams::default().max_bytes, value_parser = clap::value_parser!(u64).range(1..))]
        max_bytes: u64,
        /// Recording format version (`v1` legacy default; `v2` adds GPU observations and standalone stress).
        #[arg(long, value_enum, default_value = "v1")]
        format: RecordFormat,
    },
    /// Stop recording and optionally download its complete JSONL to a local file.
    Stop {
        #[arg(long, value_name = "FILE")]
        output: Option<PathBuf>,
    },
    /// Read the current or last recording's counters.
    Status,
    /// Download a stopped recording by ID; check every page before replacing the file.
    Download {
        #[arg(long, value_parser = clap::value_parser!(u64).range(1..))]
        recording_id: u64,
        #[arg(long, value_name = "FILE")]
        output: PathBuf,
    },
    /// View a local recording offline; seek relative to the first event.
    Replay {
        #[command(flatten)]
        input: InputFile,
        #[arg(long, conflicts_with = "seek_ms")]
        position_ns: Option<u64>,
        #[arg(long)]
        seek_ms: Option<u64>,
        /// Export the selected telemetry snapshot (default position: end).
        #[arg(long, value_enum)]
        export: Option<Export>,
    },
}

impl Record {
    pub fn prepare(self) -> Result<Task, String> {
        match self {
            Self::Start {
                max_duration_secs,
                max_bytes,
                format,
            } => Call::rpc(
                "record-start",
                RecordStartParams {
                    max_duration_secs,
                    max_bytes,
                    version: format.version(),
                },
                View::Fields,
            ),
            Self::Stop { output: None } => Call::rpc("record-stop", EmptyParams {}, View::Fields),
            Self::Stop { output: Some(path) } => Ok(Task::Download(Download {
                recording_id: None,
                path,
            })),
            Self::Status => Call::rpc("record-status", EmptyParams {}, View::Fields),
            Self::Download {
                recording_id,
                output: path,
            } => Ok(Task::Download(Download {
                recording_id: Some(recording_id),
                path,
            })),
            Self::Replay {
                input,
                position_ns,
                seek_ms,
                export,
            } => {
                let position = match seek_ms {
                    Some(ms) => Some(
                        ms.checked_mul(1_000_000)
                            .ok_or("seek position overflows nanoseconds")?,
                    ),
                    None => position_ns,
                };
                Ok(Task::Replay(ReplayOptions {
                    path: input.path()?,
                    position,
                    export,
                }))
            }
        }
    }
}

pub(crate) fn validate_reply(request: &Request, result: &Value) -> Result<(), Error> {
    let invalid = |s: &str| Error::Protocol(s.to_owned());
    match request.method.as_str() {
        "scan-start" | "scan-status" | "scan-cancel" => {
            let p: ScanProgress = decoded(result, "scan progress")?;
            if Some(p.device.as_str()) != request.params["device"].as_str()
                || p.job_id == Some(0)
                || (p.phase != ScanPhase::Idle && p.job_id.is_none())
                || (request.method == "scan-start" && p.job_id.is_none())
                || (request.method == "scan-cancel"
                    && p.job_id != request.params["job_id"].as_u64())
                || p.anchor.is_some_and(|i| i >= 4)
                || p.confidence_pct.is_some_and(|pct| pct > 90)
                || p.anchors.len() > 4
            {
                return Err(invalid("invalid scan identity or progress"));
            }
        }
        "plugin-list" => {
            let providers: Vec<ProviderHealth> = decoded(result, "provider list")?;
            let mut names = std::collections::BTreeSet::new();
            if providers
                .iter()
                .any(|p| p.provider.is_empty() || !names.insert(&p.provider))
            {
                return Err(invalid("empty or duplicate provider identity"));
            }
        }
        "plugin-status" | "plugin-register" => {
            let p: ProviderHealth = decoded(result, "provider health")?;
            if Some(p.provider.as_str()) != request.params["provider"].as_str() {
                return Err(invalid("provider identity differs from request"));
            }
        }
        "record-start" | "record-stop" | "record-status" => {
            let r: RecordStatus = decoded(result, "recording status")?;
            if (r.active && r.recording_id == 0)
                || (request.method == "record-start" && !r.active)
                || (request.method == "record-stop" && r.active)
            {
                return Err(invalid("invalid recording status"));
            }
            if r.version
                .is_some_and(|v| v != RECORDING_VERSION_V1 && v != RECORDING_VERSION_V2)
            {
                return Err(invalid("unsupported recording format version"));
            }
            if request.method == "record-start" {
                let requested = request
                    .params
                    .get("version")
                    .and_then(Value::as_u64)
                    .unwrap_or(u64::from(RECORDING_VERSION_V1));
                if requested == u64::from(RECORDING_VERSION_V2)
                    && r.version != Some(RECORDING_VERSION_V2)
                {
                    return Err(invalid(
                        "daemon did not confirm requested v2 recording format",
                    ));
                }
                if requested == u64::from(RECORDING_VERSION_V1)
                    && r.version.is_some_and(|v| v != RECORDING_VERSION_V1)
                {
                    return Err(invalid(
                        "daemon returned unexpected recording format version",
                    ));
                }
            }
        }
        _ => {}
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::args::{Cli, Task};
    use clap::Parser;

    fn parse(args: &[&str]) -> Result<Cli, clap::Error> {
        Cli::try_parse_from(std::iter::once("isgctl").chain(args.iter().copied()))
    }

    #[test]
    fn accept_parses_readonly_and_stress_work_bounds() {
        let cli = parse(&["accept", "--hardware"]).unwrap();
        let Task::Accept(opts) = cli.command.prepare(cli.sim).unwrap() else {
            panic!("expected accept task");
        };
        assert_eq!(opts.mode, AcceptanceMode::Hardware);
        assert!(!opts.readonly);
        assert_eq!(opts.seconds, 15);
        assert_eq!(opts.stress_work, crate::accept::DEFAULT_STRESS_WORK);
        assert_eq!(
            opts.stress_timeout_ms,
            crate::accept::DEFAULT_STRESS_TIMEOUT_MS
        );

        let cli = parse(&["accept", "--hardware", "--readonly"]).unwrap();
        let Task::Accept(opts) = cli.command.prepare(cli.sim).unwrap() else {
            panic!("expected accept task");
        };
        assert_eq!(opts.mode, AcceptanceMode::Hardware);
        assert!(opts.readonly);

        let cli = parse(&["--sim", "accept", "--readonly"]).unwrap();
        let Task::Accept(opts) = cli.command.prepare(cli.sim).unwrap() else {
            panic!("expected accept task");
        };
        assert_eq!(opts.mode, AcceptanceMode::Sim);
        assert!(opts.readonly);

        let max_work = MAX_EXPECTED_WORK.to_string();
        for (raw, expected) in [("1", 1), (max_work.as_str(), MAX_EXPECTED_WORK)] {
            let cli = parse(&["accept", "--hardware", "--stress-work", raw]).unwrap();
            let Task::Accept(opts) = cli.command.prepare(cli.sim).unwrap() else {
                panic!("expected accept task");
            };
            assert!(!opts.readonly);
            assert_eq!(opts.stress_work, expected);
        }

        let max_timeout = MAX_STRESS_TIMEOUT_MS.to_string();
        for (raw, expected) in [
            ("1000", crate::accept::MIN_STRESS_TIMEOUT_MS),
            ("45000", 45_000),
            (max_timeout.as_str(), MAX_STRESS_TIMEOUT_MS),
        ] {
            let cli = parse(&["accept", "--hardware", "--stress-timeout-ms", raw]).unwrap();
            let Task::Accept(opts) = cli.command.prepare(cli.sim).unwrap() else {
                panic!("expected accept task");
            };
            assert!(!opts.readonly);
            assert_eq!(opts.stress_timeout_ms, expected);
        }

        let cli = parse(&["accept", "--sim", "--reversible-trial-secs", "25"]).unwrap();
        let Task::Accept(opts) = cli.command.prepare(cli.sim).unwrap() else {
            panic!("expected accept task");
        };
        assert_eq!(opts.seconds, 25);
        assert!(!opts.readonly);
    }

    #[test]
    fn accept_rejects_out_of_range_work_and_readonly_conflicts() {
        let over_max = (MAX_EXPECTED_WORK + 1).to_string();
        let over_timeout = (MAX_STRESS_TIMEOUT_MS + 1).to_string();
        for args in [
            vec!["accept", "--hardware", "--stress-work", "0"],
            vec!["accept", "--hardware", "--stress-work", &over_max],
            vec!["accept", "--hardware", "--stress-timeout-ms", "0"],
            vec!["accept", "--hardware", "--stress-timeout-ms", "999"],
            vec!["accept", "--hardware", "--stress-timeout-ms", &over_timeout],
            vec![
                "accept",
                "--hardware",
                "--readonly",
                "--stress-work",
                "65536",
            ],
            vec![
                "accept",
                "--hardware",
                "--readonly",
                "--stress-timeout-ms",
                "30000",
            ],
            vec![
                "accept",
                "--hardware",
                "--readonly",
                "--reversible-trial-secs",
                "15",
            ],
            vec!["accept", "--sim", "--readonly", "--stress-work", "1"],
            vec![
                "accept",
                "--sim",
                "--readonly",
                "--stress-timeout-ms",
                "1000",
            ],
            vec![
                "accept",
                "--sim",
                "--readonly",
                "--reversible-trial-secs",
                "1",
            ],
            vec!["accept", "--sim", "--reversible-trial-secs", "0"],
        ] {
            assert!(parse(&args).is_err(), "{args:?}");
        }
    }

    #[test]
    fn record_start_format_defaults_to_wire_omitted_v1_and_supports_v2() {
        for args in [
            vec![
                "record",
                "start",
                "--max-bytes",
                "8192",
                "--max-duration-secs",
                "3",
            ],
            vec![
                "record",
                "start",
                "--format",
                "v1",
                "--max-bytes",
                "8192",
                "--max-duration-secs",
                "3",
            ],
        ] {
            let cli = parse(&args).unwrap();
            let Task::Rpc(call) = cli.command.prepare(cli.sim).unwrap() else {
                panic!("expected rpc task");
            };
            assert_eq!(call.request.method, "record-start");
            assert_eq!(
                call.request.params,
                serde_json::json!({"max_bytes": 8192, "max_duration_secs": 3})
            );
            assert!(call.request.params.get("version").is_none());
        }

        let cli = parse(&[
            "record",
            "start",
            "--format",
            "v2",
            "--max-bytes",
            "8192",
            "--max-duration-secs",
            "3",
        ])
        .unwrap();
        let Task::Rpc(call) = cli.command.prepare(cli.sim).unwrap() else {
            panic!("expected rpc task");
        };
        assert_eq!(call.request.method, "record-start");
        assert_eq!(
            call.request.params,
            serde_json::json!({"max_bytes": 8192, "max_duration_secs": 3, "version": 2})
        );

        for invalid in ["v0", "v3", "1", "2", "json"] {
            assert!(
                parse(&["record", "start", "--format", invalid]).is_err(),
                "{invalid}"
            );
        }
    }

    #[test]
    fn record_reply_validation_enforces_v2_confirmation_and_rejects_unknown_versions() {
        let req = |method: &str, params: Value| Request {
            jsonrpc: "2.0".into(),
            id: 1,
            method: method.into(),
            params,
        };
        let v1_start = req("record-start", serde_json::json!({"max_bytes": 8192}));
        let v2_start = req(
            "record-start",
            serde_json::json!({"max_bytes": 8192, "version": 2}),
        );
        let stop = req("record-stop", serde_json::json!({}));
        let status = req("record-status", serde_json::json!({}));

        assert!(validate_reply(
            &v1_start,
            &serde_json::json!({"recording_id": 7, "active": true, "bytes": 0, "dropped": 0})
        )
        .is_ok());
        assert!(validate_reply(
            &v1_start,
            &serde_json::json!({"recording_id": 7, "active": true, "bytes": 0, "dropped": 0, "version": 1})
        )
        .is_ok());
        for bad in [
            serde_json::json!({"recording_id": 7, "active": true, "bytes": 0, "dropped": 0, "version": 2}),
            serde_json::json!({"recording_id": 7, "active": true, "bytes": 0, "dropped": 0, "version": 0}),
            serde_json::json!({"recording_id": 7, "active": true, "bytes": 0, "dropped": 0, "version": 3}),
        ] {
            assert!(matches!(
                validate_reply(&v1_start, &bad),
                Err(Error::Protocol(_))
            ));
        }

        assert!(validate_reply(
            &v2_start,
            &serde_json::json!({"recording_id": 7, "active": true, "bytes": 0, "dropped": 0, "version": 2})
        )
        .is_ok());
        for bad in [
            serde_json::json!({"recording_id": 7, "active": true, "bytes": 0, "dropped": 0}),
            serde_json::json!({"recording_id": 7, "active": true, "bytes": 0, "dropped": 0, "version": 1}),
            serde_json::json!({"recording_id": 7, "active": true, "bytes": 0, "dropped": 0, "version": 0}),
            serde_json::json!({"recording_id": 7, "active": true, "bytes": 0, "dropped": 0, "version": 3}),
        ] {
            assert!(matches!(
                validate_reply(&v2_start, &bad),
                Err(Error::Protocol(_))
            ));
        }

        for r in [&stop, &status] {
            assert!(validate_reply(
                r,
                &serde_json::json!({"recording_id": 7, "active": false, "bytes": 128, "dropped": 0})
            )
            .is_ok());
            assert!(validate_reply(
                r,
                &serde_json::json!({"recording_id": 7, "active": false, "bytes": 128, "dropped": 0, "version": 2})
            )
            .is_ok());
            for bad_version in [0_u32, 3_u32] {
                assert!(matches!(
                    validate_reply(
                        r,
                        &serde_json::json!({"recording_id": 7, "active": false, "bytes": 128, "dropped": 0, "version": bad_version})
                    ),
                    Err(Error::Protocol(_))
                ));
            }
        }
    }
}
