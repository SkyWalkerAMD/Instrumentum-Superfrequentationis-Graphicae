use std::{
    io::{self, Write},
    time::{Duration, Instant},
};

use isg_protocol::v04::{
    ComputeBackend, GpuBinding, GpuVendor, StressPlan, StressWorkload, TerminationReason,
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
    device_name: Option<String>,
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
        let (device_name, outcome) = match opened {
            Ok(device) => {
                let name = device.device_name().to_owned();
                let outcome = device.execute(
                    plan,
                    deadline,
                    || None,
                    |completed, errors| {
                        progress.push((completed, errors));
                        true
                    },
                );
                (Some(name), outcome)
            }
            Err(reason) => (None, Outcome::empty(reason)),
        };
        Self {
            device_name,
            outcome,
            progress,
        }
    }

    fn passed(&self) -> bool {
        self.outcome.reason == TerminationReason::Completed
            && self.outcome.completed_work == EXPECTED_WORDS
            && self.outcome.data_errors == 0
            && self.outcome.submitted_batches == 2
            && self.outcome.retired_batches == 2
            && !self.outcome.abandon_driver
            && self.progress == [(FIRST_BATCH_WORDS, 0), (EXPECTED_WORDS, 0)]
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
