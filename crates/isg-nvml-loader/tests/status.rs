use isg_nvml_loader::check_status;
use isg_protocol::ErrorKind;

#[test]
fn native_status_preserves_cause_and_code() {
    assert!(check_status("query", 0).is_ok());
    for (code, kind, name) in [
        (2, ErrorKind::Invalid, "NVML_ERROR_INVALID_ARGUMENT"),
        (3, ErrorKind::Unsupported, "NVML_ERROR_NOT_SUPPORTED"),
        (4, ErrorKind::Permission, "NVML_ERROR_NO_PERMISSION"),
        (9, ErrorKind::Unavailable, "NVML_ERROR_DRIVER_NOT_LOADED"),
        (10, ErrorKind::Timeout, "NVML_ERROR_TIMEOUT"),
        (13, ErrorKind::Unsupported, "NVML_ERROR_FUNCTION_NOT_FOUND"),
        (15, ErrorKind::DeviceLost, "NVML_ERROR_GPU_IS_LOST"),
        (
            18,
            ErrorKind::Unavailable,
            "NVML_ERROR_LIB_RM_VERSION_MISMATCH",
        ),
        (19, ErrorKind::Conflict, "NVML_ERROR_IN_USE"),
        (21, ErrorKind::Unavailable, "NVML_ERROR_NO_DATA"),
        (999, ErrorKind::Internal, "NVML_ERROR_UNKNOWN"),
        (4000000000, ErrorKind::Internal, "unrecognized NVML status"),
    ] {
        let error = check_status("query", code).unwrap_err();
        assert_eq!(error.kind, kind);
        assert_eq!(error.message, format!("query: {name} ({code})"));
    }
}
