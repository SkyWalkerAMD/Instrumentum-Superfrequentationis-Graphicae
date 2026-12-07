#![cfg(target_os = "linux")]

use isg_nvml_loader::{check_status, Nvml, NvmlReturn};
use isg_protocol::ErrorKind;
use std::{env, ffi::c_uint, fs, process::Command, sync::Barrier, thread};

const CORE: &[&str] = &["nvmlInit_v2", "nvmlShutdown", "nvmlDeviceGetCount_v2"];
const OFFSETS: &[&str] = &[
    "nvmlDeviceGetClockOffsets",
    "nvmlDeviceSetClockOffsets",
    "nvmlDeviceGetGpcClkVfOffset",
    "nvmlDeviceGetGpcClkMinMaxVfOffset",
    "nvmlDeviceSetGpcClkVfOffset",
    "nvmlDeviceGetMemClkVfOffset",
    "nvmlDeviceGetMemClkMinMaxVfOffset",
    "nvmlDeviceSetMemClkVfOffset",
];

// Each fresh process gets its own dynamic linker search path before startup. The
// crate under test goes through its normal fixed-SONAME entry point every time.
fn with_driver(test: &str, exports: Option<&[&str]>, inspect: impl FnOnce()) {
    const CHILD: &str = "ISG_NVML_LOADER_TEST_CHILD";
    if env::var(CHILD).as_deref() == Ok(test) {
        inspect();
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let library = dir.path().join("libnvidia-ml.so.1");
    fs::write(dir.path().join("calls"), []).unwrap();
    if let Some(exports) = exports {
        let map = format!("{{ global: {}; local: *; }};", exports.join("; "));
        fs::write(dir.path().join("exports.map"), map).unwrap();
        fs::write(dir.path().join("nvml.c"), include_bytes!("fixtures/nvml.c")).unwrap();
        let cc = Command::new("cc")
            .current_dir(dir.path())
            .args([
                "-std=c11",
                "-shared",
                "-fPIC",
                "-Wl,--version-script=exports.map",
                "nvml.c",
            ])
            .arg("-o")
            .arg(&library)
            .output()
            .expect("a C compiler is required for the runtime loader tests");
        assert!(
            cc.status.success(),
            "{}",
            String::from_utf8_lossy(&cc.stderr)
        );
    } else {
        fs::write(&library, b"invalid ELF").unwrap();
    }

    let child = Command::new(env::current_exe().unwrap())
        .current_dir(dir.path())
        .args(["--exact", test, "--nocapture"])
        .env("LD_LIBRARY_PATH", dir.path())
        .env(CHILD, test)
        .output()
        .unwrap();
    assert!(child.status.success(), "{child:?}");
}

fn check_exports(expected: &[&str]) {
    let nvml = Nvml::open().unwrap();
    for &symbol in OFFSETS {
        assert_eq!(
            nvml.has(symbol.as_bytes()),
            expected.contains(&symbol),
            "{symbol}"
        );
    }
}

#[test]
fn modern_clock_offsets() {
    let modern = &OFFSETS[..2];
    with_driver(
        "modern_clock_offsets",
        Some(&[CORE, modern].concat()),
        || {
            check_exports(modern);
        },
    );
}

#[test]
fn legacy_vf_offsets() {
    let legacy = &OFFSETS[2..];
    with_driver("legacy_vf_offsets", Some(&[CORE, legacy].concat()), || {
        check_exports(legacy);
    });
}

#[test]
fn mixed_exports_are_independent() {
    let partial: &[&str] = &[
        "nvmlDeviceGetClockOffsets",
        "nvmlDeviceGetGpcClkVfOffset",
        "nvmlDeviceGetGpcClkMinMaxVfOffset",
        "nvmlDeviceSetMemClkVfOffset",
    ];
    with_driver(
        "mixed_exports_are_independent",
        Some(&[CORE, partial].concat()),
        || {
            check_exports(partial);
        },
    );
}

type CountFn = unsafe extern "C" fn(*mut c_uint) -> NvmlReturn;

fn device_count(nvml: &Nvml) -> u32 {
    let count = unsafe { nvml.symbol::<CountFn>(b"nvmlDeviceGetCount_v2\0") }.unwrap();
    let mut devices = 0;
    check_status("nvmlDeviceGetCount_v2", unsafe { count(&mut devices) }).unwrap();
    devices
}

#[test]
fn typed_symbol_and_name_validation() {
    with_driver("typed_symbol_and_name_validation", Some(CORE), || {
        let nvml = Nvml::open().unwrap();
        assert_eq!(device_count(&nvml), 2);
        assert!(nvml.has(b"nvmlDeviceGetCount_v2"));
        assert!(nvml.has(b"nvmlDeviceGetCount_v2\0"));
        for name in [
            &b""[..],
            b"\0",
            b"nvmlDeviceGetCount_v2\0extra",
            b"nvmlInit_v2\0\0",
        ] {
            assert!(!nvml.has(name));
            let error = unsafe { nvml.symbol::<CountFn>(name) }.unwrap_err();
            assert_eq!(error.kind, ErrorKind::Invalid);
        }
        let error = unsafe { nvml.symbol::<CountFn>(b"nvmlDeviceGetCount") }.unwrap_err();
        assert_eq!(error.kind, ErrorKind::Unsupported);
        assert!(error.message.contains("nvmlDeviceGetCount"));
    });
}

#[test]
fn concurrent_sessions_balance_references() {
    with_driver("concurrent_sessions_balance_references", Some(CORE), || {
        const WORKERS: usize = 4;
        let anchor = Nvml::open().unwrap();
        let barrier = Barrier::new(WORKERS);
        thread::scope(|scope| {
            for _ in 0..WORKERS {
                scope.spawn(|| {
                    let session = Nvml::open();
                    barrier.wait();
                    assert_eq!(device_count(&session.unwrap()), 2);
                });
            }
        });
        let log = fs::read("calls").unwrap();
        assert_eq!(log, [vec![b'I'; WORKERS + 1], vec![b'S'; WORKERS]].concat());
        assert_eq!(device_count(&anchor), 2);
        anchor.close().unwrap();
        assert_eq!(fs::read("calls").unwrap(), [log.as_slice(), b"S"].concat());
    });
}

#[test]
fn missing_shutdown_prevents_initialization() {
    with_driver(
        "missing_shutdown_prevents_initialization",
        Some(&["nvmlInit_v2"]),
        || {
            let error = Nvml::open().unwrap_err();
            assert_eq!(error.kind, ErrorKind::Unsupported);
            assert!(error.message.contains("nvmlShutdown"));
            assert!(fs::read("calls").unwrap().is_empty());
        },
    );
}

#[test]
fn missing_init_acquires_no_reference() {
    with_driver(
        "missing_init_acquires_no_reference",
        Some(&["nvmlShutdown"]),
        || {
            let error = Nvml::open().unwrap_err();
            assert_eq!(error.kind, ErrorKind::Unsupported);
            assert!(error.message.contains("nvmlInit_v2"));
            assert!(fs::read("calls").unwrap().is_empty());
        },
    );
}

#[test]
fn init_failure_allows_retry() {
    with_driver("init_failure_allows_retry", Some(CORE), || {
        fs::write("init-status", "18").unwrap();
        let error = Nvml::open().unwrap_err();
        assert_eq!(error.kind, ErrorKind::Unavailable);
        assert!(error
            .message
            .contains("NVML_ERROR_LIB_RM_VERSION_MISMATCH (18)"));
        fs::write("init-status", "0").unwrap();
        drop(Nvml::open().unwrap());
        assert_eq!(fs::read("calls").unwrap(), b"IIS");
    });
}

#[test]
fn close_reports_driver_error_once() {
    with_driver("close_reports_driver_error_once", Some(CORE), || {
        let nvml = Nvml::open().unwrap();
        fs::write("shutdown-status", "999").unwrap();
        let error = nvml.close().unwrap_err();
        assert_eq!(error.kind, ErrorKind::Internal);
        assert!(error
            .message
            .contains("nvmlShutdown: NVML_ERROR_UNKNOWN (999)"));
        assert_eq!(fs::read("calls").unwrap(), b"IS");
    });
}

#[test]
fn unusable_library_is_unavailable() {
    with_driver("unusable_library_is_unavailable", None, || {
        let error = Nvml::open().unwrap_err();
        assert_eq!(error.kind, ErrorKind::Unavailable);
        assert!(error.message.contains("dlopen libnvidia-ml.so.1"));
    });
}
