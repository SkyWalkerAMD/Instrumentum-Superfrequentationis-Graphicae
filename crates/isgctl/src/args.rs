use crate::input::document;
use crate::offline::{self, FanDraft, FanPreviewOptions, LocalResult};
use crate::options::{clock_pstate, FanOptions, SafeguardOptions, Settings};
use clap::builder::{PossibleValuesParser, TypedValueParser};
use clap::{ArgAction, Parser, Subcommand, ValueEnum};
use isg_protocol::{
    trial_seconds, ApplyParams, ConfirmParams, DeviceParams, EmptyParams, FanRequest, InjectParams,
    PciBdf, ProfileRequest, Query, Request, SafeguardRequest, ScenarioParams, SimScenario,
    VfPreviewParams, VfRequest, WatchParams, MAX_FRAME,
};
use serde::Serialize;
use std::path::PathBuf;

#[derive(Parser)]
#[command(
    name = "isgctl",
    version,
    about = "Observe and control GPUs through the isgd Unix socket"
)]
pub struct Cli {
    /// Control daemon socket (default /run/isg/isgd.sock), or provider host socket for plugin serve.
    #[arg(long, global = true, value_name = "PATH", env = "ISG_SOCKET")]
    pub socket: Option<PathBuf>,
    /// Emit the result as JSON. Watch emits one telemetry frame per line.
    #[arg(long, global = true)]
    pub json: bool,
    /// Require the simulator for v0.4 GPU telemetry, stress, V/F, AMD tuning or acceptance.
    #[arg(long, global = true)]
    pub sim: bool,
    #[command(subcommand)]
    pub command: Action,
}

#[derive(Subcommand)]
pub enum Action {
    /// Read inventory or observations from GPU telemetry providers.
    #[command(subcommand)]
    Telemetry(crate::args_v04::Telemetry),
    /// Start, inspect or cancel an independent GPU stress run.
    #[command(subcommand)]
    Stress(crate::args_v04::Stress),
    /// Read or write AMD OverDrive tuning settings on a bound GPU.
    #[command(subcommand)]
    AmdTuning(crate::args_v04::AmdTuning),
    /// Verify a connected GPU and produce a sanitized, reversible acceptance report.
    Accept(crate::v03::AcceptArgs),
    /// Start, observe or cancel a scan, or try its validated curve.
    #[command(subcommand)]
    Scan(crate::v03::Scan),
    /// Inspect configured telemetry providers and verify passive HID captures.
    #[command(subcommand)]
    Plugin(crate::v03::Plugin),
    /// Record and download telemetry, or replay a local JSONL file offline.
    #[command(subcommand)]
    Record(crate::v03::Record),
    /// Show this connection's effective role, write permission and simulator mode.
    Whoami,
    /// Enumerate physical GPUs and driver capabilities.
    ProbeCaps {
        /// Limit the response to one full PCI address.
        #[arg(long, value_name = "BDF")]
        device: Option<PciBdf>,
    },
    /// Read current settings, pending trials and telemetry.
    Status {
        #[arg(long, value_name = "BDF")]
        device: Option<PciBdf>,
    },
    /// Subscribe to telemetry frames. Interrupt the command to unsubscribe.
    Watch {
        #[arg(long, value_name = "BDF")]
        device: Option<PciBdf>,
        /// Exit after this many frames, excluding the subscription acknowledgement.
        #[arg(long, value_name = "N")]
        count: Option<u64>,
        /// Requested interval between frames in milliseconds.
        #[arg(long, default_value_t = 1000, value_parser = clap::value_parser!(u64).range(1..))]
        interval_ms: u64,
        /// Show a full-screen monitor on a terminal (q/Esc to exit). JSON and pipes keep their usual format.
        #[arg(long)]
        live: bool,
    },
    /// Start a reversible trial of one or more device settings.
    Apply {
        #[arg(long, value_name = "BDF")]
        device: PciBdf,
        /// Transaction identifier used for confirmation and recovery.
        #[arg(long, value_name = "ID")]
        transaction: String,
        /// Trial timeout in seconds.
        #[arg(long, default_value_t = trial_seconds(), value_parser = clap::value_parser!(u32).range(1..))]
        timeout_s: u32,
        #[command(flatten)]
        settings: Settings,
    },
    /// Confirm the named pending trial before its deadline.
    Confirm {
        #[arg(long, value_name = "BDF")]
        device: PciBdf,
        #[arg(long, value_name = "ID")]
        transaction: String,
    },
    /// Request reset or rollback for one GPU.
    Reset {
        #[arg(long, value_name = "BDF")]
        device: PciBdf,
    },
    /// Read or write exact v0.4 V/F tables, or edit, approximate and try offline curves.
    #[command(subcommand)]
    Vf(Vf),
    /// Inspect or control individual fan channels.
    #[command(subcommand)]
    Fan(Fan),
    /// Inspect or configure the GPU's bound PSU connector policy.
    #[command(subcommand)]
    Safeguard(Safeguard),
    /// Manage per-GPU profiles, startup selection and maintenance mode.
    #[command(subcommand)]
    Profile(Profile),
    /// Submit a fault or time advance to a simulated device.
    SimInject {
        #[arg(long, value_name = "BDF")]
        device: PciBdf,
        /// SimFault as inline JSON, a file, @FILE, or - for stdin.
        #[arg(long, value_name = "INPUT")]
        fault: String,
    },
    /// Run a predefined scenario on the selected simulated GPU.
    SimScenario {
        #[arg(long, value_name = "BDF")]
        device: PciBdf,
        #[arg(value_parser = scenario_parser())]
        scenario: SimScenario,
    },
    /// Write a command-completion script for the chosen shell to standard output.
    Completions {
        #[arg(value_enum)]
        shell: CompletionShell,
    },
}

fn scenario_parser() -> impl TypedValueParser<Value = SimScenario> {
    PossibleValuesParser::new([
        "thermal-cycle",
        "pin-imbalance",
        "stale-telemetry",
        "watchdog-timeout",
        "external-fan",
        "driver-mix",
    ])
    .try_map(|name| serde_json::from_value(serde_json::Value::String(name)))
}

#[derive(Clone, Copy, ValueEnum)]
pub enum CompletionShell {
    Bash,
    Zsh,
    Fish,
}

#[derive(Subcommand)]
pub enum Vf {
    /// Read the current or base exact V/F table from a bound NVIDIA GPU.
    Read(crate::args_v04::VfReadArgs),
    /// Write per-point V/F offsets to a bound NVIDIA GPU and read back the updated table.
    Write(crate::args_v04::VfWriteArgs),
    /// Transform an offline curve. Redirect the JSON result to save the new draft.
    Edit {
        /// VfCurve as inline JSON, a file, @FILE, or - for stdin.
        #[arg(long, value_name = "INPUT")]
        curve: String,
        /// VfEdit operation as JSON input.
        #[arg(long, value_name = "INPUT")]
        edit: String,
        /// Apply the edit locally and save the validated draft to this file.
        #[arg(long, value_name = "FILE")]
        output: Option<PathBuf>,
    },
    /// Preview all 256 target and predicted points on the selected GPU.
    Preview {
        #[arg(long, value_name = "BDF")]
        device: PciBdf,
        /// A 256-point VfCurve as inline JSON, a file, @FILE, or - for stdin.
        #[arg(long, value_name = "INPUT")]
        curve: String,
        #[arg(long, value_name = "auto|legacy|N", default_value = "auto", value_parser = clock_pstate)]
        pstate: u32,
    },
    /// Validate a portable VfCurve file and display it or save it to the specified path.
    Import {
        #[arg(long, value_name = "FILE")]
        input: PathBuf,
        #[arg(long, value_name = "FILE")]
        output: Option<PathBuf>,
    },
    /// Write a validated portable VfCurve file, optionally starting from a synthetic 256-point template.
    Export {
        #[arg(
            long,
            value_name = "INPUT",
            required_unless_present = "template",
            conflicts_with = "template"
        )]
        curve: Option<String>,
        /// Generate a synthetic 600–1110 mV baseline with zero offsets.
        #[arg(long)]
        template: bool,
        #[arg(long, value_name = "FILE")]
        output: PathBuf,
    },
    /// Report offset, lock range, per-point errors and hardware limitations.
    Plan {
        #[arg(long, value_name = "BDF")]
        device: PciBdf,
        /// VfCurve as inline JSON, a file, @FILE, or - for stdin.
        #[arg(long, value_name = "INPUT")]
        curve: String,
        /// Select automatically, require a specific P-state, or use the legacy domain-wide offset.
        #[arg(long, value_name = "auto|legacy|N", default_value = "auto", value_parser = clock_pstate)]
        pstate: u32,
    },
    /// Start a V/F approximation trial on the selected GPU.
    Apply {
        #[arg(long, value_name = "BDF")]
        device: PciBdf,
        /// VfCurve as inline JSON, a file, @FILE, or - for stdin.
        #[arg(long, value_name = "INPUT")]
        curve: String,
        /// Select automatically, require a specific P-state, or use the legacy domain-wide offset.
        #[arg(long, value_name = "auto|legacy|N", default_value = "auto", value_parser = clock_pstate)]
        pstate: u32,
        #[arg(long, value_name = "ID")]
        transaction: String,
        /// Accept driver acknowledgement and default-reset recovery for a cap without exact readback.
        #[arg(long)]
        accept_driver_ack_and_default_reset: bool,
    },
}

#[derive(Subcommand)]
pub enum Fan {
    /// Evaluate a policy locally over a temperature sequence with the fan controller.
    Preview(FanPreviewOptions),
    /// Create or change a local fan policy and save it to an explicit path.
    Edit(FanDraft),
    /// Read fan state and ownership.
    Status {
        #[arg(long, value_name = "BDF")]
        device: PciBdf,
    },
    /// Configure a software fan curve on one channel.
    Configure {
        #[arg(long, value_name = "BDF")]
        device: PciBdf,
        #[arg(long)]
        index: u32,
        #[command(flatten)]
        options: FanOptions,
    },
    /// Request a manual target in integer percent.
    Manual {
        #[arg(long, value_name = "BDF")]
        device: PciBdf,
        #[arg(long)]
        index: u32,
        #[arg(long, value_parser = clap::value_parser!(u8).range(0..=100))]
        percent: u8,
    },
    /// Return the selected channel to device automatic control.
    Auto {
        #[arg(long, value_name = "BDF")]
        device: PciBdf,
        #[arg(long)]
        index: u32,
    },
}

#[derive(Subcommand)]
pub enum Safeguard {
    /// Read the active protection state and connector binding.
    Status {
        #[arg(long, value_name = "BDF")]
        device: PciBdf,
        /// Include connector currents, the active protection ceiling and the event history.
        #[arg(long)]
        detail: bool,
    },
    /// Acknowledge the latest protection event on this device.
    Ack {
        #[arg(long, value_name = "BDF")]
        device: PciBdf,
    },
    /// Configure thresholds, timing and source for one bound PSU connector.
    Configure {
        #[arg(long, value_name = "BDF")]
        device: PciBdf,
        #[command(flatten)]
        options: SafeguardOptions,
    },
}

#[derive(Subcommand)]
pub enum Profile {
    /// List profiles stored for one GPU.
    List {
        #[arg(long, value_name = "BDF")]
        device: PciBdf,
    },
    /// Save a versioned profile with its GPU UUID, BDF and settings.
    Save {
        /// Profile as inline JSON, a file, @FILE, or - for stdin.
        #[arg(long, value_name = "INPUT")]
        profile: String,
    },
    /// Read a profile. Redirect its JSON result to export it.
    Show {
        #[arg(long, value_name = "BDF")]
        device: PciBdf,
        #[arg(long)]
        name: String,
    },
    /// Try a named profile on its bound GPU.
    Apply {
        #[arg(long, value_name = "BDF")]
        device: PciBdf,
        #[arg(long)]
        name: String,
        #[arg(long, value_name = "ID")]
        transaction: String,
    },
    /// Select or clear the startup profile.
    SetStartup {
        #[arg(long, value_name = "BDF")]
        device: PciBdf,
        #[arg(long, required_unless_present = "clear", conflicts_with = "clear")]
        name: Option<String>,
        #[arg(long)]
        clear: bool,
    },
    /// Set maintenance read-only mode for one GPU.
    Maintenance {
        #[arg(long, value_name = "BDF")]
        device: PciBdf,
        #[arg(long, action = ArgAction::Set, required = true)]
        enabled: bool,
    },
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum View {
    Fields,
    Probe,
    Status,
    Watch {
        count: Option<u64>,
        interval_ms: u64,
        live: bool,
    },
    Trial,
    Reset,
    Confirm,
    Curve,
    Plan,
    Preview,
    Whoami,
    GuardDetail,
    Scenario,
    FanPreview,
}

pub struct Call {
    pub request: Request,
    pub view: View,
}

pub enum Task {
    V04(crate::args_v04::Command),
    Rpc(Call),
    Local(LocalResult),
    Completions(CompletionShell),
    Accept(crate::accept::Options),
    Download(crate::recording::Download),
    Replay(crate::recording::ReplayOptions),
    Serve(crate::v03::Serve),
}

impl Call {
    pub(crate) fn rpc(method: &str, params: impl Serialize, view: View) -> Result<Task, String> {
        let params = serde_json::to_value(params).map_err(|e| e.to_string())?;
        let request = Request {
            jsonrpc: "2.0".into(),
            id: 1,
            method: method.into(),
            params,
        };
        if serde_json::to_vec(&request)
            .map_err(|e| e.to_string())?
            .len()
            > MAX_FRAME
        {
            return Err(format!("request exceeds the {MAX_FRAME}-byte frame limit"));
        }
        Ok(Task::Rpc(Self { request, view }))
    }
}

impl Action {
    pub fn prepare(self, require_sim: bool) -> Result<Task, String> {
        match self {
            Self::Telemetry(telemetry) => telemetry.prepare().map(Task::V04),
            Self::Stress(stress) => stress.prepare().map(Task::V04),
            Self::AmdTuning(tuning) => tuning.prepare(require_sim).map(Task::V04),
            Self::Vf(Vf::Read(args)) => args.prepare(require_sim).map(Task::V04),
            Self::Vf(Vf::Write(args)) => args.prepare(require_sim).map(Task::V04),
            Self::Accept(options) => options.options(require_sim).map(Task::Accept),
            _ if require_sim => Err(
                "--sim is supported for telemetry, stress, amd-tuning, vf read/write and accept"
                    .into(),
            ),
            Self::Scan(scan) => scan.prepare(),
            Self::Plugin(plugin) => plugin.prepare(),
            Self::Record(record) => record.prepare(),
            Self::Whoami => Call::rpc("whoami", EmptyParams {}, View::Whoami),
            Self::ProbeCaps { device } => Call::rpc("probe-caps", Query { device }, View::Probe),
            Self::Status { device } => Call::rpc("status", Query { device }, View::Status),
            Self::Watch {
                device,
                count,
                interval_ms,
                live,
            } => Call::rpc(
                "watch",
                WatchParams {
                    device,
                    interval_ms,
                },
                View::Watch {
                    count,
                    interval_ms,
                    live,
                },
            ),
            Self::Apply {
                device,
                transaction,
                timeout_s,
                settings,
            } => Call::rpc(
                "apply",
                ApplyParams {
                    device,
                    transaction,
                    timeout_s,
                    settings: settings.collect()?,
                },
                View::Trial,
            ),
            Self::Confirm {
                device,
                transaction,
            } => Call::rpc(
                "confirm",
                ConfirmParams {
                    device,
                    transaction,
                },
                View::Confirm,
            ),
            Self::Reset { device } => Call::rpc("reset", DeviceParams { device }, View::Reset),
            Self::Vf(vf) => vf.call(),
            Self::Fan(fan) => {
                let params = match fan {
                    Fan::Preview(options) => return options.preview().map(Task::Local),
                    Fan::Edit(options) => return options.edit().map(Task::Local),
                    Fan::Status { device } => FanRequest::Status { device },
                    Fan::Configure {
                        device,
                        index,
                        options,
                    } => FanRequest::Configure {
                        device,
                        index,
                        policy: options.policy()?,
                    },
                    Fan::Manual {
                        device,
                        index,
                        percent,
                    } => FanRequest::Manual {
                        device,
                        index,
                        percent,
                    },
                    Fan::Auto { device, index } => FanRequest::Auto { device, index },
                };
                Call::rpc("fan", params, View::Fields)
            }
            Self::Safeguard(safeguard) => {
                let params = match safeguard {
                    Safeguard::Status {
                        device,
                        detail: false,
                    } => SafeguardRequest::Status { device },
                    Safeguard::Status {
                        device,
                        detail: true,
                    } => {
                        return Call::rpc(
                            "safeguard-detail",
                            DeviceParams { device },
                            View::GuardDetail,
                        );
                    }
                    Safeguard::Ack { device } => {
                        return Call::rpc(
                            "safeguard-ack",
                            DeviceParams { device },
                            View::GuardDetail,
                        );
                    }
                    Safeguard::Configure { device, options } => SafeguardRequest::Configure {
                        device,
                        policy: options.policy()?,
                    },
                };
                Call::rpc("safeguard", params, View::Fields)
            }
            Self::Profile(profile) => profile.call(),
            Self::SimInject { device, fault } => Call::rpc(
                "sim-inject",
                InjectParams {
                    device,
                    fault: document(&fault, "fault")?,
                },
                View::Fields,
            ),
            Self::SimScenario { device, scenario } => Call::rpc(
                "sim-scenario",
                ScenarioParams { device, scenario },
                View::Scenario,
            ),
            Self::Completions { shell } => Ok(Task::Completions(shell)),
        }
    }
}

impl Vf {
    fn call(self) -> Result<Task, String> {
        let (params, view) = match self {
            Self::Read(args) => return args.prepare(false).map(Task::V04),
            Self::Write(args) => return args.prepare(false).map(Task::V04),
            Self::Edit {
                curve,
                edit,
                output: None,
            } => (
                VfRequest::Edit {
                    curve: document(&curve, "curve")?,
                    edit: document(&edit, "edit")?,
                },
                View::Curve,
            ),
            Self::Edit {
                curve,
                edit,
                output: Some(output),
            } => {
                let mut curve = offline::curve(&curve)?;
                isg_vf_engine::edit(&mut curve, &document(&edit, "edit")?)
                    .map_err(|e| e.to_string())?;
                return LocalResult::curve(curve, Some(output), "edited_curve").map(Task::Local);
            }
            Self::Import { input, output } => {
                let curve = offline::import(&input)?;
                return LocalResult::curve(curve, output, "imported_curve").map(Task::Local);
            }
            Self::Export { curve, output, .. } => {
                let (curve, source) = match curve {
                    Some(input) => (offline::curve(&input)?, "exported_curve"),
                    None => (offline::template(), "synthetic_template"),
                };
                return LocalResult::curve(curve, Some(output), source).map(Task::Local);
            }
            Self::Preview {
                device,
                curve,
                pstate,
            } => {
                let curve = offline::curve(&curve)?;
                if curve.points.len() != isg_vf_engine::MAX_POINTS {
                    return Err("V/F preview requires exactly 256 points".into());
                }
                return Call::rpc(
                    "vf-preview",
                    VfPreviewParams {
                        device,
                        curve,
                        pstate,
                    },
                    View::Preview,
                );
            }
            Self::Plan {
                device,
                curve,
                pstate,
            } => (
                VfRequest::Plan {
                    device,
                    curve: document(&curve, "curve")?,
                    pstate,
                },
                View::Plan,
            ),
            Self::Apply {
                device,
                curve,
                pstate,
                transaction,
                accept_driver_ack_and_default_reset,
            } => (
                VfRequest::Apply {
                    device,
                    curve: document(&curve, "curve")?,
                    pstate,
                    transaction,
                    accept_driver_ack_and_default_reset,
                },
                View::Trial,
            ),
        };
        Call::rpc("vf", params, view)
    }
}

impl Profile {
    fn call(self) -> Result<Task, String> {
        let params = match self {
            Self::List { device } => ProfileRequest::List { device },
            Self::Save { profile } => ProfileRequest::Save {
                profile: document(&profile, "profile")?,
            },
            Self::Show { device, name } => ProfileRequest::Show { device, name },
            Self::Apply {
                device,
                name,
                transaction,
            } => {
                return Call::rpc(
                    "profile",
                    ProfileRequest::Apply {
                        device,
                        name,
                        transaction,
                    },
                    View::Trial,
                );
            }
            Self::SetStartup { device, name, .. } => ProfileRequest::SetStartup { device, name },
            Self::Maintenance { device, enabled } => {
                ProfileRequest::Maintenance { device, enabled }
            }
        };
        Call::rpc("profile", params, View::Fields)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::CommandFactory;

    #[test]
    fn explicit_file_sources_and_destinations_are_enforced_by_clap() {
        Cli::command().debug_assert();
        for args in [
            vec!["vf", "import", "--output", "only-output.json"],
            vec!["vf", "export", "--template"],
            vec!["vf", "export", "--output", "no-source.json"],
            vec![
                "vf",
                "export",
                "--curve",
                "input.json",
                "--template",
                "--output",
                "both.json",
            ],
            vec!["fan", "edit", "--node", "40=20"],
            vec![
                "fan",
                "edit",
                "--node",
                "40=20",
                "--clear-nodes",
                "--output",
                "both.json",
            ],
        ] {
            assert!(
                Cli::try_parse_from(std::iter::once("isgctl").chain(args.iter().copied())).is_err(),
                "{args:?}"
            );
        }
    }
}
