use std::{
    io::{self, Write},
    time::{Duration, Instant},
};

use isg_protocol::v04::{
    BandwidthTimeBasis, ComputeBackend, GpuBinding, GpuVendor, StressPlan, StressWorkload,
    TerminationReason,
};
use serde_json::{json, Value};

use crate::{
    job::{exit_after_abandon, Outcome},
    vulkan::{Target, Vulkan},
};

const FIRST_BATCH_WORDS: u64 = 65_536;
const EXPECTED_WORDS: u64 = FIRST_BATCH_WORDS + 3;

fn plan(workload: StressWorkload) -> StressPlan {
    StressPlan {
        // The plan requires a binding. Software selection uses only Vulkan's CPU device type.
        binding: GpuBinding {
            bdf: "ffff:ff:1f.7".parse().expect("valid placeholder BDF"),
            uuid: None,
            generation: 1,
            vendor: GpuVendor::Amd,
        },
        workload,
        expected_min_work: EXPECTED_WORDS,
        timeout_ms: 120_000,
        seed: 0x6a09_e667,
        require_sim: false,
    }
}

struct WorkloadCheck {
    workload: StressWorkload,
    device_name: Option<String>,
    timestamps_supported: bool,
    outcome: Outcome,
    progress: Vec<(u64, u64)>,
}

impl WorkloadCheck {
    fn execute(
        plan: &StressPlan,
        deadline: Instant,
        opened: Result<Vulkan, TerminationReason>,
    ) -> Self {
        let mut progress = Vec::new();
        let (device_name, timestamps_supported, outcome) = match opened {
            Ok(device) => {
                let name = device.device_name().to_owned();
                let timestamps = device.supports_timestamps();
                let outcome = device.execute(
                    plan,
                    deadline,
                    || None,
                    |completed, errors| {
                        progress.push((completed, errors));
                        true
                    },
                );
                (Some(name), timestamps, outcome)
            }
            Err(reason) => (None, false, Outcome::empty(reason)),
        };
        Self {
            workload: plan.workload,
            device_name,
            timestamps_supported,
            outcome,
            progress,
        }
    }

    fn passed(&self) -> bool {
        let Some(name) = self.device_name.as_deref() else {
            return false;
        };
        if name.trim().is_empty() {
            return false;
        }
        let Some(measurement) = self.outcome.measurement else {
            return false;
        };
        let expected_basis = match self.workload {
            StressWorkload::Vram => {
                if !self.timestamps_supported {
                    return false;
                }
                BandwidthTimeBasis::DeviceTimestamp
            }
            StressWorkload::Interconnect => BandwidthTimeBasis::HostRoundTrip,
        };
        let expected_bytes = self.workload.bytes_for_work(self.outcome.completed_work);
        let rate = measurement.rate(self.workload);
        self.outcome.reason == TerminationReason::Completed
            && self.outcome.completed_work == EXPECTED_WORDS
            && self.outcome.data_errors == 0
            && self.outcome.submitted_batches == 2
            && self.outcome.retired_batches == 2
            && !self.outcome.abandon_driver
            && self.progress == [(FIRST_BATCH_WORDS, 0), (EXPECTED_WORDS, 0)]
            && expected_bytes == Some(measurement.bytes)
            && measurement.bytes == 8 * self.outcome.completed_work
            && measurement.elapsed_ns > 0
            && measurement.time_basis == expected_basis
            && rate.is_some_and(|value| value.is_finite() && value > 0.0)
    }

    fn report(&self, plan: &StressPlan) -> Value {
        let rate = self.outcome.measurement.and_then(|m| m.rate(plan.workload));
        let (vram_gib_s, interconnect_gb_s) = match plan.workload {
            StressWorkload::Vram => (rate, None),
            StressWorkload::Interconnect => (None, rate),
        };
        let progress: Vec<_> = self
            .progress
            .iter()
            .map(|&(completed, errors)| json!({"completed_work": completed, "data_errors": errors}))
            .collect();
        json!({
            "workload": plan.workload,
            "device_name": self.device_name,
            "expected_min_work": plan.expected_min_work,
            "completed_work": self.outcome.completed_work,
            "data_errors": self.outcome.data_errors,
            "termination_reason": self.outcome.reason,
            "submitted_batches": self.outcome.submitted_batches,
            "retired_batches": self.outcome.retired_batches,
            "abandon_driver": self.outcome.abandon_driver,
            "progress": progress,
            "measurement": self.outcome.measurement,
            "vram_gib_s": vram_gib_s,
            "interconnect_gb_s": interconnect_gb_s,
            "passed": self.passed(),
        })
    }
}

fn write_report(passed: bool, workloads: &[Value]) -> i32 {
    let report = json!({
        "backend": ComputeBackend::VulkanSoftware,
        "passed": passed,
        "workloads": workloads,
    });
    let mut stdout = io::stdout().lock();
    let written = writeln!(stdout, "{report}").and_then(|()| stdout.flush());
    i32::from(!passed || written.is_err())
}

pub(crate) fn run() -> i32 {
    let mut workloads = Vec::new();
    let mut passed = true;
    for workload in [StressWorkload::Vram, StressWorkload::Interconnect] {
        let plan = plan(workload);
        let deadline = Instant::now() + Duration::from_millis(plan.timeout_ms);
        let check = WorkloadCheck::execute(&plan, deadline, Vulkan::open(&plan, Target::Software));
        passed &= check.passed();
        workloads.push(check.report(&plan));
        if check.outcome.abandon_driver {
            exit_after_abandon(write_report(false, &workloads));
        }
    }
    write_report(passed, &workloads)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn software_self_check_plan_spans_two_batches_with_three_word_tail() {
        let cap = u64::from(crate::vulkan::max_batch_words(Target::Software));
        assert_eq!(cap, FIRST_BATCH_WORDS);
        assert_eq!(FIRST_BATCH_WORDS, 65_536);
        assert_eq!(EXPECTED_WORDS, 65_539);
        assert_eq!(EXPECTED_WORDS.div_ceil(cap), 2);
        for workload in [StressWorkload::Vram, StressWorkload::Interconnect] {
            let plan = plan(workload);
            plan.validate().expect("valid software self-check plan");
            assert_eq!(plan.expected_min_work, EXPECTED_WORDS);
            assert!(!plan.require_sim);
        }
    }

    #[test]
    fn workload_check_passed_enforces_device_name_measurement_basis_and_bandwidth() {
        use isg_protocol::v04::BandwidthSample;

        fn valid_check(workload: StressWorkload) -> WorkloadCheck {
            let time_basis = match workload {
                StressWorkload::Vram => BandwidthTimeBasis::DeviceTimestamp,
                StressWorkload::Interconnect => BandwidthTimeBasis::HostRoundTrip,
            };
            WorkloadCheck {
                workload,
                device_name: Some("llvmpipe (LLVM 19.1.1, 256 bits)".to_owned()),
                timestamps_supported: true,
                outcome: Outcome {
                    completed_work: EXPECTED_WORDS,
                    data_errors: 0,
                    reason: TerminationReason::Completed,
                    measurement: Some(BandwidthSample {
                        bytes: 8 * EXPECTED_WORDS,
                        elapsed_ns: 5_000_000,
                        time_basis,
                    }),
                    abandon_driver: false,
                    submitted_batches: 2,
                    retired_batches: 2,
                },
                progress: vec![(FIRST_BATCH_WORDS, 0), (EXPECTED_WORDS, 0)],
            }
        }

        // Valid VRAM check passes and reports only vram_gib_s.
        let vram = valid_check(StressWorkload::Vram);
        assert!(vram.passed());
        let vram_report = vram.report(&plan(StressWorkload::Vram));
        assert_eq!(vram_report["passed"], json!(true));
        assert!(vram_report["vram_gib_s"]
            .as_f64()
            .is_some_and(|v| v.is_finite() && v > 0.0));
        assert!(vram_report["interconnect_gb_s"].is_null());

        // Valid Interconnect check passes and reports only interconnect_gb_s.
        let inter = valid_check(StressWorkload::Interconnect);
        assert!(inter.passed());
        let inter_report = inter.report(&plan(StressWorkload::Interconnect));
        assert_eq!(inter_report["passed"], json!(true));
        assert!(inter_report["vram_gib_s"].is_null());
        assert!(inter_report["interconnect_gb_s"]
            .as_f64()
            .is_some_and(|v| v.is_finite() && v > 0.0));

        // Missing or blank device_name fails.
        for bad_name in [None, Some(String::new()), Some("   \t ".to_owned())] {
            let mut check = valid_check(StressWorkload::Vram);
            check.device_name = bad_name;
            assert!(!check.passed());
        }

        // Missing measurement fails for both workloads.
        for workload in [StressWorkload::Vram, StressWorkload::Interconnect] {
            let mut check = valid_check(workload);
            check.outcome.measurement = None;
            assert!(!check.passed());
        }

        // Wrong byte count fails.
        for bad_bytes in [0, 8 * EXPECTED_WORDS - 1, 8 * EXPECTED_WORDS + 8] {
            let mut check = valid_check(StressWorkload::Vram);
            check.outcome.measurement.as_mut().unwrap().bytes = bad_bytes;
            assert!(!check.passed());
        }

        // Zero elapsed_ns fails.
        let mut zero_ns = valid_check(StressWorkload::Interconnect);
        zero_ns.outcome.measurement.as_mut().unwrap().elapsed_ns = 0;
        assert!(!zero_ns.passed());

        // Mismatched time_basis fails for both workloads.
        let mut wrong_vram_basis = valid_check(StressWorkload::Vram);
        wrong_vram_basis
            .outcome
            .measurement
            .as_mut()
            .unwrap()
            .time_basis = BandwidthTimeBasis::HostRoundTrip;
        assert!(!wrong_vram_basis.passed());

        let mut wrong_inter_basis = valid_check(StressWorkload::Interconnect);
        wrong_inter_basis
            .outcome
            .measurement
            .as_mut()
            .unwrap()
            .time_basis = BandwidthTimeBasis::DeviceTimestamp;
        assert!(!wrong_inter_basis.passed());

        // VRAM check requires device timestamp support; Interconnect does not.
        let mut no_ts_vram = valid_check(StressWorkload::Vram);
        no_ts_vram.timestamps_supported = false;
        assert!(!no_ts_vram.passed());

        let mut no_ts_inter = valid_check(StressWorkload::Interconnect);
        no_ts_inter.timestamps_supported = false;
        assert!(no_ts_inter.passed());
    }

    #[test]
    #[ignore = "requires a software Vulkan ICD"]
    fn software_readback_bit_error() {
        let plan = plan(StressWorkload::Vram);
        let deadline = Instant::now() + Duration::from_millis(plan.timeout_ms);
        let mut device = Vulkan::open(&plan, Target::Software).expect("open software Vulkan");
        device.inject_readback_bit_error(65_537);
        let check = WorkloadCheck::execute(&plan, deadline, Ok(device));
        assert_eq!(check.outcome.reason, TerminationReason::DataMismatch);
        assert_eq!(check.outcome.completed_work, plan.expected_min_work);
        assert_eq!(check.outcome.data_errors, 1);
        assert_eq!(check.outcome.submitted_batches, 2);
        assert_eq!(check.outcome.retired_batches, 2);
        assert_eq!(
            check.progress,
            [(FIRST_BATCH_WORDS, 0), (EXPECTED_WORDS, 1)]
        );
        assert!(!check.outcome.abandon_driver);
        assert!(!check.passed());
    }
}
