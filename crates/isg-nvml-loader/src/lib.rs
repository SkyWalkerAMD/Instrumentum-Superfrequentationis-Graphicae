//! Linux runtime loading of NVIDIA's Management Library.
//!
//! Each successful open owns one library handle and one NVML initialization
//! reference. NVIDIA's [initialization contract](https://docs.nvidia.com/deploy/nvml-api/620/api/group__nvmlInitializationAndCleanup.html)
//! permits concurrent users and releases shared NVML state after the last shutdown.

#![forbid(unsafe_op_in_unsafe_fn)]

use isg_protocol::{ErrorKind, IsgError, IsgResult};
use libloading::{Library, Symbol};
use std::ffi::{c_uint, c_void};

/// Linux C ABI representation of `nvmlReturn_t`. Unknown future values are valid.
pub type NvmlReturn = c_uint;
type LifecycleFn = unsafe extern "C" fn() -> NvmlReturn;

/// An initialized NVML session. Borrowed symbols are valid for the session's lifetime.
#[derive(Debug)]
pub struct Nvml {
    library: Library,
    shutdown: Option<LifecycleFn>,
}

impl Nvml {
    /// Opens the system driver SONAME and calls `nvmlInit_v2` exactly once.
    /// A load failure is `Unavailable`; a missing lifecycle export is `Unsupported`.
    #[cfg(target_os = "linux")]
    pub fn open() -> IsgResult<Self> {
        use libloading::os::unix::{Library as UnixLibrary, RTLD_LOCAL, RTLD_NOW};
        const SONAME: &str = "libnvidia-ml.so.1";

        // SAFETY: the system library search path must contain trusted driver libraries.
        let library = unsafe { UnixLibrary::open(Some(SONAME), RTLD_LOCAL | RTLD_NOW) }
            .map(Library::from)
            .map_err(|e| IsgError::new(ErrorKind::Unavailable, format!("dlopen {SONAME}: {e}")))?;

        // SAFETY: both published functions take no arguments and return nvmlReturn_t.
        // Resolve shutdown first so every successful initialization can be balanced.
        let shutdown = unsafe { *resolve::<LifecycleFn>(&library, b"nvmlShutdown\0")? };
        let init = unsafe { *resolve::<LifecycleFn>(&library, b"nvmlInit_v2\0")? };
        check_status("nvmlInit_v2", unsafe { init() })?;
        Ok(Self {
            library,
            shutdown: Some(shutdown),
        })
    }

    #[cfg(not(target_os = "linux"))]
    pub fn open() -> IsgResult<Self> {
        Err(IsgError::new(ErrorKind::Unavailable, "NVML requires Linux"))
    }

    /// Looks up an export. Names may have one trailing NUL. A missing export is `Unsupported`.
    ///
    /// # Safety
    /// `T` must match the symbol's public C ABI, including pointer types, struct
    /// layouts and calling convention. A copied function pointer or device handle
    /// must never be used after its owning session closes. Callers must preserve
    /// the session's initialization reference when using lifecycle functions.
    pub unsafe fn symbol<T>(&self, name: &[u8]) -> IsgResult<Symbol<'_, T>> {
        // SAFETY: the caller supplies the type and observes the library lifetime.
        unsafe { resolve(&self.library, name) }
    }

    /// Returns whether the library exports this symbol. A device may still reject a call.
    pub fn has(&self, name: &[u8]) -> bool {
        // SAFETY: dlsym yields an opaque address. We neither call nor dereference it.
        unsafe { resolve::<*const c_void>(&self.library, name) }
            .is_ok_and(|symbol| !(*symbol).is_null())
    }

    /// Closes the session and reports the driver's shutdown status. Dropping an
    /// open session performs the same single release.
    pub fn close(mut self) -> IsgResult<()> {
        self.release()
    }

    fn release(&mut self) -> IsgResult<()> {
        if let Some(shutdown) = self.shutdown.take() {
            // SAFETY: the library field is still alive; this consumes our one reference.
            check_status("nvmlShutdown", unsafe { shutdown() })?;
        }
        Ok(())
    }
}

impl Drop for Nvml {
    fn drop(&mut self) {
        let _ = self.release();
    }
}

unsafe fn resolve<'lib, T>(library: &'lib Library, name: &[u8]) -> IsgResult<Symbol<'lib, T>> {
    let bare = name.strip_suffix(b"\0").unwrap_or(name);
    if bare.is_empty() || bare.contains(&0) {
        return Err(IsgError::invalid("expected a single nonempty symbol name"));
    }
    // SAFETY: the caller supplies the ABI type; the returned Symbol borrows the Library.
    unsafe { library.get(name) }
        .map_err(|e| IsgError::unsupported(format!("dlsym {}: {e}", String::from_utf8_lossy(bare))))
}

/// Converts a native result to an ISG error, retaining its operation, name and
/// numeric value. Values follow NVIDIA's public [`nvmlReturn_t`](https://github.com/NVIDIA/nvidia-settings/blob/620.85.02/src/nvml.h).
pub fn check_status(operation: &str, status: NvmlReturn) -> IsgResult<()> {
    use ErrorKind::*;
    let (kind, name) = match status {
        0 => return Ok(()),
        1 => (Unavailable, "NVML_ERROR_UNINITIALIZED"),
        2 => (Invalid, "NVML_ERROR_INVALID_ARGUMENT"),
        3 => (Unsupported, "NVML_ERROR_NOT_SUPPORTED"),
        4 => (Permission, "NVML_ERROR_NO_PERMISSION"),
        5 => (Conflict, "NVML_ERROR_ALREADY_INITIALIZED"),
        6 => (Unavailable, "NVML_ERROR_NOT_FOUND"),
        7 => (Invalid, "NVML_ERROR_INSUFFICIENT_SIZE"),
        8 => (Unavailable, "NVML_ERROR_INSUFFICIENT_POWER"),
        9 => (Unavailable, "NVML_ERROR_DRIVER_NOT_LOADED"),
        10 => (Timeout, "NVML_ERROR_TIMEOUT"),
        11 => (Io, "NVML_ERROR_IRQ_ISSUE"),
        12 => (Unavailable, "NVML_ERROR_LIBRARY_NOT_FOUND"),
        13 => (Unsupported, "NVML_ERROR_FUNCTION_NOT_FOUND"),
        14 => (Io, "NVML_ERROR_CORRUPTED_INFOROM"),
        15 => (DeviceLost, "NVML_ERROR_GPU_IS_LOST"),
        16 => (Unavailable, "NVML_ERROR_RESET_REQUIRED"),
        17 => (Io, "NVML_ERROR_OPERATING_SYSTEM"),
        18 => (Unavailable, "NVML_ERROR_LIB_RM_VERSION_MISMATCH"),
        19 => (Conflict, "NVML_ERROR_IN_USE"),
        20 => (Unavailable, "NVML_ERROR_MEMORY"),
        21 => (Unavailable, "NVML_ERROR_NO_DATA"),
        22 => (Unsupported, "NVML_ERROR_VGPU_ECC_NOT_SUPPORTED"),
        23 => (Unavailable, "NVML_ERROR_INSUFFICIENT_RESOURCES"),
        24 => (Unsupported, "NVML_ERROR_FREQ_NOT_SUPPORTED"),
        25 => (Unsupported, "NVML_ERROR_ARGUMENT_VERSION_MISMATCH"),
        26 => (Unsupported, "NVML_ERROR_DEPRECATED"),
        27 => (Unavailable, "NVML_ERROR_NOT_READY"),
        28 => (Unavailable, "NVML_ERROR_GPU_NOT_FOUND"),
        29 => (Conflict, "NVML_ERROR_INVALID_STATE"),
        30 => (Unsupported, "NVML_ERROR_RESET_TYPE_NOT_SUPPORTED"),
        999 => (Internal, "NVML_ERROR_UNKNOWN"),
        _ => (Internal, "unrecognized NVML status"),
    };
    Err(IsgError::new(
        kind,
        format!("{operation}: {name} ({status})"),
    ))
}
