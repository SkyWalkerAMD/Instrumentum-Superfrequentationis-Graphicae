use isg_protocol::v04::{BandwidthSample, TerminationReason};

pub(crate) struct Outcome {
    pub(crate) completed_work: u64,
    pub(crate) data_errors: u64,
    pub(crate) reason: TerminationReason,
    pub(crate) measurement: Option<BandwidthSample>,
    pub(crate) abandon_driver: bool,
    pub(crate) submitted_batches: u64,
    pub(crate) retired_batches: u64,
}

impl Outcome {
    pub(crate) fn empty(reason: TerminationReason) -> Self {
        Self {
            completed_work: 0,
            data_errors: 0,
            reason,
            measurement: None,
            abandon_driver: false,
            submitted_batches: 0,
            retired_batches: 0,
        }
    }
}

/// The broker waits for process death before releasing the device. Use after the final frame
/// has been flushed if a driver operation did not establish retirement of submitted work.
pub(crate) fn exit_after_abandon(code: i32) -> ! {
    #[cfg(target_os = "linux")]
    unsafe {
        libc::_exit(code)
    }
    #[cfg(not(target_os = "linux"))]
    std::process::exit(code)
}
