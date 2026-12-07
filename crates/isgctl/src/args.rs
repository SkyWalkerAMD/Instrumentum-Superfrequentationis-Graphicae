use crate::input::document;
use crate::options::{clock_pstate, FanOptions, SafeguardOptions, Settings};
use clap::{ArgAction, Parser, Subcommand};
use isg_protocol::{
    trial_seconds, ApplyParams, ConfirmParams, DeviceParams, FanRequest, InjectParams, PciBdf,
    ProfileRequest, Query, Request, SafeguardRequest, VfRequest, WatchParams, DEFAULT_SOCKET,
    MAX_FRAME,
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
    /// Unix socket of the control daemon.
    #[arg(long, global = true, value_name = "PATH", default_value = DEFAULT_SOCKET)]
    pub socket: PathBuf,
    /// Emit the result as JSON. Watch emits one telemetry frame per line.
    #[arg(long, global = true)]
    pub json: bool,
    #[command(subcommand)]
    pub command: Action,
}

#[derive(Subcommand)]
pub enum Action {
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
    /// Edit a V/F draft, approximate it for a GPU, or try the resulting plan.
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
}

#[derive(Subcommand)]
pub enum Vf {
    /// Transform an offline curve. Redirect the JSON result to save the new draft.
    Edit {
        /// VfCurve as inline JSON, a file, @FILE, or - for stdin.
        #[arg(long, value_name = "INPUT")]
        curve: String,
        /// VfEdit operation as JSON input.
        #[arg(long, value_name = "INPUT")]
        edit: String,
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
    },
    Trial,
    Reset,
    Confirm,
    Curve,
    Plan,
}

pub struct Call {
    pub request: Request,
    pub view: View,
}

impl Call {
    fn new(method: &str, params: impl Serialize, view: View) -> Result<Self, String> {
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
        Ok(Self { request, view })
    }
}

impl Action {
    pub fn call(self) -> Result<Call, String> {
        match self {
            Self::ProbeCaps { device } => Call::new("probe-caps", Query { device }, View::Probe),
            Self::Status { device } => Call::new("status", Query { device }, View::Status),
            Self::Watch {
                device,
                count,
                interval_ms,
            } => Call::new(
                "watch",
                WatchParams {
                    device,
                    interval_ms,
                },
                View::Watch { count, interval_ms },
            ),
            Self::Apply {
                device,
                transaction,
                timeout_s,
                settings,
            } => Call::new(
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
            } => Call::new(
                "confirm",
                ConfirmParams {
                    device,
                    transaction,
                },
                View::Confirm,
            ),
            Self::Reset { device } => Call::new("reset", DeviceParams { device }, View::Reset),
            Self::Vf(vf) => vf.call(),
            Self::Fan(fan) => {
                let params = match fan {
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
                Call::new("fan", params, View::Fields)
            }
            Self::Safeguard(safeguard) => {
                let params = match safeguard {
                    Safeguard::Status { device } => SafeguardRequest::Status { device },
                    Safeguard::Configure { device, options } => SafeguardRequest::Configure {
                        device,
                        policy: options.policy()?,
                    },
                };
                Call::new("safeguard", params, View::Fields)
            }
            Self::Profile(profile) => profile.call(),
            Self::SimInject { device, fault } => Call::new(
                "sim-inject",
                InjectParams {
                    device,
                    fault: document(&fault, "fault")?,
                },
                View::Fields,
            ),
        }
    }
}

impl Vf {
    fn call(self) -> Result<Call, String> {
        let (params, view) = match self {
            Self::Edit { curve, edit } => (
                VfRequest::Edit {
                    curve: document(&curve, "curve")?,
                    edit: document(&edit, "edit")?,
                },
                View::Curve,
            ),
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
        Call::new("vf", params, view)
    }
}

impl Profile {
    fn call(self) -> Result<Call, String> {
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
                return Call::new(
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
        Call::new("profile", params, View::Fields)
    }
}
