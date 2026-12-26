//! Read the connector state exported below a bound PCI device in Linux sysfs.
use isg_protocol::{
    GpuBinding, GpuObservation, GpuVendor, Reading, SampleStatus, StreamKey, TimeBasis,
};
use std::ffi::{CString, OsStr};
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read};
use std::os::fd::{AsRawFd, FromRawFd};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

pub(crate) const PROVIDER: &str = "drm-sysfs";
const MAX_CONNECTORS: usize = 128;
const SMALL_ATTR_LIMIT: u64 = 64;
const MODES_ATTR_LIMIT: u64 = 4096;
const EDID_BLOCK_BYTES: usize = 128;
const EDID_MAX_BYTES: u64 = 512;
const MAX_MODE_LINE_LEN: usize = 64;
const EDID_HEADER: [u8; 8] = [0x00, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0x00];
const TTL_NS: u64 = 1_000_000_000;

static NEXT_SAMPLE_SEQ: AtomicU64 = AtomicU64::new(1);

fn next_sample_seq() -> u64 {
    NEXT_SAMPLE_SEQ.fetch_add(1, Ordering::Relaxed)
}

fn invalid() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, "unrecognised DRM sysfs data")
}

fn pinned(file: &File) -> PathBuf {
    PathBuf::from(format!("/proc/self/fd/{}", file.as_raw_fd()))
}

struct Dir(File);

impl Dir {
    fn open(path: &Path) -> io::Result<Self> {
        OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC)
            .open(path)
            .map(Self)
    }

    fn open_child(&self, name: &OsStr, flags: i32) -> io::Result<File> {
        if !matches!(
            Path::new(name).components().next(),
            Some(Component::Normal(n)) if n == name
        ) {
            return Err(invalid());
        }
        let name = CString::new(name.as_bytes()).map_err(|_| invalid())?;
        // The borrowed directory descriptor and C string outlive openat. No mode argument is needed.
        let fd = unsafe {
            libc::openat(
                self.0.as_raw_fd(),
                name.as_ptr(),
                flags | libc::O_NOFOLLOW | libc::O_CLOEXEC,
            )
        };
        if fd < 0 {
            return Err(io::Error::last_os_error());
        }
        // openat returned a new descriptor owned solely by this File.
        Ok(unsafe { File::from_raw_fd(fd) })
    }

    fn child(&self, name: &OsStr) -> io::Result<Self> {
        self.open_child(name, libc::O_PATH | libc::O_DIRECTORY)
            .map(Self)
    }

    fn entries(&self) -> io::Result<fs::ReadDir> {
        fs::read_dir(pinned(&self.0))
    }

    fn bytes(&self, name: &str, limit: u64) -> io::Result<Vec<u8>> {
        // Pin first with O_PATH|O_NOFOLLOW so neither a symlink nor a FIFO/device is opened for I/O.
        let node = self.open_child(OsStr::new(name), libc::O_PATH)?;
        if !node.metadata()?.is_file() {
            return Err(invalid());
        }
        let file = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NONBLOCK | libc::O_CLOEXEC)
            .open(pinned(&node))?;
        let mut bytes = Vec::new();
        file.take(limit + 1).read_to_end(&mut bytes)?;
        if bytes.len() as u64 > limit {
            return Err(invalid());
        }
        Ok(bytes)
    }

    fn text(&self, name: &str, limit: u64) -> io::Result<String> {
        let raw = self.bytes(name, limit)?;
        let value = String::from_utf8(raw).map_err(|_| invalid())?;
        Ok(value.trim().to_owned())
    }
}

fn pci_hex(value: &str) -> Option<u32> {
    let hex = value
        .strip_prefix("0x")
        .or_else(|| value.strip_prefix("0X"))?;
    if hex.is_empty() || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    u32::from_str_radix(hex, 16).ok()
}

fn status(err: io::Error) -> SampleStatus {
    match err.kind() {
        io::ErrorKind::NotFound | io::ErrorKind::Unsupported => SampleStatus::Unsupported,
        io::ErrorKind::PermissionDenied => SampleStatus::PermissionDenied,
        _ => SampleStatus::Unavailable,
    }
}

fn flag(dir: &Dir, attr: &str, on: &str, off: &str) -> Result<f64, SampleStatus> {
    match dir.text(attr, SMALL_ATTR_LIMIT).map_err(status)?.as_str() {
        value if value == on => Ok(1.0),
        value if value == off => Ok(0.0),
        _ => Err(SampleStatus::Unavailable),
    }
}

/// Linux DRM UAPI DPMS power states (`DRM_MODE_DPMS_*`: On=0, Standby=1, Suspend=2, Off=3).
fn dpms(dir: &Dir) -> Result<f64, SampleStatus> {
    match dir.text("dpms", SMALL_ATTR_LIMIT).map_err(status)?.as_str() {
        "On" => Ok(0.0),
        "Standby" => Ok(1.0),
        "Suspend" => Ok(2.0),
        "Off" => Ok(3.0),
        _ => Err(SampleStatus::Unavailable),
    }
}

fn modes_count(dir: &Dir) -> Result<f64, SampleStatus> {
    let raw = dir.bytes("modes", MODES_ATTR_LIMIT).map_err(status)?;
    let text = String::from_utf8(raw).map_err(|_| SampleStatus::Unavailable)?;
    let mut count = 0u32;
    for line in text.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        if trimmed.len() > MAX_MODE_LINE_LEN || !trimmed.bytes().all(|b| (0x20..=0x7e).contains(&b))
        {
            return Err(SampleStatus::Unavailable);
        }
        count = count.saturating_add(1);
    }
    Ok(f64::from(count))
}

/// Validate bounded raw EDID presence and per-128B block checksums without inferring compositor timing.
fn edid_present(dir: &Dir) -> Result<f64, SampleStatus> {
    let bytes = dir.bytes("edid", EDID_MAX_BYTES).map_err(status)?;
    if bytes.is_empty() {
        return Ok(0.0);
    }
    if bytes.len() < EDID_BLOCK_BYTES
        || !bytes.len().is_multiple_of(EDID_BLOCK_BYTES)
        || bytes[..EDID_HEADER.len()] != EDID_HEADER
    {
        return Err(SampleStatus::Unavailable);
    }
    let (blocks, remainder) = bytes.as_chunks::<EDID_BLOCK_BYTES>();
    if !remainder.is_empty() {
        return Err(SampleStatus::Unavailable);
    }
    let checksums_ok = blocks
        .iter()
        .all(|block| block.iter().fold(0u8, |sum, &b| sum.wrapping_add(b)) == 0);
    if !checksums_ok {
        return Err(SampleStatus::Unavailable);
    }
    Ok(1.0)
}

struct Connector {
    name: String,
    connected: Result<f64, SampleStatus>,
    enabled: Result<f64, SampleStatus>,
    dpms: Result<f64, SampleStatus>,
    modes_count: Result<f64, SampleStatus>,
    edid_present: Result<f64, SampleStatus>,
}

fn connectors(sys: &Path, binding: &GpuBinding) -> io::Result<Vec<Connector>> {
    connectors_with_hook(sys, binding, || {})
}

fn connectors_with_hook<F: FnOnce()>(
    sys: &Path,
    binding: &GpuBinding,
    after_scan: F,
) -> io::Result<Vec<Connector>> {
    let root = fs::canonicalize(sys)?;
    let pci_dir = root.join("bus/pci/devices");
    let devices_dir = root.join("devices");
    if fs::canonicalize(&pci_dir)? != pci_dir || fs::canonicalize(&devices_dir)? != devices_dir {
        return Err(invalid());
    }
    let bdf = binding.bdf.as_str();
    let pci = pci_dir.join(bdf);
    let real = fs::canonicalize(&pci)?;
    let relative = real.strip_prefix(&devices_dir).map_err(|_| invalid())?;
    if real.file_name() != Some(OsStr::new(bdf)) {
        return Err(invalid());
    }
    let mut device = Dir::open(&devices_dir)?;
    for component in relative.components() {
        device = device.child(component.as_os_str())?;
    }
    let expected_vendor = match binding.vendor {
        GpuVendor::Amd => 0x1002,
        GpuVendor::Nvidia => 0x10de,
    };
    if pci_hex(&device.text("vendor", SMALL_ATTR_LIMIT)?) != Some(expected_vendor) {
        return Err(invalid());
    }
    let drm = device.child(OsStr::new("drm"))?;
    let mut found = Vec::new();
    for card in drm.entries()? {
        let card = card?;
        let card_name = card.file_name();
        let Some(name) = card_name.to_str() else {
            continue;
        };
        if !name
            .strip_prefix("card")
            .is_some_and(|i| !i.is_empty() && i.bytes().all(|b| b.is_ascii_digit()))
        {
            continue;
        }
        let card_type = card.file_type()?;
        if !card_type.is_dir() && !card_type.is_symlink() {
            continue;
        }
        let card_dir = drm.child(&card_name)?;
        let prefix = format!("{name}-");
        for entry in card_dir.entries()? {
            let entry = entry?;
            let entry_name = entry.file_name();
            let Some(name) = entry_name.to_str() else {
                continue;
            };
            let Some(output) = name.strip_prefix(&prefix) else {
                continue;
            };
            if output.is_empty()
                || name.len() > 80
                || !output
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'-')
            {
                continue;
            }
            let entry_type = entry.file_type()?;
            if !entry_type.is_dir() && !entry_type.is_symlink() {
                continue;
            }
            if found.len() == MAX_CONNECTORS {
                return Err(invalid());
            }
            let connector = card_dir.child(&entry_name)?;
            found.push(Connector {
                name: name.to_owned(),
                connected: flag(&connector, "status", "connected", "disconnected"),
                enabled: flag(&connector, "enabled", "enabled", "disabled"),
                dpms: dpms(&connector),
                modes_count: modes_count(&connector),
                edid_present: edid_present(&connector),
            });
        }
    }
    after_scan();
    let before = device.0.metadata()?;
    let after_real = fs::canonicalize(&pci)?;
    let after = fs::metadata(&after_real)?;
    if after_real != real || (before.dev(), before.ino()) != (after.dev(), after.ino()) {
        return Err(invalid());
    }
    found.sort_by(|a, b| a.name.cmp(&b.name));
    Ok(found)
}

fn push_readings(
    observation: &mut GpuObservation,
    epoch: u64,
    now: u64,
    result: Result<Vec<Connector>, SampleStatus>,
) {
    let binding = &observation.binding;
    let seq = next_sample_seq();
    let mut add = |channel: &str, metric: &str, unit: &str, value: Result<f64, SampleStatus>| {
        observation.readings.push(Reading {
            key: StreamKey {
                provider: PROVIDER.into(),
                device_id: binding.bdf.to_string(),
                channel_id: channel.into(),
                metric: metric.into(),
                unit: unit.into(),
            },
            bus_epoch: epoch,
            provider_epoch: binding.generation.to_string(),
            sample_seq: value.is_ok().then_some(seq),
            collected_at_mono_ns: value.is_ok().then_some(now),
            time_basis: TimeBasis::DirectRead,
            status: value.as_ref().err().copied().unwrap_or(SampleStatus::Ok),
            value: value.ok(),
            ttl_ns: TTL_NS,
        });
    };
    add(
        "drm",
        "connector_count",
        "count",
        result.as_ref().map(|v| v.len() as f64).map_err(|e| *e),
    );
    if let Ok(outputs) = result {
        for output in outputs {
            add(
                &output.name,
                "connector_connected",
                "bool",
                output.connected,
            );
            add(&output.name, "connector_enabled", "bool", output.enabled);
            add(&output.name, "connector_dpms", "code", output.dpms);
            add(
                &output.name,
                "connector_modes_count",
                "count",
                output.modes_count,
            );
            add(
                &output.name,
                "connector_edid_present",
                "bool",
                output.edid_present,
            );
        }
    }
}

pub(crate) fn append_at(observation: &mut GpuObservation, sys: &Path, epoch: u64, now: u64) {
    let result = connectors(sys, &observation.binding).map_err(status);
    push_readings(observation, epoch, now, result);
}

pub(crate) fn append(observation: &mut GpuObservation, epoch: u64, now: u64) {
    append_at(observation, Path::new("/sys"), epoch, now);
}

/// Deterministic read-only simulated connector readings matching physical `drm-sysfs` schema.
pub(crate) fn append_simulated(observation: &mut GpuObservation, epoch: u64, now: u64) {
    let connector = Connector {
        name: "card0-DP-1".into(),
        connected: Ok(1.0),
        enabled: Ok(1.0),
        dpms: Ok(0.0),
        modes_count: Ok(4.0),
        edid_present: Ok(1.0),
    };
    push_readings(observation, epoch, now, Ok(vec![connector]));
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs::Permissions;
    use std::os::unix::fs::{symlink, PermissionsExt};

    fn make_edid_block(seed: u8, with_header: bool) -> [u8; 128] {
        let mut block = [0u8; 128];
        if with_header {
            block[..8].copy_from_slice(&EDID_HEADER);
        } else {
            block[0] = 0x02;
            block[1] = 0x03;
        }
        block[10] = seed;
        let sum = block[..127].iter().fold(0u8, |acc, &b| acc.wrapping_add(b));
        block[127] = 0u8.wrapping_sub(sum);
        block
    }

    fn setup_gpu(sys: &Path, bdf: &str, vendor: &str) -> PathBuf {
        fs::create_dir_all(sys.join("bus/pci/devices")).unwrap();
        let device = sys.join("devices").join(bdf);
        fs::create_dir_all(&device).unwrap();
        fs::write(device.join("vendor"), format!("{vendor}\n")).unwrap();
        symlink(&device, sys.join("bus/pci/devices").join(bdf)).unwrap();
        device
    }

    fn observation(bdf: &str, vendor: GpuVendor) -> GpuObservation {
        GpuObservation {
            binding: GpuBinding {
                bdf: bdf.parse().unwrap(),
                vendor,
                uuid: None,
                generation: 3,
            },
            provider: match vendor {
                GpuVendor::Amd => "amdgpu-sysfs",
                GpuVendor::Nvidia => "nvml",
            }
            .into(),
            readings: Vec::new(),
        }
    }

    fn find<'a>(obs: &'a GpuObservation, channel: &str, metric: &str) -> &'a Reading {
        obs.readings
            .iter()
            .find(|r| r.key.channel_id == channel && r.key.metric == metric)
            .unwrap_or_else(|| panic!("missing reading {channel}/{metric}"))
    }

    #[test]
    fn connector_samples_follow_one_gpu_and_distinguish_unknown_from_off() {
        let root = tempfile::tempdir().unwrap();
        let sys = root.path();
        for (bdf, card, flags) in [
            ("0000:42:00.0", "card2", ("connected", "disabled")),
            ("0000:43:00.0", "card7", ("unknown", "enabled")),
        ] {
            let device = setup_gpu(sys, bdf, "0x1002");
            let output = device.join("drm").join(card).join(format!("{card}-DP-1"));
            fs::create_dir_all(&output).unwrap();
            fs::write(output.join("status"), flags.0).unwrap();
            fs::write(output.join("enabled"), flags.1).unwrap();
        }
        let mut gpu = observation("0000:42:00.0", GpuVendor::Amd);
        append_at(&mut gpu, sys, 6, 20);
        gpu.validate().unwrap();
        assert_eq!(find(&gpu, "drm", "connector_count").value, Some(1.0));
        assert_eq!(
            find(&gpu, "card2-DP-1", "connector_connected").value,
            Some(1.0)
        );
        assert_eq!(
            find(&gpu, "card2-DP-1", "connector_enabled").value,
            Some(0.0)
        );
        for missing in [
            "connector_dpms",
            "connector_modes_count",
            "connector_edid_present",
        ] {
            let r = find(&gpu, "card2-DP-1", missing);
            assert_eq!(r.status, SampleStatus::Unsupported, "{missing}");
            assert_eq!(r.value, None);
            assert_eq!(r.sample_seq, None);
        }
        let seq1 = find(&gpu, "drm", "connector_count").sample_seq.unwrap();
        assert_eq!(
            find(&gpu, "card2-DP-1", "connector_connected").sample_seq,
            Some(seq1)
        );

        gpu.binding.bdf = "0000:43:00.0".parse().unwrap();
        gpu.readings.clear();
        append_at(&mut gpu, sys, 6, 22);
        let seq2 = find(&gpu, "drm", "connector_count").sample_seq.unwrap();
        assert!(seq2 > seq1);
        let unknown_status = find(&gpu, "card7-DP-1", "connector_connected");
        assert_eq!(unknown_status.status, SampleStatus::Unavailable);
        assert_eq!(unknown_status.value, None);
        assert_eq!(unknown_status.sample_seq, None);
        assert_eq!(
            find(&gpu, "card7-DP-1", "connector_enabled").value,
            Some(1.0)
        );

        gpu.binding.vendor = GpuVendor::Nvidia;
        gpu.readings.clear();
        append_at(&mut gpu, sys, 6, 23);
        assert_eq!(gpu.readings.len(), 1);
        assert_eq!(gpu.readings[0].status, SampleStatus::Unavailable);
        assert_eq!(gpu.readings[0].sample_seq, None);
    }

    #[test]
    fn multi_monitor_sort_disconnected_missing_enabled_dpms_modes_and_edid() {
        let root = tempfile::tempdir().unwrap();
        let sys = root.path();
        let device = setup_gpu(sys, "0000:10:00.0", "0x1002");
        let card0 = device.join("drm/card0");
        let dp1 = card0.join("card0-DP-1");
        let dp2 = card0.join("card0-DP-2");
        let hdmi = card0.join("card0-HDMI-A-1");
        for dir in [&dp1, &dp2, &hdmi] {
            fs::create_dir_all(dir).unwrap();
        }

        // DP-1: connected, enabled, DPMS On, 3 modes, valid 256B (2-block) EDID.
        fs::write(dp1.join("status"), "connected\n").unwrap();
        fs::write(dp1.join("enabled"), "enabled\n").unwrap();
        fs::write(dp1.join("dpms"), "On\n").unwrap();
        fs::write(dp1.join("modes"), "3840x2160\n2560x1440\n1920x1080\n").unwrap();
        let mut edid256 = Vec::with_capacity(256);
        edid256.extend_from_slice(&make_edid_block(1, true));
        edid256.extend_from_slice(&make_edid_block(2, false));
        fs::write(dp1.join("edid"), &edid256).unwrap();

        // DP-2: disconnected (Ok(0.0)), missing `enabled` (Unsupported), Standby, empty modes/edid.
        fs::write(dp2.join("status"), "disconnected\n").unwrap();
        fs::write(dp2.join("dpms"), "Standby\n").unwrap();
        fs::write(dp2.join("modes"), "").unwrap();
        fs::write(dp2.join("edid"), b"").unwrap();

        // HDMI-A-1: connected, disabled, Suspend, invalid control char in modes, bad EDID checksum.
        fs::write(hdmi.join("status"), "connected\n").unwrap();
        fs::write(hdmi.join("enabled"), "disabled\n").unwrap();
        fs::write(hdmi.join("dpms"), "Suspend\n").unwrap();
        fs::write(hdmi.join("modes"), "1920x1080\x07\n").unwrap();
        let mut bad_edid = make_edid_block(3, true);
        bad_edid[127] = bad_edid[127].wrapping_add(1);
        fs::write(hdmi.join("edid"), bad_edid).unwrap();

        let mut gpu = observation("0000:10:00.0", GpuVendor::Amd);
        append_at(&mut gpu, sys, 1, 100);
        gpu.validate().unwrap();
        assert_eq!(find(&gpu, "drm", "connector_count").value, Some(3.0));

        let order: Vec<&str> = gpu
            .readings
            .iter()
            .filter(|r| r.key.metric == "connector_connected")
            .map(|r| r.key.channel_id.as_str())
            .collect();
        assert_eq!(order, ["card0-DP-1", "card0-DP-2", "card0-HDMI-A-1"]);

        assert_eq!(find(&gpu, "card0-DP-1", "connector_dpms").value, Some(0.0));
        assert_eq!(
            find(&gpu, "card0-DP-1", "connector_modes_count").value,
            Some(3.0)
        );
        assert_eq!(
            find(&gpu, "card0-DP-1", "connector_edid_present").value,
            Some(1.0)
        );

        assert_eq!(
            find(&gpu, "card0-DP-2", "connector_connected").value,
            Some(0.0)
        );
        assert_eq!(
            find(&gpu, "card0-DP-2", "connector_enabled").status,
            SampleStatus::Unsupported
        );
        assert_eq!(find(&gpu, "card0-DP-2", "connector_dpms").value, Some(1.0));
        assert_eq!(
            find(&gpu, "card0-DP-2", "connector_modes_count").value,
            Some(0.0)
        );
        assert_eq!(
            find(&gpu, "card0-DP-2", "connector_edid_present").value,
            Some(0.0)
        );

        assert_eq!(
            find(&gpu, "card0-HDMI-A-1", "connector_dpms").value,
            Some(2.0)
        );
        assert_eq!(
            find(&gpu, "card0-HDMI-A-1", "connector_modes_count").status,
            SampleStatus::Unavailable
        );
        assert_eq!(
            find(&gpu, "card0-HDMI-A-1", "connector_edid_present").status,
            SampleStatus::Unavailable
        );

        // Verify DPMS Off and invalid EDID lengths (truncated 64B, oversized 640B, bad header).
        fs::write(hdmi.join("dpms"), "Off\n").unwrap();
        fs::write(dp1.join("edid"), vec![0u8; 64]).unwrap();
        fs::write(dp2.join("edid"), vec![0u8; 640]).unwrap();
        let mut wrong_header = make_edid_block(4, false);
        wrong_header[0] = 0xAA;
        let sum = wrong_header[..127]
            .iter()
            .fold(0u8, |acc, &b| acc.wrapping_add(b));
        wrong_header[127] = 0u8.wrapping_sub(sum);
        fs::write(hdmi.join("edid"), wrong_header).unwrap();

        gpu.readings.clear();
        append_at(&mut gpu, sys, 1, 101);
        assert_eq!(
            find(&gpu, "card0-HDMI-A-1", "connector_dpms").value,
            Some(3.0)
        );
        for chan in ["card0-DP-1", "card0-DP-2", "card0-HDMI-A-1"] {
            assert_eq!(
                find(&gpu, chan, "connector_edid_present").status,
                SampleStatus::Unavailable,
                "{chan}"
            );
        }
    }

    #[test]
    fn nvidia_vendor_hex_is_case_insensitive_and_headless_differs_from_missing_drm() {
        let root = tempfile::tempdir().unwrap();
        let sys = root.path();

        // Lowercase 0x10de with renderD128 and empty card0 -> headless 0 connectors.
        let lower = setup_gpu(sys, "0000:21:00.0", "0x10de");
        fs::create_dir_all(lower.join("drm/card0")).unwrap();
        fs::create_dir_all(lower.join("drm/renderD128")).unwrap();
        let mut nv_lower = observation("0000:21:00.0", GpuVendor::Nvidia);
        append_at(&mut nv_lower, sys, 2, 50);
        nv_lower.validate().unwrap();
        assert_eq!(nv_lower.readings.len(), 1);
        assert_eq!(nv_lower.readings[0].status, SampleStatus::Ok);
        assert_eq!(nv_lower.readings[0].value, Some(0.0));

        // Uppercase 0x10DE with one connected output.
        let upper = setup_gpu(sys, "0000:22:00.0", "0x10DE");
        let conn = upper.join("drm/card1/card1-DP-1");
        fs::create_dir_all(&conn).unwrap();
        fs::write(conn.join("status"), "connected\n").unwrap();
        fs::write(conn.join("enabled"), "enabled\n").unwrap();
        let mut nv_upper = observation("0000:22:00.0", GpuVendor::Nvidia);
        append_at(&mut nv_upper, sys, 2, 51);
        nv_upper.validate().unwrap();
        assert_eq!(find(&nv_upper, "drm", "connector_count").value, Some(1.0));
        assert_eq!(
            find(&nv_upper, "card1-DP-1", "connector_connected").value,
            Some(1.0)
        );

        // Missing drm/ directory -> Unsupported (not 0.0).
        let _no_drm = setup_gpu(sys, "0000:23:00.0", "0x10de");
        let mut missing = observation("0000:23:00.0", GpuVendor::Nvidia);
        append_at(&mut missing, sys, 2, 52);
        assert_eq!(missing.readings.len(), 1);
        assert_eq!(missing.readings[0].status, SampleStatus::Unsupported);
        assert_eq!(missing.readings[0].value, None);
    }

    #[test]
    fn symlinked_sys_root_works_while_pci_escape_and_wrong_basename_fail() {
        let root = tempfile::tempdir().unwrap();
        let real_sys = root.path().join("real-sys");
        let device = setup_gpu(&real_sys, "0000:31:00.0", "0x1002");
        let conn = device.join("drm/card0/card0-DP-1");
        fs::create_dir_all(&conn).unwrap();
        fs::write(conn.join("status"), "connected\n").unwrap();
        fs::write(conn.join("enabled"), "enabled\n").unwrap();

        // Symlinked sys root (e.g. /var/run -> /run style) must NOT be falsely rejected.
        let sys_link = root.path().join("sys-link");
        symlink(&real_sys, &sys_link).unwrap();
        let mut ok_gpu = observation("0000:31:00.0", GpuVendor::Amd);
        append_at(&mut ok_gpu, &sys_link, 3, 60);
        ok_gpu.validate().unwrap();
        assert_eq!(find(&ok_gpu, "drm", "connector_count").value, Some(1.0));

        // PCI symlink escaping outside <sys>/devices must fail closed.
        let outside = root.path().join("outside/0000:32:00.0");
        fs::create_dir_all(outside.join("drm/card0")).unwrap();
        fs::write(outside.join("vendor"), "0x1002\n").unwrap();
        symlink(&outside, real_sys.join("bus/pci/devices/0000:32:00.0")).unwrap();
        let mut escaped = observation("0000:32:00.0", GpuVendor::Amd);
        append_at(&mut escaped, &real_sys, 3, 61);
        assert_eq!(escaped.readings.len(), 1);
        assert_eq!(escaped.readings[0].status, SampleStatus::Unavailable);

        // Wrong basename under <sys>/devices must fail closed.
        let mismatched = real_sys.join("devices/0000:39:00.0");
        fs::create_dir_all(mismatched.join("drm/card0")).unwrap();
        fs::write(mismatched.join("vendor"), "0x1002\n").unwrap();
        symlink(&mismatched, real_sys.join("bus/pci/devices/0000:33:00.0")).unwrap();
        let mut wrong_name = observation("0000:33:00.0", GpuVendor::Amd);
        append_at(&mut wrong_name, &real_sys, 3, 62);
        assert_eq!(wrong_name.readings.len(), 1);
        assert_eq!(wrong_name.readings[0].status, SampleStatus::Unavailable);
    }

    #[test]
    fn nofollow_rejects_symlinks_fifos_and_oversized_attributes() {
        let root = tempfile::tempdir().unwrap();
        let sys = root.path();

        // 1. Attribute symlink, FIFO (must not block!), and >64B attribute.
        let device = setup_gpu(sys, "0000:40:00.0", "0x1002");
        let conn = device.join("drm/card0/card0-DP-1");
        fs::create_dir_all(&conn).unwrap();
        let secret = root.path().join("connected.txt");
        fs::write(&secret, "connected\n").unwrap();
        symlink(&secret, conn.join("status")).unwrap();

        let fifo_path = conn.join("enabled");
        let fifo_c = CString::new(fifo_path.as_os_str().as_bytes()).unwrap();
        assert_eq!(unsafe { libc::mkfifo(fifo_c.as_ptr(), 0o600) }, 0);

        fs::write(conn.join("dpms"), "O".repeat(65)).unwrap();
        fs::write(conn.join("modes"), "3840x2160\n".repeat(500)).unwrap();

        let mut gpu = observation("0000:40:00.0", GpuVendor::Amd);
        append_at(&mut gpu, sys, 4, 70);
        gpu.validate().unwrap();
        assert_eq!(find(&gpu, "drm", "connector_count").value, Some(1.0));
        assert_eq!(
            find(&gpu, "card0-DP-1", "connector_connected").status,
            SampleStatus::Unavailable
        );
        assert_eq!(
            find(&gpu, "card0-DP-1", "connector_enabled").status,
            SampleStatus::Unavailable
        );
        assert_eq!(
            find(&gpu, "card0-DP-1", "connector_dpms").status,
            SampleStatus::Unavailable
        );
        assert_eq!(
            find(&gpu, "card0-DP-1", "connector_modes_count").status,
            SampleStatus::Unavailable
        );

        // 2. Symlinked `drm` directory rejected via O_NOFOLLOW.
        let dev_drm_link = setup_gpu(sys, "0000:41:00.0", "0x1002");
        let real_drm = root.path().join("real-drm");
        fs::create_dir_all(real_drm.join("card0")).unwrap();
        symlink(&real_drm, dev_drm_link.join("drm")).unwrap();
        let mut drm_link_gpu = observation("0000:41:00.0", GpuVendor::Amd);
        append_at(&mut drm_link_gpu, sys, 4, 71);
        assert_eq!(drm_link_gpu.readings[0].status, SampleStatus::Unavailable);

        // 3. Symlinked `card0` directory rejected via O_NOFOLLOW.
        let dev_card_link = setup_gpu(sys, "0000:42:00.0", "0x1002");
        fs::create_dir_all(dev_card_link.join("drm")).unwrap();
        let real_card = root.path().join("real-card0");
        fs::create_dir_all(&real_card).unwrap();
        symlink(&real_card, dev_card_link.join("drm/card0")).unwrap();
        let mut card_link_gpu = observation("0000:42:00.0", GpuVendor::Amd);
        append_at(&mut card_link_gpu, sys, 4, 72);
        assert_eq!(card_link_gpu.readings[0].status, SampleStatus::Unavailable);

        // 4. Symlinked connector directory rejected via O_NOFOLLOW.
        let dev_conn_link = setup_gpu(sys, "0000:43:00.0", "0x1002");
        fs::create_dir_all(dev_conn_link.join("drm/card0")).unwrap();
        let real_conn = root.path().join("real-conn");
        fs::create_dir_all(&real_conn).unwrap();
        fs::write(real_conn.join("status"), "connected\n").unwrap();
        symlink(&real_conn, dev_conn_link.join("drm/card0/card0-DP-1")).unwrap();
        let mut conn_link_gpu = observation("0000:43:00.0", GpuVendor::Amd);
        append_at(&mut conn_link_gpu, sys, 4, 73);
        assert_eq!(conn_link_gpu.readings[0].status, SampleStatus::Unavailable);
    }

    #[test]
    fn max_connectors_cap_malformed_names_and_render_nodes_enforced() {
        let root = tempfile::tempdir().unwrap();
        let sys = root.path();

        // Malformed connector names & renderD128 ignored; only valid connector counted.
        let dev = setup_gpu(sys, "0000:50:00.0", "0x1002");
        let drm = dev.join("drm");
        let card2 = drm.join("card2");
        fs::create_dir_all(&card2).unwrap();
        fs::create_dir_all(drm.join("renderD128")).unwrap();
        fs::create_dir_all(drm.join("cardX")).unwrap();
        fs::create_dir_all(card2.join("card2-")).unwrap();
        fs::create_dir_all(card2.join(format!("card2-{}", "A".repeat(75)))).unwrap();
        fs::create_dir_all(card2.join("card2-DP_1")).unwrap();
        fs::create_dir_all(card2.join("card2-DP.1")).unwrap();
        fs::create_dir_all(card2.join("card3-DP-1")).unwrap();
        let valid = card2.join("card2-DP-1");
        fs::create_dir_all(&valid).unwrap();
        fs::write(valid.join("status"), "connected\n").unwrap();
        fs::write(valid.join("enabled"), "enabled\n").unwrap();
        let mut filtered = observation("0000:50:00.0", GpuVendor::Amd);
        append_at(&mut filtered, sys, 5, 80);
        filtered.validate().unwrap();
        assert_eq!(find(&filtered, "drm", "connector_count").value, Some(1.0));

        // Exactly MAX_CONNECTORS (128) succeeds; MAX_CONNECTORS + 1 (129) fails closed.
        let capped = setup_gpu(sys, "0000:51:00.0", "0x1002");
        let card0 = capped.join("drm/card0");
        fs::create_dir_all(&card0).unwrap();
        for i in 0..MAX_CONNECTORS {
            let dir = card0.join(format!("card0-DP-{i}"));
            fs::create_dir_all(&dir).unwrap();
            fs::write(dir.join("status"), "disconnected\n").unwrap();
            fs::write(dir.join("enabled"), "disabled\n").unwrap();
        }
        let mut at_cap = observation("0000:51:00.0", GpuVendor::Amd);
        append_at(&mut at_cap, sys, 5, 81);
        at_cap.validate().unwrap();
        assert_eq!(
            find(&at_cap, "drm", "connector_count").value,
            Some(MAX_CONNECTORS as f64)
        );

        let extra = card0.join("card0-DP-128");
        fs::create_dir_all(&extra).unwrap();
        fs::write(extra.join("status"), "disconnected\n").unwrap();
        let mut over_cap = observation("0000:51:00.0", GpuVendor::Amd);
        append_at(&mut over_cap, sys, 5, 82);
        assert_eq!(over_cap.readings.len(), 1);
        assert_eq!(over_cap.readings[0].status, SampleStatus::Unavailable);
    }

    #[test]
    fn pci_inode_swap_toctou_fails_closed() {
        let root = tempfile::tempdir().unwrap();
        let sys = root.path();
        let bdf = "0000:60:00.0";
        let device = setup_gpu(sys, bdf, "0x1002");
        let conn = device.join("drm/card0/card0-DP-1");
        fs::create_dir_all(&conn).unwrap();
        fs::write(conn.join("status"), "connected\n").unwrap();
        fs::write(conn.join("enabled"), "enabled\n").unwrap();

        let binding = GpuBinding {
            bdf: bdf.parse().unwrap(),
            vendor: GpuVendor::Amd,
            uuid: None,
            generation: 7,
        };
        let pci_link = sys.join("bus/pci/devices").join(bdf);
        let replacement = sys.join("devices/pci-hotplug").join(bdf);
        fs::create_dir_all(replacement.join("drm/card0")).unwrap();
        fs::write(replacement.join("vendor"), "0x1002\n").unwrap();

        let err = connectors_with_hook(sys, &binding, || {
            let tmp_link = sys.join("bus/pci/devices/tmp-swap");
            symlink(&replacement, &tmp_link).unwrap();
            fs::rename(&tmp_link, &pci_link).unwrap();
        })
        .err()
        .expect("PCI inode swap must fail TOCTOU re-check");
        assert_eq!(status(err), SampleStatus::Unavailable);
    }

    #[test]
    fn permission_denied_maps_distinctly_on_unprivileged_runner() {
        let root = tempfile::tempdir().unwrap();
        let sys = root.path();
        let device = setup_gpu(sys, "0000:61:00.0", "0x1002");
        let conn = device.join("drm/card0/card0-DP-1");
        fs::create_dir_all(&conn).unwrap();
        let status_file = conn.join("status");
        fs::write(&status_file, "connected\n").unwrap();
        fs::write(conn.join("enabled"), "enabled\n").unwrap();
        fs::set_permissions(&status_file, Permissions::from_mode(0o000)).unwrap();

        match File::open(&status_file) {
            Err(e) if e.kind() == io::ErrorKind::PermissionDenied => {}
            _ => {
                // Running as root bypasses DAC mode 000; restore and return cleanly.
                let _ = fs::set_permissions(&status_file, Permissions::from_mode(0o644));
                return;
            }
        }

        let mut gpu = observation("0000:61:00.0", GpuVendor::Amd);
        append_at(&mut gpu, sys, 8, 90);
        gpu.validate().unwrap();
        assert_eq!(find(&gpu, "drm", "connector_count").value, Some(1.0));
        let denied = find(&gpu, "card0-DP-1", "connector_connected");
        assert_eq!(denied.status, SampleStatus::PermissionDenied);
        assert_eq!(denied.value, None);
        assert_eq!(denied.sample_seq, None);
        assert_eq!(
            find(&gpu, "card0-DP-1", "connector_enabled").value,
            Some(1.0)
        );
        let _ = fs::set_permissions(&status_file, Permissions::from_mode(0o644));
    }
}
