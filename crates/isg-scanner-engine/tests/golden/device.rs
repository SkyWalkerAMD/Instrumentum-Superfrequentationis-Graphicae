use isg_protocol::{
    ErrorKind, IsgError, IsgResult, ScanLimits, ScanPhase, VfCurve, VfLock, VfPoint,
};
use isg_scanner_engine::{LoadOutcome, ScanBackend, ScanBaseline, ScanObservation, LOAD_BUDGET_MS};
use serde::Deserialize;

#[derive(Clone, Copy, Deserialize)]
pub struct Sample {
    temp_mc: u32,
    power_mw: u32,
    voltage_mv: u32,
}

#[derive(Clone, Deserialize)]
pub struct Inputs {
    pub voltage_mv: Vec<f64>,
    pub base_index: usize,
    pub upper_lock_index: usize,
    pub readback_quantum_mhz: i32,
    pub last_stable_offset_mhz: [i32; 4],
    pub initial_lock: VfLock,
    #[serde(default)]
    pub requested: ScanLimits,
    #[serde(default)]
    pub device_limits: ScanLimits,
    #[serde(default)]
    pub quantizer_bias_mhz: i32,
    #[serde(default)]
    pub first_anchor_jumps_mhz: Vec<i32>,
    pub stress_results: Option<Vec<bool>>,
    pub unstable_interior_index: Option<usize>,
    pub interior_max_offset_mhz: Option<i32>,
    #[serde(default)]
    pub fault: String,
    #[serde(default)]
    pub interrupt: String,
    #[serde(default)]
    pub sample_after: String,
    #[serde(default)]
    pub sample_status: String,
    pub sample: Option<Sample>,
}

pub struct Device {
    pub inputs: Inputs,
    pub original: ScanBaseline,
    pub physical: ScanBaseline,
    pub phase: ScanPhase,
    pub writes: usize,
    pub operations: usize,
    pub final_restore_requests: usize,
    pub final_restore_reads: usize,
    pub quantum_requests: i32,
    pub jumps: Vec<i32>,
    pub loads: Vec<Vec<i32>>,
    pub stress_rounds: usize,
    pub cap_mw: u32,
    selected: Option<(usize, i32)>,
    loaded_indices: Vec<usize>,
    stress: bool,
    lost: bool,
}

impl Device {
    pub fn new(inputs: Inputs) -> Self {
        let points = inputs
            .voltage_mv
            .iter()
            .enumerate()
            .map(|(i, &mv)| VfPoint {
                mv,
                base_mhz: 1000.0 + 20.0 * i as f64,
                offset_mhz: if i % 2 == 0 { -7.0 } else { 3.0 },
            })
            .collect();
        let original = ScanBaseline {
            curve: VfCurve {
                points,
                lock: inputs.initial_lock.clone(),
            },
            base_index: inputs.base_index,
            upper_lock_index: inputs.upper_lock_index,
        };
        Self {
            inputs,
            physical: original.clone(),
            original,
            phase: ScanPhase::Idle,
            writes: 0,
            operations: 0,
            final_restore_requests: 0,
            final_restore_reads: 0,
            quantum_requests: 0,
            jumps: vec![],
            loads: vec![],
            stress_rounds: 0,
            cap_mw: 250_000,
            selected: None,
            loaded_indices: vec![],
            stress: false,
            lost: false,
        }
    }

    pub fn interrupt_due(&self) -> bool {
        match self.inputs.interrupt.as_str() {
            "quantum_cancel" => self.quantum_requests > 0,
            "probe_cancel" | "safeguard_probe" => !self.loads.is_empty(),
            "stress_cancel" => self.stress_rounds > 0,
            "restore_cancel" | "safeguard_restoring" => self.final_restore_requests > 0,
            "" => false,
            unknown => panic!("unknown interrupt {unknown}"),
        }
    }

    fn missing(&self) -> IsgError {
        IsgError::new(ErrorKind::DeviceLost, "fixture disconnected")
    }

    fn quantize(&self, index: usize, request: i32) -> i32 {
        let is_first_anchor = self.phase == ScanPhase::Probe
            && self
                .loaded_indices
                .first()
                .is_none_or(|&first| index == first);
        if is_first_anchor && !self.inputs.first_anchor_jumps_mhz.is_empty() {
            return self
                .inputs
                .first_anchor_jumps_mhz
                .iter()
                .copied()
                .take_while(|bin| *bin <= request)
                .last()
                .unwrap_or(0);
        }
        if self.phase == ScanPhase::MeasureQuantum {
            match self.inputs.fault.as_str() {
                "quantum_stuck" => return 0,
                "decreasing_quantum_readback" if request == 16 => return 0,
                _ => {}
            }
        }
        if is_first_anchor && self.inputs.fault == "anchor_stuck" {
            return 7 * self.inputs.readback_quantum_mhz;
        }
        let q = self.inputs.readback_quantum_mhz;
        (request + self.inputs.quantizer_bias_mhz) / q * q
    }
}

impl ScanBackend for Device {
    fn baseline(&mut self) -> IsgResult<ScanBaseline> {
        self.operations += 1;
        if self.phase == ScanPhase::Restoring {
            self.final_restore_reads += 1;
            if self.inputs.fault == "restore_read_error" {
                return Err(IsgError::new(ErrorKind::Readback, "fixture unreadable"));
            }
        }
        if self.lost {
            return Err(self.missing());
        }
        Ok(self.physical.clone())
    }

    fn zero_offsets(&mut self) -> IsgResult<()> {
        self.operations += 1;
        self.writes += 1;
        if self.inputs.fault != "zero_ignored" {
            for p in &mut self.physical.curve.points {
                p.offset_mhz = 0.0;
            }
        }
        Ok(())
    }

    fn request_offset(&mut self, index: usize, request: i32) -> IsgResult<i32> {
        self.operations += 1;
        self.writes += 1;
        let read = self.quantize(index, request);
        if self.phase == ScanPhase::MeasureQuantum {
            assert_eq!(index, 0);
            self.quantum_requests += 1;
            assert_eq!(request, self.quantum_requests, "measure in 1 MHz requests");
            if self.physical.curve.points[index].offset_mhz != f64::from(read) {
                self.jumps.push(request);
            }
        } else if let Some((previous_index, previous)) = self.selected.filter(|_| request != 0) {
            if index == previous_index {
                assert_eq!(request, previous + 1, "seek in 1 MHz requests");
            }
        }
        self.selected = Some((index, request));
        self.physical.curve.points[index].offset_mhz = f64::from(read);
        self.physical.curve.lock = VfLock::Node { index };
        if self.inputs.fault == "partial_offset_write" && request == 11 {
            return Err(IsgError::new(
                ErrorKind::Readback,
                "fixture lost write reply",
            ));
        }
        Ok(read)
    }

    fn observation(&mut self) -> IsgResult<ScanObservation> {
        self.operations += 1;
        if self.lost {
            return Err(self.missing());
        }
        let mut sample = Sample {
            temp_mc: 45_000,
            power_mw: 130_000,
            voltage_mv: 700,
        };
        let injected = match self.inputs.sample_after.as_str() {
            "start" => true,
            "quantum_write" => self.quantum_requests > 0,
            "first_load" => !self.loads.is_empty(),
            "final_restore" => self.final_restore_requests > 0,
            "" => false,
            unknown => panic!("unknown sample time {unknown}"),
        };
        if injected {
            match self.inputs.sample_status.as_str() {
                "stale" => return Err(IsgError::new(ErrorKind::Stale, "fixture stale")),
                "missing" => return Err(IsgError::new(ErrorKind::Unavailable, "fixture missing")),
                "" => {}
                unknown => panic!("unknown sample status {unknown}"),
            }
            if let Some(s) = self.inputs.sample {
                sample = s;
            }
        }
        Ok(ScanObservation {
            temp_mc: sample.temp_mc,
            power_mw: sample.power_mw,
            voltage_mv: sample.voltage_mv,
        })
    }

    fn load_round(&mut self, index: usize, budget_ms: u32) -> IsgResult<LoadOutcome> {
        self.operations += 1;
        assert_eq!(budget_ms, LOAD_BUDGET_MS);
        assert!(budget_ms >= 5_000);
        if self.stress {
            assert_eq!(self.physical.curve.lock, VfLock::None);
            assert_eq!(index, self.loaded_indices[self.stress_rounds % 4]);
            if self.inputs.fault == "stress_driver_reset" {
                return Ok(LoadOutcome::DriverReset);
            }
            let round = self.stress_rounds;
            self.stress_rounds += 1;
            let mut pass = self
                .inputs
                .stress_results
                .as_ref()
                .is_none_or(|outcomes| outcomes[round]);
            if let (Some(i), Some(max)) = (
                self.inputs.unstable_interior_index,
                self.inputs.interior_max_offset_mhz,
            ) {
                pass &= self.physical.curve.points[i].offset_mhz <= f64::from(max);
            }
            return Ok(if pass {
                LoadOutcome::Stable
            } else {
                LoadOutcome::ComputationError
            });
        }
        let (written_index, request) = self.selected.unwrap();
        assert_eq!(index, written_index);
        if self.loaded_indices.last() != Some(&index) {
            assert_eq!(request, self.inputs.readback_quantum_mhz * 7);
            self.loaded_indices.push(index);
            self.loads.push(vec![]);
        }
        self.loads.last_mut().unwrap().push(request);
        Ok(match self.inputs.fault.as_str() {
            "driver_reset" => LoadOutcome::DriverReset,
            "disconnected_load" => LoadOutcome::Disconnected,
            "persistent_loss" => {
                self.lost = true;
                LoadOutcome::Disconnected
            }
            "throttled" => LoadOutcome::Throttled,
            _ if request <= self.inputs.last_stable_offset_mhz[self.loads.len() - 1] => {
                LoadOutcome::Stable
            }
            _ => LoadOutcome::ComputationError,
        })
    }

    fn set_curve(&mut self, curve: &VfCurve) -> IsgResult<()> {
        self.operations += 1;
        self.writes += 1;
        self.stress = true;
        self.selected = None;
        self.physical.curve = curve.clone();
        if self.inputs.fault == "candidate_mismatch" {
            self.physical.curve.points[0].offset_mhz += 1.0;
        }
        Ok(())
    }

    fn restore(&mut self, baseline: &ScanBaseline) -> IsgResult<()> {
        self.operations += 1;
        self.writes += 1;
        assert_eq!(baseline, &self.original);
        let final_restore = self.phase == ScanPhase::Restoring;
        if final_restore {
            self.final_restore_requests += 1;
        }
        if self.lost {
            return Err(self.missing());
        }
        if (final_restore && self.inputs.fault == "restore_rejected")
            || (!final_restore && self.inputs.fault == "measurement_restore_rejected")
        {
            return Err(IsgError::new(ErrorKind::Io, "fixture rejected restore"));
        }
        self.physical = baseline.clone();
        self.selected = None;
        self.stress = false;
        if final_restore {
            match self.inputs.fault.as_str() {
                "restore_ack_lost" => {
                    return Err(IsgError::new(ErrorKind::Io, "fixture lost restore reply"))
                }
                "restore_lock_mismatch" => self.physical.curve.lock = VfLock::None,
                "restore_row_mismatch" => {
                    self.physical.curve.points.last_mut().unwrap().offset_mhz += 1.0
                }
                _ => {}
            }
        }
        Ok(())
    }
}
