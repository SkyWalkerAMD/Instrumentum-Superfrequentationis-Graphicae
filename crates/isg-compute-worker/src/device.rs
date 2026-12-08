use ash::{vk, Entry, Instance};
use isg_protocol::{
    v04::{GpuBinding, GpuVendor, TerminationReason},
    PciBdf,
};
use std::{ffi::CStr, path::Path};

use crate::fence::classify_vk;

#[derive(Clone, Copy)]
pub(crate) enum Target<'a> {
    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    Physical(&'a GpuBinding),
    Software,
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
            handle: unsafe { entry.create_instance(&options, None) }.map_err(classify_vk)?,
            _entry: entry,
        };
        let mut selected = None;
        for gpu in unsafe { instance.handle.enumerate_physical_devices() }.map_err(classify_vk)? {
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
        let (gpu, props) = selected.ok_or(TerminationReason::Unsupported)?;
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
        let handle = unsafe { instance.handle.create_device(gpu, &device_create, None) }
            .map_err(classify_vk)?;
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
}
