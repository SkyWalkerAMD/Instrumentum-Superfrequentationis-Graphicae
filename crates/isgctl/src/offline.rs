use crate::args::View;
use crate::client::Error;
use crate::input::{document, file_bytes};
use crate::options::{fan_mode, fan_node};
use crate::output;
use clap::Args;
use isg_fan_engine::{FanController, DEFAULT_INTERVAL_MS};
use isg_protocol::{FanCaps, FanMode, FanPoint, FanPolicy, VfCurve, VfLock, VfPoint};
use serde_json::{json, Value};
use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

pub fn curve(input: &str) -> Result<VfCurve, String> {
    let curve = document(input, "curve")?;
    isg_vf_engine::validate(&curve).map_err(|e| e.to_string())?;
    Ok(curve)
}

pub fn import(path: &Path) -> Result<VfCurve, String> {
    isg_vf_engine::import_json(&file_bytes(path, "curve")?).map_err(|e| e.to_string())
}

pub fn template() -> VfCurve {
    let points = (0..isg_vf_engine::MAX_POINTS)
        .map(|i| VfPoint {
            mv: 600.0 + 2.0 * i as f64,
            base_mhz: 750.0 + 7.0 * i as f64,
            offset_mhz: 0.0,
        })
        .collect();
    VfCurve {
        points,
        lock: VfLock::None,
    }
}

pub enum LocalResult {
    Show {
        value: Value,
        view: View,
    },
    Save {
        path: PathBuf,
        bytes: Vec<u8>,
        receipt: Value,
    },
}

impl LocalResult {
    pub fn curve(curve: VfCurve, path: Option<PathBuf>, source: &str) -> Result<Self, String> {
        if let Some(path) = path {
            let bytes = isg_vf_engine::export_json(&curve).map_err(|e| e.to_string())?;
            let receipt = json!({"output":path.to_string_lossy(),"points":curve.points.len(),"source":source});
            Ok(Self::Save {
                path,
                bytes,
                receipt,
            })
        } else {
            Ok(Self::Show {
                value: serde_json::to_value(curve).map_err(|e| e.to_string())?,
                view: View::Curve,
            })
        }
    }

    pub fn emit(self, json: bool, out: &mut impl Write) -> Result<bool, Error> {
        let (value, view) = match self {
            Self::Show { value, view } => (value, view),
            Self::Save {
                path,
                bytes,
                receipt,
            } => {
                save(&path, &bytes).map_err(|e| {
                    Error::Output(io::Error::new(e.kind(), format!("saving {path:?}: {e}")))
                })?;
                (receipt, View::Fields)
            }
        };
        output::result(out, &value, view, json).map_err(Error::Output)?;
        Ok(true)
    }
}

// Stage beside the selected file so replacement is atomic, including an in-place edit.
fn save(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let (path, permissions) = destination(path)?;
    let mut staged = StagedFile::create(path)?;
    staged.file()?.write_all(bytes)?;
    staged.file()?.write_all(b"\n")?;
    if let Some(permissions) = permissions {
        #[cfg(unix)]
        let permissions = {
            use std::os::unix::fs::PermissionsExt;
            fs::Permissions::from_mode(permissions.mode() & 0o777)
        };
        staged.file()?.set_permissions(permissions)?;
    }
    staged.commit()
}

fn destination(path: &Path) -> io::Result<(PathBuf, Option<fs::Permissions>)> {
    Ok(match fs::metadata(path) {
        Ok(meta) if meta.is_file() => (fs::canonicalize(path)?, Some(meta.permissions())),
        Ok(_) => {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "expected a regular output file",
            ))
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            if fs::symlink_metadata(path).is_ok_and(|meta| meta.is_symlink()) {
                return Err(io::Error::new(
                    io::ErrorKind::NotFound,
                    "output symlink target is missing",
                ));
            }
            (path.to_owned(), None)
        }
        Err(e) => return Err(e),
    })
}

pub(crate) struct StagedFile {
    target: PathBuf,
    staging: PathBuf,
    handle: Option<File>,
    committed: bool,
}

impl StagedFile {
    pub(crate) fn private(path: &Path) -> io::Result<Self> {
        Self::create(destination(path)?.0)
    }

    fn create(path: PathBuf) -> io::Result<Self> {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let parent = path
            .parent()
            .ok_or_else(|| io::Error::other("expected a file path"))?;
        let mut options = OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        for _ in 0..32 {
            let id = NEXT.fetch_add(1, Ordering::Relaxed);
            let staging = parent.join(format!(".isgctl-{}-{id}.tmp", std::process::id()));
            if staging == path {
                continue;
            }
            let file = match options.open(&staging) {
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
                result => result?,
            };
            return Ok(Self {
                target: path,
                staging,
                handle: Some(file),
                committed: false,
            });
        }
        Err(io::Error::new(
            io::ErrorKind::AlreadyExists,
            "cannot reserve a temporary output file",
        ))
    }

    pub(crate) fn file(&mut self) -> io::Result<&mut File> {
        self.handle
            .as_mut()
            .ok_or_else(|| io::Error::other("staged file already closed"))
    }

    pub(crate) fn path(&self) -> &Path {
        &self.staging
    }

    pub(crate) fn commit(mut self) -> io::Result<()> {
        self.file()?.sync_all()?;
        drop(self.handle.take());
        fs::rename(&self.staging, &self.target)?;
        self.committed = true;
        Ok(())
    }
}

impl Drop for StagedFile {
    fn drop(&mut self) {
        drop(self.handle.take());
        if !self.committed {
            let _ = fs::remove_file(&self.staging);
        }
    }
}

fn preview_caps(index: u32, min_percent: u8, max_percent: u8) -> FanCaps {
    FanCaps {
        index,
        min_percent,
        max_percent,
        manual: true,
        restore_auto: true,
    }
}

#[derive(Args)]
pub struct FanDraft {
    /// Start from a fan policy (JSON, a file, @FILE, or -). New policies start linear at a 5 s interval.
    #[arg(long, value_name = "INPUT")]
    policy: Option<String>,
    /// Replace the node list. Repeat for every desired node.
    #[arg(long = "node", value_name = "TEMP_C=PERCENT", value_parser = fan_node, allow_hyphen_values = true)]
    nodes: Vec<FanPoint>,
    /// Remove all nodes from the draft.
    #[arg(long, conflicts_with = "nodes")]
    clear_nodes: bool,
    #[arg(long, value_name = "linear|step", value_parser = fan_mode)]
    mode: Option<FanMode>,
    #[arg(long)]
    hysteresis_c: Option<f64>,
    #[arg(long)]
    interval_ms: Option<u64>,
    /// Change periodic forced refresh. Bare flag enables it.
    #[arg(long, num_args = 0..=1, default_missing_value = "true")]
    force_refresh: Option<bool>,
    /// Change return-to-auto at zero. Bare flag enables it.
    #[arg(long, num_args = 0..=1, default_missing_value = "true")]
    zero_auto: Option<bool>,
    #[arg(long, value_name = "FILE")]
    output: PathBuf,
}

impl FanDraft {
    pub fn edit(self) -> Result<LocalResult, String> {
        let mut policy: FanPolicy = match self.policy {
            Some(input) => document(&input, "fan policy")?,
            None => FanPolicy {
                nodes: Vec::new(),
                mode: FanMode::Linear,
                hysteresis_c: 0.0,
                interval_ms: DEFAULT_INTERVAL_MS,
                force_refresh: false,
                zero_auto: false,
            },
        };
        if self.clear_nodes || !self.nodes.is_empty() {
            policy.nodes = self.nodes;
        }
        policy.mode = self.mode.unwrap_or(policy.mode);
        policy.interval_ms = self.interval_ms.unwrap_or(policy.interval_ms);
        policy.hysteresis_c = self.hysteresis_c.unwrap_or(policy.hysteresis_c);
        policy.force_refresh = self.force_refresh.unwrap_or(policy.force_refresh);
        policy.zero_auto = self.zero_auto.unwrap_or(policy.zero_auto);
        FanController::new(policy.clone(), preview_caps(0, 0, 100)).map_err(|e| e.to_string())?;
        let bytes = serde_json::to_vec(&policy).map_err(|e| e.to_string())?;
        let receipt = json!({"output":self.output.to_string_lossy(),"nodes":policy.nodes.len(),"source":"fan_policy"});
        Ok(LocalResult::Save {
            path: self.output,
            bytes,
            receipt,
        })
    }
}

#[derive(Args)]
pub struct FanPreviewOptions {
    /// Fan policy as inline JSON, a file, @FILE, or - for stdin.
    #[arg(long, value_name = "INPUT")]
    policy: String,
    /// Ordered temperatures in °C. Repeat or separate by commas.
    #[arg(
        long,
        value_name = "C[,C...]",
        value_delimiter = ',',
        default_value = "35,50,65,80,65,50",
        allow_hyphen_values = true
    )]
    temp_c: Vec<f64>,
    /// Time between samples in milliseconds. Defaults to the policy refresh interval.
    #[arg(long)]
    step_ms: Option<u64>,
    /// Channel index used in the preview requests.
    #[arg(long, default_value_t = 0)]
    index: u32,
    /// Hypothetical fan limits. Enter the measured channel limits to model a particular device.
    #[arg(long, default_value_t = 0, value_parser = clap::value_parser!(u8).range(0..=100))]
    min_percent: u8,
    /// Upper target percentage. Zero denotes an unbounded upper limit.
    #[arg(long, default_value_t = 100, value_parser = clap::value_parser!(u8).range(0..=100))]
    max_percent: u8,
}

impl FanPreviewOptions {
    pub fn preview(self) -> Result<LocalResult, String> {
        let policy: FanPolicy = document(&self.policy, "fan policy")?;
        let step_ms = self.step_ms.unwrap_or(policy.interval_ms);
        let caps = preview_caps(self.index, self.min_percent, self.max_percent);
        let mut controller =
            FanController::new(policy.clone(), caps.clone()).map_err(|e| e.to_string())?;
        let mut samples = Vec::with_capacity(self.temp_c.len());
        for (i, temp_c) in self.temp_c.iter().copied().enumerate() {
            let now_ns = (i as u64)
                .checked_mul(step_ms)
                .and_then(|ms| ms.checked_mul(1_000_000))
                .ok_or("preview time exceeds the fan controller's clock")?;
            let raw = controller.raw_percent(temp_c).map_err(|e| e.to_string())?;
            let request = controller
                .tick(temp_c, now_ns, false)
                .map_err(|e| e.to_string())?;
            samples.push(
                json!({"elapsed_ms":now_ns / 1_000_000,"temp_c":temp_c,"raw_percent":raw,
                "request":request,"cached_percent":controller.request_cache().0}),
            );
        }
        let value = json!({"source":"offline_preview","assumed_caps":caps,"policy":policy,"samples":samples});
        Ok(LocalResult::Show {
            value,
            view: View::FanPreview,
        })
    }
}
