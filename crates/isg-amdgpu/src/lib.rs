//! PCI-bound Linux AMD observations and an explicitly simulated tuning device.

mod controls;
mod simulation;

pub use controls::{clamp_tuning, validate_tuning};
pub use simulation::{SimAmd, SimAmdFault};

#[cfg(any(target_os = "linux", test))]
mod overdrive;
#[cfg(any(target_os = "linux", test))]
mod sensors;
#[cfg(target_os = "linux")]
mod sysfs;
#[cfg(target_os = "linux")]
pub use sysfs::AmdObserver;

#[cfg(not(target_os = "linux"))]
mod platform {
    use isg_protocol::{
        AmdTuningRead, AmdTuningState, GpuBinding, GpuObservation, IsgError, IsgResult,
    };
    use std::path::Path;

    #[derive(Default)]
    pub struct AmdObserver;

    impl AmdObserver {
        pub fn new() -> Self {
            Self
        }

        pub fn with_root(_root: impl AsRef<Path>) -> Self {
            Self
        }

        pub fn enumerate(&mut self) -> IsgResult<Vec<GpuBinding>> {
            Ok(Vec::new())
        }

        pub fn verify_binding(&mut self, _binding: &GpuBinding) -> IsgResult<()> {
            Err(IsgError::unsupported("amdgpu sysfs is available on Linux"))
        }

        pub fn read_tuning(&mut self, _request: &AmdTuningRead) -> IsgResult<AmdTuningState> {
            Err(IsgError::unsupported("amdgpu sysfs is available on Linux"))
        }

        pub fn observe(
            &mut self,
            _binding: &GpuBinding,
            _bus_epoch: u64,
            _now_ns: u64,
        ) -> IsgResult<GpuObservation> {
            Err(IsgError::unsupported("amdgpu sysfs is available on Linux"))
        }
    }
}

#[cfg(not(target_os = "linux"))]
pub use platform::AmdObserver;
