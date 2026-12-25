use std::time::{Duration, Instant};

use ash::vk;
use isg_protocol::v04::{GpuVendor, TerminationReason};

const POLL_SLICE: Duration = Duration::from_millis(10);

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub(crate) struct DeviceAccessProbe {
    pub(crate) readable_render_nodes: usize,
    pub(crate) inaccessible_render_nodes: usize,
    pub(crate) nvidia_ctl_present: bool,
}

pub(crate) fn classify_vk(error: vk::Result) -> TerminationReason {
    match error {
        vk::Result::TIMEOUT => TerminationReason::TimedOut,
        vk::Result::ERROR_DEVICE_LOST => TerminationReason::DeviceLost,
        vk::Result::ERROR_OUT_OF_DEVICE_MEMORY | vk::Result::ERROR_OUT_OF_HOST_MEMORY => {
            TerminationReason::OutOfMemory
        }
        vk::Result::ERROR_FEATURE_NOT_PRESENT
        | vk::Result::ERROR_EXTENSION_NOT_PRESENT
        | vk::Result::ERROR_LAYER_NOT_PRESENT
        | vk::Result::ERROR_FORMAT_NOT_SUPPORTED
        | vk::Result::ERROR_INCOMPATIBLE_DRIVER => TerminationReason::Unsupported,
        _ => TerminationReason::WorkerExit,
    }
}

pub(crate) fn classify_vk_discovery(
    error: vk::Result,
    vendor: Option<GpuVendor>,
    probe: &DeviceAccessProbe,
) -> TerminationReason {
    if error != vk::Result::ERROR_INITIALIZATION_FAILED {
        return classify_vk(error);
    }
    match vendor {
        Some(GpuVendor::Nvidia) => {
            if probe.nvidia_ctl_present {
                TerminationReason::WorkerExit
            } else {
                TerminationReason::Unsupported
            }
        }
        Some(GpuVendor::Amd) => {
            if probe.readable_render_nodes > 0 {
                TerminationReason::WorkerExit
            } else {
                TerminationReason::Unsupported
            }
        }
        None => TerminationReason::Unsupported,
    }
}

#[derive(Debug)]
pub(crate) struct FenceStop {
    pub(crate) reason: TerminationReason,
    /// Only a successful wait proves retirement of the submission covered by this fence.
    pub(crate) retired: bool,
}

/// Poll one submitted fence using the absolute deadline shared by every batch in the job.
/// `cancelled` must be nonblocking. `wait_once` receives a finite Vulkan timeout in nanoseconds.
/// On an unconfirmed fence, keep its resources alive, flush the terminal report and exit
/// the disposable worker without running Vulkan teardown. The broker owns the hard deadline.
pub(crate) fn poll_fence(
    deadline: Instant,
    cancelled: impl FnMut() -> bool,
    wait_once: impl FnMut(u64) -> Result<(), vk::Result>,
) -> Result<(), FenceStop> {
    poll_fence_with_clock(deadline, cancelled, wait_once, Instant::now)
}

fn poll_fence_with_clock(
    deadline: Instant,
    mut cancelled: impl FnMut() -> bool,
    mut wait_once: impl FnMut(u64) -> Result<(), vk::Result>,
    mut now: impl FnMut() -> Instant,
) -> Result<(), FenceStop> {
    let mut retired = false;
    loop {
        let cancel_requested = cancelled();
        let remaining = deadline.saturating_duration_since(now());
        if remaining.is_zero() {
            return Err(FenceStop {
                reason: TerminationReason::TimedOut,
                retired,
            });
        }
        if cancel_requested {
            return Err(FenceStop {
                reason: TerminationReason::Cancelled,
                retired,
            });
        }
        if retired {
            return Ok(());
        }

        let timeout_ns = remaining.min(POLL_SLICE).as_nanos() as u64;
        match wait_once(timeout_ns) {
            Ok(()) => retired = true,
            Err(vk::Result::TIMEOUT) => continue,
            Err(error) => {
                return Err(FenceStop {
                    reason: classify_vk(error),
                    retired: false,
                });
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;

    #[test]
    fn a_slice_timeout_can_be_followed_by_normal_completion() {
        let mut waits = 0;
        poll_fence(
            Instant::now() + Duration::from_secs(60),
            || false,
            |timeout_ns| {
                assert!((1..=10_000_000).contains(&timeout_ns));
                waits += 1;
                if waits == 1 {
                    Err(vk::Result::TIMEOUT)
                } else {
                    Ok(())
                }
            },
        )
        .unwrap();
        assert_eq!(waits, 2);
    }

    #[test]
    fn cancel_before_wait_has_no_retirement_evidence() {
        let stop = poll_fence(
            Instant::now() + Duration::from_secs(60),
            || true,
            |_| panic!("a pre-cancelled wait reached the driver"),
        )
        .unwrap_err();
        assert_eq!(stop.reason, TerminationReason::Cancelled);
        assert!(!stop.retired);
    }

    #[test]
    fn cancel_during_a_slice_preserves_the_observed_fence_state() {
        for signalled in [false, true] {
            let cancel = Cell::new(false);
            let stop = poll_fence(
                Instant::now() + Duration::from_secs(60),
                || cancel.get(),
                |_| {
                    assert!(!cancel.replace(true));
                    if signalled {
                        Ok(())
                    } else {
                        Err(vk::Result::TIMEOUT)
                    }
                },
            )
            .unwrap_err();
            assert_eq!(stop.reason, TerminationReason::Cancelled);
            assert_eq!(stop.retired, signalled);
        }
    }

    #[test]
    fn expired_deadline_skips_the_driver() {
        let stop = poll_fence(
            Instant::now(),
            || false,
            |_| panic!("an expired wait reached the driver"),
        )
        .unwrap_err();
        assert_eq!(stop.reason, TerminationReason::TimedOut);
        assert!(!stop.retired);
    }

    #[test]
    fn shared_deadline_limits_each_wait_and_preserves_a_late_signal() {
        for signalled in [false, true] {
            let start = Instant::now();
            let now = Cell::new(start);
            let deadline = start + Duration::from_millis(13);
            let mut waits = Vec::new();
            let stop = poll_fence_with_clock(
                deadline,
                || false,
                |timeout_ns| {
                    assert!(timeout_ns > 0);
                    waits.push(timeout_ns);
                    now.set(now.get() + Duration::from_nanos(timeout_ns));
                    if signalled && now.get() >= deadline {
                        Ok(())
                    } else {
                        Err(vk::Result::TIMEOUT)
                    }
                },
                || now.get(),
            )
            .unwrap_err();
            assert_eq!(waits, [10_000_000, 3_000_000]);
            assert_eq!(stop.reason, TerminationReason::TimedOut);
            assert_eq!(stop.retired, signalled);
        }
    }

    #[test]
    fn explicit_driver_errors_keep_their_evidence() {
        use TerminationReason::*;
        assert_eq!(classify_vk(vk::Result::TIMEOUT), TimedOut);
        for (error, reason) in [
            (vk::Result::ERROR_DEVICE_LOST, DeviceLost),
            (vk::Result::ERROR_OUT_OF_HOST_MEMORY, OutOfMemory),
            (vk::Result::ERROR_OUT_OF_DEVICE_MEMORY, OutOfMemory),
            (vk::Result::ERROR_FEATURE_NOT_PRESENT, Unsupported),
            (vk::Result::ERROR_INITIALIZATION_FAILED, WorkerExit),
            (vk::Result::ERROR_MEMORY_MAP_FAILED, WorkerExit),
            (vk::Result::ERROR_UNKNOWN, WorkerExit),
        ] {
            let stop = poll_fence(
                Instant::now() + Duration::from_secs(60),
                || false,
                |_| Err(error),
            )
            .unwrap_err();
            assert_eq!(stop.reason, reason);
            assert!(!stop.retired);
        }
    }

    #[test]
    fn post_discovery_initialization_failed_stays_worker_exit() {
        assert_eq!(
            classify_vk(vk::Result::ERROR_INITIALIZATION_FAILED),
            TerminationReason::WorkerExit
        );
    }

    #[test]
    fn classify_vk_discovery_initialization_failed_matrix() {
        use TerminationReason::{Unsupported, WorkerExit};

        let cases = [
            // (NVIDIA, !nvidia_ctl) -> Unsupported regardless of render nodes
            (
                Some(GpuVendor::Nvidia),
                DeviceAccessProbe {
                    readable_render_nodes: 0,
                    inaccessible_render_nodes: 0,
                    nvidia_ctl_present: false,
                },
                Unsupported,
            ),
            (
                Some(GpuVendor::Nvidia),
                DeviceAccessProbe {
                    readable_render_nodes: 1,
                    inaccessible_render_nodes: 0,
                    nvidia_ctl_present: false,
                },
                Unsupported,
            ),
            (
                Some(GpuVendor::Nvidia),
                DeviceAccessProbe {
                    readable_render_nodes: 0,
                    inaccessible_render_nodes: 2,
                    nvidia_ctl_present: false,
                },
                Unsupported,
            ),
            // (NVIDIA, nvidia_ctl) -> WorkerExit even without DRM render nodes
            (
                Some(GpuVendor::Nvidia),
                DeviceAccessProbe {
                    readable_render_nodes: 0,
                    inaccessible_render_nodes: 0,
                    nvidia_ctl_present: true,
                },
                WorkerExit,
            ),
            (
                Some(GpuVendor::Nvidia),
                DeviceAccessProbe {
                    readable_render_nodes: 0,
                    inaccessible_render_nodes: 1,
                    nvidia_ctl_present: true,
                },
                WorkerExit,
            ),
            (
                Some(GpuVendor::Nvidia),
                DeviceAccessProbe {
                    readable_render_nodes: 1,
                    inaccessible_render_nodes: 0,
                    nvidia_ctl_present: true,
                },
                WorkerExit,
            ),
            // (AMD, readable_render == 0) -> Unsupported regardless of nvidiactl/inaccessible count
            (
                Some(GpuVendor::Amd),
                DeviceAccessProbe {
                    readable_render_nodes: 0,
                    inaccessible_render_nodes: 0,
                    nvidia_ctl_present: false,
                },
                Unsupported,
            ),
            (
                Some(GpuVendor::Amd),
                DeviceAccessProbe {
                    readable_render_nodes: 0,
                    inaccessible_render_nodes: 1,
                    nvidia_ctl_present: false,
                },
                Unsupported,
            ),
            (
                Some(GpuVendor::Amd),
                DeviceAccessProbe {
                    readable_render_nodes: 0,
                    inaccessible_render_nodes: 0,
                    nvidia_ctl_present: true,
                },
                Unsupported,
            ),
            // (AMD, readable_render > 0) -> WorkerExit
            (
                Some(GpuVendor::Amd),
                DeviceAccessProbe {
                    readable_render_nodes: 1,
                    inaccessible_render_nodes: 0,
                    nvidia_ctl_present: false,
                },
                WorkerExit,
            ),
            (
                Some(GpuVendor::Amd),
                DeviceAccessProbe {
                    readable_render_nodes: 2,
                    inaccessible_render_nodes: 1,
                    nvidia_ctl_present: true,
                },
                WorkerExit,
            ),
            // (Software, any) -> Unsupported
            (
                None,
                DeviceAccessProbe {
                    readable_render_nodes: 0,
                    inaccessible_render_nodes: 0,
                    nvidia_ctl_present: false,
                },
                Unsupported,
            ),
            (
                None,
                DeviceAccessProbe {
                    readable_render_nodes: 1,
                    inaccessible_render_nodes: 0,
                    nvidia_ctl_present: true,
                },
                Unsupported,
            ),
            (
                None,
                DeviceAccessProbe {
                    readable_render_nodes: 0,
                    inaccessible_render_nodes: 1,
                    nvidia_ctl_present: false,
                },
                Unsupported,
            ),
        ];

        for (vendor, probe, expected) in cases {
            assert_eq!(
                classify_vk_discovery(vk::Result::ERROR_INITIALIZATION_FAILED, vendor, &probe),
                expected,
                "vendor={vendor:?} probe={probe:?}",
            );
        }
    }

    #[test]
    fn classify_vk_discovery_delegates_non_init_errors_to_classify_vk() {
        let probes = [
            DeviceAccessProbe::default(),
            DeviceAccessProbe {
                readable_render_nodes: 1,
                inaccessible_render_nodes: 0,
                nvidia_ctl_present: true,
            },
            DeviceAccessProbe {
                readable_render_nodes: 0,
                inaccessible_render_nodes: 2,
                nvidia_ctl_present: false,
            },
        ];
        let errors = [
            vk::Result::TIMEOUT,
            vk::Result::ERROR_DEVICE_LOST,
            vk::Result::ERROR_OUT_OF_HOST_MEMORY,
            vk::Result::ERROR_OUT_OF_DEVICE_MEMORY,
            vk::Result::ERROR_INCOMPATIBLE_DRIVER,
            vk::Result::ERROR_FEATURE_NOT_PRESENT,
            vk::Result::ERROR_EXTENSION_NOT_PRESENT,
            vk::Result::ERROR_LAYER_NOT_PRESENT,
            vk::Result::ERROR_FORMAT_NOT_SUPPORTED,
            vk::Result::ERROR_MEMORY_MAP_FAILED,
            vk::Result::ERROR_UNKNOWN,
        ];
        for vendor in [None, Some(GpuVendor::Nvidia), Some(GpuVendor::Amd)] {
            for probe in probes {
                for error in errors {
                    assert_eq!(
                        classify_vk_discovery(error, vendor, &probe),
                        classify_vk(error),
                        "error={error:?} vendor={vendor:?} probe={probe:?}",
                    );
                }
            }
        }
    }
}
