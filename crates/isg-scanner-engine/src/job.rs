use crate::curve::{anchor_indices, clock_mhz, interpolate, zero_readback_matches};
use crate::{
    confidence_pct, LoadOutcome, ScanBackend, ScanBaseline, LOAD_BUDGET_MS, STRESS_ROUNDS,
};
use isg_protocol::{
    ErrorKind, IsgError, IsgResult, PciBdf, ScanAnchor, ScanLimits, ScanPhase, ScanProgress,
    VfCurve,
};

// Bound the 1 MHz search when a driver has no next bin or a load never fails.
const MAX_PROBE_REQUEST_MHZ: i32 = 20_000;
type StepResult<T> = Result<T, &'static str>;

#[derive(Debug, Clone, Copy)]
enum Attempt {
    First,
    Zero,
    Seek { last_request: i32, last_read: i32 },
}

#[derive(Debug, Clone, Copy)]
struct Probe {
    anchor: usize,
    request: i32,
    attempt: Attempt,
}

#[derive(Debug, Clone, Copy)]
enum Stage {
    Zero,
    VerifyZero,
    Measure {
        request: i32,
        previous: i32,
        first_jump: Option<i32>,
    },
    UndoMeasurement,
    VerifyMeasurement,
    Write(Probe),
    Load(Probe, i32),
    Install,
    VerifyInstall,
    Stress {
        passed: u32,
        done: u32,
    },
    Restore,
    VerifyRestore {
        acknowledged: bool,
    },
    Done,
}

/// An incremental scan bound to one device and one daemon job ID. The scheduler
/// retains exclusive ownership of the bound backend and journals baseline()
/// before its first step. Dropping a live job does not perform hardware I/O.
#[derive(Debug)]
pub struct ScanJob {
    baseline: ScanBaseline,
    indices: [usize; 4],
    progress: ScanProgress,
    stage: Stage,
    after_restore: ScanPhase,
    candidate: Option<VfCurve>,
}

impl ScanJob {
    pub fn start(
        device: PciBdf,
        job_id: u64,
        requested: ScanLimits,
        device_limits: ScanLimits,
        backend: &mut dyn ScanBackend,
    ) -> IsgResult<Self> {
        let limits = ScanLimits {
            max_temp_mc: requested.max_temp_mc.min(device_limits.max_temp_mc),
            max_power_mw: requested.max_power_mw.min(device_limits.max_power_mw),
            max_voltage_mv: requested.max_voltage_mv.min(device_limits.max_voltage_mv),
        };
        if job_id == 0
            || [
                limits.max_temp_mc,
                limits.max_power_mw,
                limits.max_voltage_mv,
            ]
            .contains(&0)
        {
            return Err(IsgError::invalid("invalid_job_or_limits"));
        }
        let baseline = backend.baseline()?;
        let indices = anchor_indices(&baseline)?;
        check_safety(backend, limits).map_err(|(kind, reason)| IsgError::new(kind, reason))?;
        Ok(Self {
            baseline,
            indices,
            progress: ScanProgress {
                device,
                job_id: Some(job_id),
                phase: ScanPhase::MeasureQuantum,
                limits,
                anchor: None,
                voltage_mv: None,
                frequency_mhz: None,
                quantum_mhz: None,
                anchors: Vec::with_capacity(4),
                confidence_pct: None,
                restored: false,
                reason: None,
                curve: None,
            },
            stage: Stage::Zero,
            after_restore: ScanPhase::Completed,
            candidate: None,
        })
    }

    pub fn baseline(&self) -> &ScanBaseline {
        &self.baseline
    }

    pub fn progress(&self) -> &ScanProgress {
        &self.progress
    }

    pub fn is_terminal(&self) -> bool {
        matches!(self.stage, Stage::Done)
    }

    pub fn cancel(&mut self) -> &ScanProgress {
        if self.after_restore == ScanPhase::Completed {
            self.restore_then(ScanPhase::Cancelled, Some("cancelled"));
        }
        &self.progress
    }

    pub fn abort(&mut self, reason: &'static str) -> &ScanProgress {
        if self.after_restore != ScanPhase::Aborted {
            self.restore_then(ScanPhase::Aborted, Some(reason));
        }
        &self.progress
    }

    fn restore_then(&mut self, end: ScanPhase, reason: Option<&'static str>) {
        if self.is_terminal() {
            return;
        }
        self.after_restore = end;
        self.progress.reason = reason.map(str::to_owned);
        if end != ScanPhase::Completed {
            self.candidate = None;
        }
        if self.progress.phase != ScanPhase::Restoring {
            self.progress.phase = ScanPhase::Restoring;
            self.stage = Stage::Restore;
        }
    }

    /// Advances at most one curve operation or workload round. Restoration and
    /// its independent readback proceed even if current safety telemetry fails.
    pub fn step(&mut self, backend: &mut dyn ScanBackend) -> &ScanProgress {
        match self.stage {
            Stage::Restore => {
                let acknowledged = backend.restore(&self.baseline).is_ok();
                self.stage = Stage::VerifyRestore { acknowledged };
            }
            Stage::VerifyRestore { acknowledged } => self.finish(backend, acknowledged),
            Stage::Done => {}
            stage => {
                let result = check_safety(backend, self.progress.limits)
                    .map_err(|(_, reason)| reason)
                    .and_then(|()| self.advance(backend, stage));
                if let Err(reason) = result {
                    self.abort(reason);
                }
            }
        }
        &self.progress
    }

    fn finish(&mut self, backend: &mut dyn ScanBackend, acknowledged: bool) {
        let read = backend.baseline();
        let failure = match read {
            _ if !acknowledged => Some("restore_rejected"),
            Err(_) => Some("restore_readback_failed"),
            Ok(snapshot) if snapshot != self.baseline => Some("restore_mismatch"),
            Ok(_) => None,
        };
        if let Some(reason) = failure {
            self.progress.phase = ScanPhase::RestoreFailed;
            self.progress.reason = Some(reason.into());
        } else {
            self.progress.restored = true;
            if self.after_restore == ScanPhase::Completed {
                if let Err((_, reason)) = check_safety(backend, self.progress.limits) {
                    self.abort(reason);
                }
            }
            self.progress.phase = self.after_restore;
            if self.after_restore == ScanPhase::Completed {
                self.progress.curve = self.candidate.take();
            }
        }
        self.candidate = None;
        self.stage = Stage::Done;
    }

    fn advance(&mut self, backend: &mut dyn ScanBackend, stage: Stage) -> StepResult<()> {
        match stage {
            Stage::Zero => {
                backend
                    .zero_offsets()
                    .map_err(|e| code(e, "zero_offsets_failed"))?;
                self.stage = Stage::VerifyZero;
            }
            Stage::VerifyZero => {
                let read = backend
                    .baseline()
                    .map_err(|e| code(e, "zero_readback_failed"))?;
                if !zero_readback_matches(&self.baseline, &read) {
                    return Err("zero_readback_mismatch");
                }
                self.stage = Stage::Measure {
                    request: 1,
                    previous: 0,
                    first_jump: None,
                };
            }
            Stage::Measure {
                request,
                previous,
                first_jump,
            } => {
                let read = self.write(backend, 0, request)?;
                if read < previous {
                    return Err("nonmonotonic_readback");
                }
                let mut first = first_jump;
                if read != previous {
                    if let Some(first) = first_jump {
                        self.progress.quantum_mhz = Some((request - first) as u32);
                        self.stage = Stage::UndoMeasurement;
                        return Ok(());
                    }
                    first = Some(request);
                }
                self.stage = Stage::Measure {
                    request: next_request(request, "quantum_unknown")?,
                    previous: read,
                    first_jump: first,
                };
            }
            Stage::UndoMeasurement => {
                backend
                    .restore(&self.baseline)
                    .map_err(|e| code(e, "measurement_restore_failed"))?;
                self.stage = Stage::VerifyMeasurement;
            }
            Stage::VerifyMeasurement => {
                let read = backend
                    .baseline()
                    .map_err(|e| code(e, "measurement_readback_failed"))?;
                if read != self.baseline {
                    return Err("measurement_restore_mismatch");
                }
                self.begin_anchor(0)?;
            }
            Stage::Write(probe) => self.write_probe(backend, probe)?,
            Stage::Load(probe, read) => {
                let stable = self.load(backend, self.indices[probe.anchor])?;
                self.probe_result(probe, read, stable)?;
            }
            Stage::Install => {
                let curve = self.candidate.as_ref().ok_or("missing_candidate")?;
                backend
                    .set_curve(curve)
                    .map_err(|e| code(e, "set_curve_failed"))?;
                self.stage = Stage::VerifyInstall;
            }
            Stage::VerifyInstall => {
                let read = backend
                    .baseline()
                    .map_err(|e| code(e, "candidate_readback_failed"))?;
                if Some(&read.curve) != self.candidate.as_ref() {
                    return Err("candidate_mismatch");
                }
                self.stage = Stage::Stress { passed: 0, done: 0 };
            }
            Stage::Stress { passed, done } => {
                let stable = self.load(backend, self.indices[(done % 4) as usize])?;
                let done = done + 1;
                let passed = passed + u32::from(stable);
                self.progress.confidence_pct = confidence_pct(passed, done);
                if done == STRESS_ROUNDS {
                    self.restore_then(ScanPhase::Completed, None);
                } else {
                    self.stage = Stage::Stress { passed, done };
                }
            }
            Stage::Restore | Stage::VerifyRestore { .. } | Stage::Done => unreachable!(),
        }
        Ok(())
    }

    fn quantum(&self) -> StepResult<i32> {
        self.progress
            .quantum_mhz
            .and_then(|q| i32::try_from(q).ok())
            .filter(|q| *q > 0)
            .ok_or("invalid_quantum")
    }

    fn begin_anchor(&mut self, anchor: usize) -> StepResult<()> {
        let request = self
            .quantum()?
            .checked_mul(7)
            .filter(|r| *r <= MAX_PROBE_REQUEST_MHZ)
            .ok_or("probe_limit")?;
        self.progress.phase = ScanPhase::Probe;
        self.progress.anchor = Some(anchor as u8);
        self.progress.voltage_mv = Some(self.baseline.curve.points[self.indices[anchor]].mv as u32);
        self.progress.frequency_mhz = None;
        self.stage = Stage::Write(Probe {
            anchor,
            request,
            attempt: Attempt::First,
        });
        Ok(())
    }

    fn write(
        &mut self,
        backend: &mut dyn ScanBackend,
        index: usize,
        request: i32,
    ) -> StepResult<i32> {
        let point = &self.baseline.curve.points[index];
        if point.mv >= f64::from(self.progress.limits.max_voltage_mv) {
            return Err("voltage_limit");
        }
        clock_mhz(point, f64::from(request)).ok_or("clock_out_of_range")?;
        let read = backend
            .request_offset(index, request)
            .map_err(|e| code(e, "offset_readback_failed"))?;
        if read < 0 {
            return Err("negative_readback");
        }
        self.progress.voltage_mv = Some(point.mv as u32);
        self.progress.frequency_mhz =
            Some(clock_mhz(point, f64::from(read)).ok_or("clock_out_of_range")?);
        Ok(read)
    }

    fn write_probe(&mut self, backend: &mut dyn ScanBackend, probe: Probe) -> StepResult<()> {
        let read = self.write(backend, self.indices[probe.anchor], probe.request)?;
        match probe.attempt {
            Attempt::Zero if read != 0 => return Err("zero_readback_mismatch"),
            Attempt::Seek { last_read, .. } if read < last_read => {
                return Err("nonmonotonic_readback")
            }
            Attempt::Seek { last_read, .. } if read == last_read => {
                self.stage = Stage::Write(Probe {
                    request: next_request(probe.request, "probe_limit")?,
                    ..probe
                });
            }
            _ => self.stage = Stage::Load(probe, read),
        }
        Ok(())
    }

    fn load(&self, backend: &mut dyn ScanBackend, index: usize) -> StepResult<bool> {
        let outcome = backend
            .load_round(index, LOAD_BUDGET_MS)
            .map_err(|e| code(e, "load_failed"))?;
        match outcome {
            LoadOutcome::DriverReset => return Err("driver_reset"),
            LoadOutcome::Disconnected => return Err("device_lost"),
            LoadOutcome::Throttled => return Err("throttled"),
            LoadOutcome::Stable | LoadOutcome::ComputationError => {}
        }
        check_safety(backend, self.progress.limits).map_err(|(_, reason)| reason)?;
        Ok(outcome == LoadOutcome::Stable)
    }

    fn probe_result(&mut self, probe: Probe, read: i32, stable: bool) -> StepResult<()> {
        match (probe.attempt, stable) {
            (Attempt::Zero, false) => {
                return Err(if probe.anchor == 0 {
                    "load_unavailable"
                } else {
                    "zero_offset_failed"
                })
            }
            (Attempt::Zero, true) => self.finish_anchor(probe.anchor, 0)?,
            (Attempt::First, false) => {
                self.stage = Stage::Write(Probe {
                    request: 0,
                    attempt: Attempt::Zero,
                    ..probe
                });
            }
            (Attempt::Seek { last_request, .. }, false) => {
                // The last successful request is the failed request minus the
                // actual crossing interval, including irregular driver bins.
                let margin = self.quantum()?.checked_mul(4).ok_or("invalid_quantum")?;
                self.finish_anchor(probe.anchor, (last_request - margin).max(0))?;
            }
            (_, true) => {
                self.stage = Stage::Write(Probe {
                    request: next_request(probe.request, "probe_limit")?,
                    attempt: Attempt::Seek {
                        last_request: probe.request,
                        last_read: read,
                    },
                    ..probe
                });
            }
        }
        Ok(())
    }

    fn finish_anchor(&mut self, anchor: usize, offset_mhz: i32) -> StepResult<()> {
        let index = self.indices[anchor];
        self.progress.anchors.push(ScanAnchor {
            index: index as u16,
            voltage_mv: self.baseline.curve.points[index].mv as u32,
            offset_mhz,
        });
        if anchor + 1 < self.indices.len() {
            self.begin_anchor(anchor + 1)?;
        } else {
            self.candidate = Some(interpolate(
                &self.baseline,
                self.indices,
                &self.progress.anchors,
            )?);
            self.progress.anchor = None;
            self.progress.voltage_mv = None;
            self.progress.frequency_mhz = None;
            self.progress.phase = ScanPhase::Stress;
            self.stage = Stage::Install;
        }
        Ok(())
    }
}

fn next_request(request: i32, exhausted: &'static str) -> StepResult<i32> {
    if request >= MAX_PROBE_REQUEST_MHZ {
        Err(exhausted)
    } else {
        Ok(request + 1)
    }
}

fn code(error: IsgError, fallback: &'static str) -> &'static str {
    match error.kind {
        ErrorKind::Unsupported => "unsupported",
        ErrorKind::Stale => "stale_input",
        ErrorKind::DeviceLost => "device_lost",
        ErrorKind::Timeout => "backend_timeout",
        ErrorKind::Permission => "permission_denied",
        ErrorKind::Conflict => "device_conflict",
        _ => fallback,
    }
}

fn check_safety(
    backend: &mut dyn ScanBackend,
    limits: ScanLimits,
) -> Result<(), (ErrorKind, &'static str)> {
    let sample = backend.observation().map_err(|e| {
        let kind = e.kind;
        (kind, code(e, "telemetry_unavailable"))
    })?;
    let reason = if sample.temp_mc >= limits.max_temp_mc {
        "temperature_limit"
    } else if sample.power_mw >= limits.max_power_mw {
        "power_limit"
    } else if sample.voltage_mv >= limits.max_voltage_mv {
        "voltage_limit"
    } else {
        return Ok(());
    };
    Err((ErrorKind::Conflict, reason))
}
