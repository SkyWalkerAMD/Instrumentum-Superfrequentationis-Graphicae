use ash::{vk, Entry, Instance};
use isg_protocol::{
    v04::{GpuBinding, GpuVendor, TerminationReason},
    PciBdf,
};
use std::{
    ffi::{CStr, OsStr},
    fmt::Write as _,
    fs,
    path::Path,
};

use crate::fence::{classify_vk, classify_vk_discovery, DeviceAccessProbe};

#[derive(Clone, Copy)]
pub(crate) enum Target<'a> {
    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    Physical(&'a GpuBinding),
    Software,
}

impl Target<'_> {
    fn vendor(self) -> Option<GpuVendor> {
        match self {
            Self::Physical(binding) => Some(binding.vendor),
            Self::Software => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
enum RenderAccess {
    ReadWrite,
    PermissionDenied,
    OtherError,
}

#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
fn is_render_node_name(name: &OsStr) -> bool {
    name.to_str()
        .and_then(|text| text.strip_prefix("renderD"))
        .is_some_and(|digits| {
            !digits.is_empty() && digits.bytes().all(|byte| byte.is_ascii_digit())
        })
}

#[cfg(target_os = "linux")]
fn check_render_access(path: &Path) -> RenderAccess {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;

    let Ok(cpath) = CString::new(path.as_os_str().as_bytes()) else {
        return RenderAccess::OtherError;
    };
    if unsafe { libc::access(cpath.as_ptr(), libc::R_OK | libc::W_OK) } == 0 {
        return RenderAccess::ReadWrite;
    }
    match std::io::Error::last_os_error().raw_os_error() {
        Some(libc::EACCES | libc::EPERM) => RenderAccess::PermissionDenied,
        _ => RenderAccess::OtherError,
    }
}

#[cfg(not(target_os = "linux"))]
#[allow(dead_code)]
fn check_render_access(path: &Path) -> RenderAccess {
    match fs::OpenOptions::new().read(true).write(true).open(path) {
        Ok(_) => RenderAccess::ReadWrite,
        Err(error) if error.kind() == std::io::ErrorKind::PermissionDenied => {
            RenderAccess::PermissionDenied
        }
        Err(_) => RenderAccess::OtherError,
    }
}

impl DeviceAccessProbe {
    pub(crate) fn collect() -> Self {
        #[cfg(target_os = "linux")]
        {
            Self::collect_from(Path::new("/dev"), Path::new("/dev/dri"))
        }
        #[cfg(not(target_os = "linux"))]
        {
            Self::default()
        }
    }

    /// Inspect `/dev` via directory entries only (never `open()` or `stat()` on `/dev/nvidiactl`,
    /// avoiding SELinux AVCs) and count RW vs `EACCES`/`EPERM` `/dev/dri/renderD<digits>` nodes.
    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    pub(crate) fn collect_from(dev_dir: &Path, dri_dir: &Path) -> Self {
        Self::collect_with(dev_dir, dri_dir, check_render_access)
    }

    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    fn collect_with(
        dev_dir: &Path,
        dri_dir: &Path,
        mut check_access: impl FnMut(&Path) -> RenderAccess,
    ) -> Self {
        let nvidia_ctl_present = fs::read_dir(dev_dir).ok().is_some_and(|entries| {
            entries
                .flatten()
                .any(|entry| entry.file_name() == OsStr::new("nvidiactl"))
        });
        let mut readable_render_nodes = 0;
        let mut inaccessible_render_nodes = 0;
        if let Ok(entries) = fs::read_dir(dri_dir) {
            for entry in entries.flatten() {
                let name = entry.file_name();
                if !is_render_node_name(&name) {
                    continue;
                }
                match check_access(&entry.path()) {
                    RenderAccess::ReadWrite => readable_render_nodes += 1,
                    RenderAccess::PermissionDenied => inaccessible_render_nodes += 1,
                    RenderAccess::OtherError => {}
                }
            }
        }
        Self {
            readable_render_nodes,
            inaccessible_render_nodes,
            nvidia_ctl_present,
        }
    }
}

fn target_label(vendor: Option<GpuVendor>) -> &'static str {
    match vendor {
        Some(GpuVendor::Nvidia) => "physical_nvidia",
        Some(GpuVendor::Amd) => "physical_amd",
        None => "software",
    }
}

fn discovery_diagnostic(
    stage: &'static str,
    error: Option<vk::Result>,
    vendor: Option<GpuVendor>,
    mapped: TerminationReason,
    probe: &DeviceAccessProbe,
) -> String {
    let mut line = format!(
        "isg-compute-worker: vulkan stage={stage} target={} mapped={mapped:?} nvidia_ctl_present={} readable_render={} inaccessible_render={}",
        target_label(vendor),
        probe.nvidia_ctl_present,
        probe.readable_render_nodes,
        probe.inaccessible_render_nodes,
    );
    if let Some(err) = error {
        let _ = write!(&mut line, " vk={err:?}");
    }
    if probe.readable_render_nodes == 0 && probe.inaccessible_render_nodes > 0 {
        line.push_str(
            " hint=\"/dev/dri/renderD* inaccessible; check render/video group or /usr/share/isg/compute-video-group.conf\"",
        );
    }
    line
}

fn classify_discovery_with_probe(
    stage: &'static str,
    error: vk::Result,
    target: Target<'_>,
    probe: impl FnOnce() -> DeviceAccessProbe,
) -> (TerminationReason, Option<String>) {
    if error != vk::Result::ERROR_INITIALIZATION_FAILED {
        return (classify_vk(error), None);
    }
    let vendor = target.vendor();
    let snapshot = probe();
    let mapped = classify_vk_discovery(error, vendor, &snapshot);
    let diag = discovery_diagnostic(stage, Some(error), vendor, mapped, &snapshot);
    (mapped, Some(diag))
}

fn classify_discovery(
    stage: &'static str,
    error: vk::Result,
    target: Target<'_>,
) -> TerminationReason {
    let (mapped, diag) =
        classify_discovery_with_probe(stage, error, target, DeviceAccessProbe::collect);
    if let Some(line) = diag {
        eprintln!("{line}");
    }
    mapped
}

fn no_matching_device(
    target: Target<'_>,
    probe: impl FnOnce() -> DeviceAccessProbe,
) -> (TerminationReason, Option<String>) {
    let diag = match target {
        Target::Physical(binding) => {
            let snapshot = probe();
            Some(discovery_diagnostic(
                "select_physical_device",
                None,
                Some(binding.vendor),
                TerminationReason::Unsupported,
                &snapshot,
            ))
        }
        Target::Software => None,
    };
    (TerminationReason::Unsupported, diag)
}

struct LoadedInstance {
    handle: Instance,
    _entry: Entry,
}

impl Drop for LoadedInstance {
    fn drop(&mut self) {
        unsafe { self.handle.destroy_instance(None) };
    }
}

pub(crate) struct Device {
    pub(crate) handle: ash::Device,
    pub(crate) queue: vk::Queue,
    pub(crate) family: u32,
    pub(crate) timestamp_bits: u32,
    pub(crate) timestamp_period: f32,
    pub(crate) memory: vk::PhysicalDeviceMemoryProperties,
    pub(crate) available: [u64; vk::MAX_MEMORY_HEAPS],
    pub(crate) max_storage_range: u32,
    pub(crate) name: String,
    _instance: LoadedInstance,
}

fn extension(list: &[vk::ExtensionProperties], name: &CStr) -> bool {
    list.iter()
        .any(|ext| ext.extension_name_as_c_str() == Ok(name))
}

fn pci_address(domain: u32, bus: u32, device: u32, function: u32) -> Option<PciBdf> {
    if bus > 255 || device > 31 || function > 7 {
        return None;
    }
    let width = if domain <= u32::from(u16::MAX) { 4 } else { 8 };
    format!("{domain:0width$x}:{bus:02x}:{device:02x}.{function:x}")
        .parse()
        .ok()
}

fn drm_address(drm: &vk::PhysicalDeviceDrmPropertiesEXT<'_>) -> Option<PciBdf> {
    if drm.has_render != vk::TRUE || drm.render_major < 0 || drm.render_minor < 0 {
        return None;
    }
    let path = Path::new("/sys/dev/char")
        .join(format!("{}:{}", drm.render_major, drm.render_minor))
        .join("device")
        .canonicalize()
        .ok()?;
    if path.join("subsystem").canonicalize().ok()?.file_name()? != "pci" {
        return None;
    }
    path.file_name()?.to_str()?.parse().ok()
}

fn same_uuid(expected: &str, actual: [u8; vk::UUID_SIZE]) -> bool {
    use std::fmt::Write;
    let mut canonical = String::with_capacity(36);
    for (index, byte) in actual.into_iter().enumerate() {
        if matches!(index, 4 | 6 | 8 | 10) {
            canonical.push('-');
        }
        write!(&mut canonical, "{byte:02x}").expect("writing to a String");
    }
    expected
        .strip_prefix("GPU-")
        .unwrap_or(expected)
        .eq_ignore_ascii_case(&canonical)
        && actual != [0; vk::UUID_SIZE]
}

fn address_matches(expected: &PciBdf, pci: Option<PciBdf>, drm: Option<PciBdf>) -> bool {
    let sources = [pci.as_ref(), drm.as_ref()];
    sources.iter().any(Option::is_some) && sources.into_iter().flatten().all(|bdf| bdf == expected)
}

fn physical_matches(
    instance: &Instance,
    gpu: vk::PhysicalDevice,
    props: &vk::PhysicalDeviceProperties,
    binding: &GpuBinding,
) -> Result<bool, TerminationReason> {
    let vendor = match binding.vendor {
        GpuVendor::Nvidia => 0x10de,
        GpuVendor::Amd => 0x1002,
    };
    if props.vendor_id != vendor
        || !matches!(
            props.device_type,
            vk::PhysicalDeviceType::DISCRETE_GPU | vk::PhysicalDeviceType::INTEGRATED_GPU
        )
    {
        return Ok(false);
    }
    let extensions =
        unsafe { instance.enumerate_device_extension_properties(gpu) }.map_err(classify_vk)?;
    let mut pci = vk::PhysicalDevicePCIBusInfoPropertiesEXT::default();
    let mut drm = vk::PhysicalDeviceDrmPropertiesEXT::default();
    let mut id = vk::PhysicalDeviceIDProperties::default();
    let has_pci = extension(&extensions, vk::EXT_PCI_BUS_INFO_NAME);
    let has_drm = extension(&extensions, vk::EXT_PHYSICAL_DEVICE_DRM_NAME);
    let mut details = vk::PhysicalDeviceProperties2::default().push_next(&mut id);
    if has_pci {
        details = details.push_next(&mut pci);
    }
    if has_drm {
        details = details.push_next(&mut drm);
    }
    unsafe { instance.get_physical_device_properties2(gpu, &mut details) };
    let reported_pci = if has_pci {
        match pci_address(
            pci.pci_domain,
            pci.pci_bus,
            pci.pci_device,
            pci.pci_function,
        ) {
            Some(bdf) => Some(bdf),
            None => return Ok(false),
        }
    } else {
        None
    };
    Ok(
        address_matches(&binding.bdf, reported_pci, drm_address(&drm))
            && binding
                .uuid
                .as_deref()
                .is_none_or(|uuid| same_uuid(uuid, id.device_uuid)),
    )
}

fn heap_allowances(
    memory: &vk::PhysicalDeviceMemoryProperties,
    budget: Option<&vk::PhysicalDeviceMemoryBudgetPropertiesEXT<'_>>,
) -> [u64; vk::MAX_MEMORY_HEAPS] {
    let mut available = [0; vk::MAX_MEMORY_HEAPS];
    for (index, heap) in memory.memory_heaps_as_slice().iter().enumerate() {
        let capacity = heap.size / 8;
        available[index] = budget.map_or(capacity, |b| {
            let reserve = (b.heap_budget[index] / 8).min(64 * 1024 * 1024);
            capacity.min(
                b.heap_budget[index]
                    .saturating_sub(b.heap_usage[index])
                    .saturating_sub(reserve),
            )
        });
    }
    available
}

impl Device {
    pub(crate) fn open(target: Target<'_>) -> Result<Self, TerminationReason> {
        let entry = unsafe { Entry::load() }.map_err(|_| TerminationReason::Unsupported)?;
        let version = unsafe { entry.try_enumerate_instance_version() }
            .map_err(classify_vk)?
            .unwrap_or(vk::API_VERSION_1_0);
        if version < vk::API_VERSION_1_1 {
            return Err(TerminationReason::Unsupported);
        }
        let app = vk::ApplicationInfo::default()
            .application_name(c"isg-compute-worker")
            .api_version(vk::API_VERSION_1_1);
        let options = vk::InstanceCreateInfo::default().application_info(&app);
        let instance = LoadedInstance {
            handle: unsafe { entry.create_instance(&options, None) }
                .map_err(|err| classify_discovery("create_instance", err, target))?,
            _entry: entry,
        };
        let mut selected = None;
        for gpu in unsafe { instance.handle.enumerate_physical_devices() }
            .map_err(|err| classify_discovery("enumerate_physical_devices", err, target))?
        {
            let props = unsafe { instance.handle.get_physical_device_properties(gpu) };
            if props.api_version < vk::API_VERSION_1_1 {
                continue;
            }
            let matches = match target {
                Target::Physical(binding) => {
                    physical_matches(&instance.handle, gpu, &props, binding)?
                }
                Target::Software => props.device_type == vk::PhysicalDeviceType::CPU,
            };
            if matches && selected.replace((gpu, props)).is_some() {
                return Err(TerminationReason::Unsupported);
            }
        }
        let (gpu, props) = match selected {
            Some(choice) => choice,
            None => {
                let (reason, diag) = no_matching_device(target, DeviceAccessProbe::collect);
                if let Some(line) = diag {
                    eprintln!("{line}");
                }
                return Err(reason);
            }
        };
        let families = unsafe {
            instance
                .handle
                .get_physical_device_queue_family_properties(gpu)
        };
        let (family, queue_props) = families
            .iter()
            .enumerate()
            .find(|(_, q)| q.queue_count > 0 && q.queue_flags.contains(vk::QueueFlags::COMPUTE))
            .ok_or(TerminationReason::Unsupported)?;
        let extensions = unsafe { instance.handle.enumerate_device_extension_properties(gpu) }
            .map_err(classify_vk)?;
        let has_budget = extension(&extensions, vk::EXT_MEMORY_BUDGET_NAME);
        let mut budget = vk::PhysicalDeviceMemoryBudgetPropertiesEXT::default();
        let mut info = vk::PhysicalDeviceMemoryProperties2::default();
        if has_budget {
            info = info.push_next(&mut budget);
        }
        unsafe {
            instance
                .handle
                .get_physical_device_memory_properties2(gpu, &mut info)
        };
        let memory = info.memory_properties;
        let available = heap_allowances(&memory, has_budget.then_some(&budget));
        let family = family as u32;
        let priorities = [1.0];
        let queue_create = [vk::DeviceQueueCreateInfo::default()
            .queue_family_index(family)
            .queue_priorities(&priorities)];
        let device_create = vk::DeviceCreateInfo::default().queue_create_infos(&queue_create);
        let handle = unsafe { instance.handle.create_device(gpu, &device_create, None) }.map_err(
            |err| {
                let mapped = classify_vk(err);
                if err == vk::Result::ERROR_INITIALIZATION_FAILED {
                    eprintln!(
                        "isg-compute-worker: vulkan stage=create_device target={} mapped={mapped:?} vk={err:?}",
                        target_label(target.vendor()),
                    );
                }
                mapped
            },
        )?;
        let queue = unsafe { handle.get_device_queue(family, 0) };
        Ok(Self {
            handle,
            queue,
            family,
            timestamp_bits: if props.limits.timestamp_compute_and_graphics == vk::TRUE {
                queue_props.timestamp_valid_bits
            } else {
                0
            },
            timestamp_period: props.limits.timestamp_period,
            memory,
            available,
            max_storage_range: props.limits.max_storage_buffer_range,
            name: props
                .device_name_as_c_str()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default(),
            _instance: instance,
        })
    }
}

impl Drop for Device {
    fn drop(&mut self) {
        unsafe { self.handle.destroy_device(None) };
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn all_available_identity_sources_must_agree() {
        let expected = pci_address(0x10000, 2, 0, 0).unwrap();
        let other = pci_address(0, 2, 0, 0).unwrap();
        assert!(!address_matches(&expected, None, None));
        assert!(!address_matches(
            &expected,
            Some(other),
            Some(expected.clone())
        ));
        assert!(address_matches(&expected, None, Some(expected.clone())));
        assert!(pci_address(0, 0, 32, 0).is_none());
    }

    #[test]
    fn physical_uuid_matches_only_the_complete_uuid() {
        let uuid = [0xab; 16];
        assert!(same_uuid("GPU-ABABABAB-abab-abab-abab-abababababab", uuid));
        assert!(!same_uuid("MIG-ABABABAB-abab-abab-abab-abababababab", uuid));
        assert!(!same_uuid("GPU-ABABABAB-abab-abab-abab-abababababaa", uuid));
        assert!(!same_uuid("00000000-0000-0000-0000-000000000000", [0; 16]));
    }

    #[test]
    fn heap_allowance_accounts_for_driver_usage_and_reserve() {
        const MIB: u64 = 1024 * 1024;
        let mut memory = vk::PhysicalDeviceMemoryProperties {
            memory_heap_count: 1,
            ..Default::default()
        };
        memory.memory_heaps[0].size = 512 * MIB;
        let mut budget = vk::PhysicalDeviceMemoryBudgetPropertiesEXT::default();
        budget.heap_budget[0] = 512 * MIB;
        budget.heap_usage[0] = 384 * MIB;
        assert_eq!(heap_allowances(&memory, Some(&budget))[0], 64 * MIB);
        budget.heap_usage[0] = 500 * MIB;
        assert_eq!(heap_allowances(&memory, Some(&budget))[0], 0);
        assert_eq!(heap_allowances(&memory, None)[0], 64 * MIB);
    }

    struct TempDir {
        path: std::path::PathBuf,
    }

    impl TempDir {
        fn new(label: &str) -> Self {
            use std::sync::atomic::{AtomicU64, Ordering};

            static COUNTER: AtomicU64 = AtomicU64::new(0);
            let pid = std::process::id();
            loop {
                let id = COUNTER.fetch_add(1, Ordering::Relaxed);
                let path =
                    std::env::temp_dir().join(format!("isg-compute-worker-{label}-{pid}-{id}"));
                match fs::create_dir(&path) {
                    Ok(()) => return Self { path },
                    Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => continue,
                    Err(err) => panic!("create temp dir {}: {err}", path.display()),
                }
            }
        }

        fn path(&self) -> &Path {
            &self.path
        }
    }

    fn restore_writable_recursive(dir: &Path) {
        if let Ok(entries) = fs::read_dir(dir) {
            for entry in entries.flatten() {
                let path = entry.path();
                if let Ok(meta) = fs::symlink_metadata(&path) {
                    if meta.is_dir() {
                        restore_writable_recursive(&path);
                    }
                    if !meta.file_type().is_symlink() {
                        #[cfg(unix)]
                        {
                            use std::os::unix::fs::PermissionsExt;
                            let mode = if meta.is_dir() { 0o700 } else { 0o600 };
                            let _ = fs::set_permissions(&path, fs::Permissions::from_mode(mode));
                        }
                        #[cfg(not(unix))]
                        {
                            let mut perms = meta.permissions();
                            if perms.readonly() {
                                #[allow(clippy::permissions_set_readonly_false)]
                                perms.set_readonly(false);
                                let _ = fs::set_permissions(&path, perms);
                            }
                        }
                    }
                }
            }
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            restore_writable_recursive(&self.path);
            let _ = fs::remove_dir_all(&self.path);
        }
    }

    fn make_inaccessible(path: &Path) {
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(path, fs::Permissions::from_mode(0o000)).unwrap();
        }
        #[cfg(not(unix))]
        {
            let mut perms = fs::metadata(path).unwrap().permissions();
            perms.set_readonly(true);
            fs::set_permissions(path, perms).unwrap();
        }
    }

    #[test]
    fn device_access_probe_collect_from_detects_nvidiactl_and_render_nodes() {
        let root = TempDir::new("probe-from");
        let saved_path = root.path().to_path_buf();
        let dev_dir = root.path().join("dev");
        let dri_dir = dev_dir.join("dri");
        fs::create_dir_all(&dri_dir).unwrap();

        // Empty directories report no devices.
        assert_eq!(
            DeviceAccessProbe::collect_from(&dev_dir, &dri_dir),
            DeviceAccessProbe::default()
        );

        // Missing directories fail gracefully with zeroed counts.
        assert_eq!(
            DeviceAccessProbe::collect_from(
                &root.path().join("no-dev"),
                &root.path().join("no-dri")
            ),
            DeviceAccessProbe::default()
        );

        // Make nvidiactl inaccessible to prove read_dir detection never opens it.
        let nvidiactl = dev_dir.join("nvidiactl");
        fs::write(&nvidiactl, b"").unwrap();
        make_inaccessible(&nvidiactl);
        fs::write(dev_dir.join("nvidia0"), b"").unwrap();

        // Valid render nodes: one RW, one inaccessible.
        fs::write(dri_dir.join("renderD128"), b"").unwrap();
        let blocked = dri_dir.join("renderD129");
        fs::write(&blocked, b"").unwrap();
        make_inaccessible(&blocked);

        // Non-matching entries must be ignored completely.
        fs::write(dri_dir.join("card0"), b"").unwrap();
        fs::write(dri_dir.join("renderD"), b"").unwrap();
        fs::write(dri_dir.join("renderDfoo"), b"").unwrap();
        fs::write(dri_dir.join("renderD128a"), b"").unwrap();
        fs::create_dir(dri_dir.join("by-path")).unwrap();

        let probe = DeviceAccessProbe::collect_from(&dev_dir, &dri_dir);
        assert!(probe.nvidia_ctl_present);
        assert_eq!(
            probe.readable_render_nodes + probe.inaccessible_render_nodes,
            2
        );

        #[cfg(target_os = "linux")]
        let enforce_dac = unsafe { libc::geteuid() != 0 };
        #[cfg(not(target_os = "linux"))]
        let enforce_dac = true;

        if enforce_dac {
            assert_eq!(probe.readable_render_nodes, 1);
            assert_eq!(probe.inaccessible_render_nodes, 1);
        }

        drop(root);
        assert!(!saved_path.exists());
    }

    #[test]
    fn device_access_probe_collect_with_counts_rw_eacces_and_ignores_non_render() {
        let root = TempDir::new("probe-with");
        let dev_dir = root.path().join("dev");
        let dri_dir = dev_dir.join("dri");
        fs::create_dir_all(&dri_dir).unwrap();

        for name in [
            "renderD128",
            "renderD129",
            "renderD130",
            "card0",
            "renderD",
            "renderDfoo",
            "renderD99x",
        ] {
            fs::write(dri_dir.join(name), b"").unwrap();
        }
        fs::create_dir(dri_dir.join("by-path")).unwrap();

        let mut checked = Vec::new();
        let probe = DeviceAccessProbe::collect_with(&dev_dir, &dri_dir, |path| {
            let name = path.file_name().unwrap().to_string_lossy().into_owned();
            checked.push(name.clone());
            match name.as_str() {
                "renderD128" => RenderAccess::ReadWrite,
                "renderD129" => RenderAccess::PermissionDenied,
                "renderD130" => RenderAccess::OtherError,
                other => panic!("unexpected non-render entry probed: {other}"),
            }
        });
        checked.sort();
        assert_eq!(checked, ["renderD128", "renderD129", "renderD130"]);
        assert_eq!(
            probe,
            DeviceAccessProbe {
                readable_render_nodes: 1,
                inaccessible_render_nodes: 1,
                nvidia_ctl_present: false,
            }
        );

        fs::write(dev_dir.join("nvidiactl"), b"").unwrap();
        let probe_with_nv = DeviceAccessProbe::collect_with(&dev_dir, &dri_dir, |path| match path
            .file_name()
            .and_then(OsStr::to_str)
        {
            Some("renderD128") => RenderAccess::ReadWrite,
            Some("renderD129") => RenderAccess::PermissionDenied,
            Some("renderD130") => RenderAccess::OtherError,
            other => panic!("unexpected entry probed: {other:?}"),
        });
        assert!(probe_with_nv.nvidia_ctl_present);
        assert_eq!(probe_with_nv.readable_render_nodes, 1);
        assert_eq!(probe_with_nv.inaccessible_render_nodes, 1);
    }

    #[test]
    fn discovery_classification_and_privacy_safe_diagnostics() {
        let nv_bdf = "0000:81:00.0";
        let nv_uuid = "GPU-12345678-9abc-def0-1234-56789abcdef0";
        let nv_binding = GpuBinding {
            bdf: nv_bdf.parse().unwrap(),
            uuid: Some(nv_uuid.to_owned()),
            generation: 7,
            vendor: GpuVendor::Nvidia,
        };
        let amd_bdf = "0000:c1:00.0";
        let amd_binding = GpuBinding {
            bdf: amd_bdf.parse().unwrap(),
            uuid: None,
            generation: 3,
            vendor: GpuVendor::Amd,
        };

        let (reason, diag) = classify_discovery_with_probe(
            "enumerate_physical_devices",
            vk::Result::ERROR_INITIALIZATION_FAILED,
            Target::Physical(&nv_binding),
            || DeviceAccessProbe {
                readable_render_nodes: 1,
                inaccessible_render_nodes: 0,
                nvidia_ctl_present: false,
            },
        );
        assert_eq!(reason, TerminationReason::Unsupported);
        let diag = diag.expect("diagnostic line");
        assert!(diag.contains("stage=enumerate_physical_devices"));
        assert!(diag.contains("target=physical_nvidia"));
        assert!(diag.contains("mapped=Unsupported"));
        assert!(diag.contains("nvidia_ctl_present=false"));
        assert!(diag.contains("vk=ERROR_INITIALIZATION_FAILED"));
        assert!(!diag.contains(nv_bdf));
        assert!(!diag.contains(nv_uuid));
        assert!(!diag.contains('\n'));

        let (reason, diag) = classify_discovery_with_probe(
            "create_instance",
            vk::Result::ERROR_INITIALIZATION_FAILED,
            Target::Physical(&nv_binding),
            || DeviceAccessProbe {
                readable_render_nodes: 0,
                inaccessible_render_nodes: 0,
                nvidia_ctl_present: true,
            },
        );
        assert_eq!(reason, TerminationReason::WorkerExit);
        let diag = diag.expect("diagnostic line");
        assert!(diag.contains("mapped=WorkerExit"));
        assert!(diag.contains("nvidia_ctl_present=true"));
        assert!(!diag.contains(nv_bdf));
        assert!(!diag.contains(nv_uuid));

        let (reason, diag) = classify_discovery_with_probe(
            "enumerate_physical_devices",
            vk::Result::ERROR_INITIALIZATION_FAILED,
            Target::Physical(&amd_binding),
            || DeviceAccessProbe {
                readable_render_nodes: 0,
                inaccessible_render_nodes: 1,
                nvidia_ctl_present: false,
            },
        );
        assert_eq!(reason, TerminationReason::Unsupported);
        let diag = diag.expect("diagnostic line");
        assert!(diag.contains("target=physical_amd"));
        assert!(diag.contains("readable_render=0"));
        assert!(diag.contains("inaccessible_render=1"));
        assert!(diag.contains("/usr/share/isg/compute-video-group.conf"));
        assert!(!diag.contains(amd_bdf));

        let (reason, diag) = classify_discovery_with_probe(
            "create_instance",
            vk::Result::ERROR_INITIALIZATION_FAILED,
            Target::Physical(&amd_binding),
            || DeviceAccessProbe {
                readable_render_nodes: 1,
                inaccessible_render_nodes: 0,
                nvidia_ctl_present: false,
            },
        );
        assert_eq!(reason, TerminationReason::WorkerExit);
        let diag = diag.expect("diagnostic line");
        assert!(diag.contains("mapped=WorkerExit"));
        assert!(!diag.contains("compute-video-group.conf"));
        assert!(!diag.contains(amd_bdf));

        let (reason, diag) = classify_discovery_with_probe(
            "create_instance",
            vk::Result::ERROR_INITIALIZATION_FAILED,
            Target::Software,
            || DeviceAccessProbe {
                readable_render_nodes: 1,
                inaccessible_render_nodes: 0,
                nvidia_ctl_present: true,
            },
        );
        assert_eq!(reason, TerminationReason::Unsupported);
        assert!(diag.expect("diagnostic line").contains("target=software"));

        // Non-initialization errors must skip probing and delegate to classify_vk.
        let (reason, diag) = classify_discovery_with_probe(
            "create_instance",
            vk::Result::ERROR_INCOMPATIBLE_DRIVER,
            Target::Physical(&nv_binding),
            || panic!("probe must not run on non-init errors"),
        );
        assert_eq!(reason, TerminationReason::Unsupported);
        assert!(diag.is_none());

        let (reason, diag) = classify_discovery_with_probe(
            "enumerate_physical_devices",
            vk::Result::ERROR_OUT_OF_HOST_MEMORY,
            Target::Physical(&amd_binding),
            || panic!("probe must not run on non-init errors"),
        );
        assert_eq!(reason, TerminationReason::OutOfMemory);
        assert!(diag.is_none());

        // Missing physical selection (e.g. lavapipe co-installed) emits privacy-safe probe summary.
        let (reason, diag) =
            no_matching_device(Target::Physical(&amd_binding), || DeviceAccessProbe {
                readable_render_nodes: 0,
                inaccessible_render_nodes: 1,
                nvidia_ctl_present: false,
            });
        assert_eq!(reason, TerminationReason::Unsupported);
        let diag = diag.expect("diagnostic line");
        assert!(diag.contains("stage=select_physical_device"));
        assert!(diag.contains("inaccessible_render=1"));
        assert!(diag.contains("/usr/share/isg/compute-video-group.conf"));
        assert!(!diag.contains(amd_bdf));

        let (reason, diag) = no_matching_device(Target::Software, || {
            panic!("probe must not run for software")
        });
        assert_eq!(reason, TerminationReason::Unsupported);
        assert!(diag.is_none());
    }
}
