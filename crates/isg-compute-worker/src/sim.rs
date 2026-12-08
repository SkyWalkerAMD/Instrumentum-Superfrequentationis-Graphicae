use crate::{job::Outcome, reference};
use isg_protocol::v04::{StressPlan, StressWorkload, TerminationReason};
use std::time::{Duration, Instant};

const BATCH_WORDS: u64 = 4096;
const BATCH_DELAY: Duration = Duration::from_millis(10);

pub(crate) struct Simulator {
    input: Vec<u32>,
    output: Vec<u32>,
}

impl Simulator {
    pub(crate) fn open(plan: &StressPlan) -> Result<Self, TerminationReason> {
        fn buffer(words: usize) -> Result<Vec<u32>, TerminationReason> {
            let mut data = Vec::new();
            data.try_reserve_exact(words)
                .map_err(|_| TerminationReason::OutOfMemory)?;
            data.resize(words, 0);
            Ok(data)
        }

        let words = plan.expected_min_work.min(BATCH_WORDS) as usize;
        Ok(Self {
            input: buffer(words)?,
            output: buffer(words)?,
        })
    }

    pub(crate) fn execute(
        mut self,
        plan: &StressPlan,
        deadline: Instant,
        mut control: impl FnMut() -> Option<TerminationReason>,
        mut progress: impl FnMut(u64, u64) -> bool,
    ) -> Outcome {
        let mut completed_work = 0;
        let mut data_errors = 0;
        let reason = loop {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                break TerminationReason::TimedOut;
            }
            if let Some(reason) = control() {
                break reason;
            }
            if completed_work == plan.expected_min_work {
                break TerminationReason::Completed;
            }

            // Keep a multi-batch run observable and cancellable independently of host speed.
            std::thread::sleep(remaining.min(BATCH_DELAY));
            if Instant::now() >= deadline {
                break TerminationReason::TimedOut;
            }
            if let Some(reason) = control() {
                break reason;
            }
            let count = (plan.expected_min_work - completed_work).min(BATCH_WORDS) as usize;
            let first = completed_work as u32;
            let input = &mut self.input[..count];
            let output = &mut self.output[..count];
            reference::fill_input(plan.seed, first, input);
            match plan.workload {
                StressWorkload::Vram => {
                    for (dst, src) in output.iter_mut().zip(input.iter()) {
                        *dst = !*src;
                    }
                }
                StressWorkload::Interconnect => {
                    for (i, dst) in output.iter_mut().enumerate() {
                        let next = input[(i + 1) % count];
                        *dst = next.wrapping_add((i as u32) ^ 0x85eb_ca6b);
                    }
                }
            }
            data_errors += reference::error_count(plan.workload, plan.seed, first, output);
            completed_work += count as u64;
            if !progress(completed_work, data_errors) {
                break TerminationReason::WorkerExit;
            }
            if data_errors != 0 {
                break TerminationReason::DataMismatch;
            }
        };

        Outcome {
            completed_work,
            data_errors,
            ..Outcome::empty(reason)
        }
    }
}
