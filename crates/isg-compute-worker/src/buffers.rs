use std::{ptr::NonNull, slice};

use ash::vk;
use isg_protocol::v04::TerminationReason;

use crate::{device::Device, fence::classify_vk};

pub(crate) const UPLOAD: usize = 0;
pub(crate) const SOURCE: usize = 1;
pub(crate) const DESTINATION: usize = 2;
pub(crate) const READBACK: usize = 3;
const MAX_ALLOCATED: u64 = 8 * 1024 * 1024;

#[derive(Default)]
struct Allocation {
    buffer: vk::Buffer,
    memory: vk::DeviceMemory,
    mapped: Option<NonNull<u32>>,
    coherent: bool,
}

pub(crate) struct Buffers {
    device: ash::Device,
    slots: [Allocation; 4],
    capacity: u32,
}

fn memory_type(
    index: usize,
    req: vk::MemoryRequirements,
    memory: &vk::PhysicalDeviceMemoryProperties,
    remaining: &[u64; vk::MAX_MEMORY_HEAPS],
) -> Result<u32, TerminationReason> {
    use vk::MemoryPropertyFlags as Flags;
    let staging = matches!(index, UPLOAD | READBACK);
    let required = if staging {
        Flags::HOST_VISIBLE
    } else {
        Flags::DEVICE_LOCAL
    };
    let candidates = memory
        .memory_types_as_slice()
        .iter()
        .enumerate()
        .filter(|(i, ty)| {
            req.memory_type_bits & (1 << i) != 0
                && ty.property_flags.contains(required)
                && !ty.property_flags.intersects(
                    Flags::PROTECTED
                        | Flags::LAZILY_ALLOCATED
                        | Flags::DEVICE_COHERENT_AMD
                        | Flags::DEVICE_UNCACHED_AMD,
                )
        });
    let mut found = false;
    let mut selection = None;
    for (i, ty) in candidates {
        found = true;
        if req.size > remaining[ty.heap_index as usize] {
            continue;
        }
        let flags = ty.property_flags;
        let score = if staging {
            4 * u8::from(!flags.contains(Flags::DEVICE_LOCAL))
                + 2 * u8::from(flags.contains(Flags::HOST_COHERENT))
                + u8::from(index == READBACK && flags.contains(Flags::HOST_CACHED))
        } else {
            u8::from(!flags.contains(Flags::HOST_VISIBLE))
        };
        if selection.is_none_or(|(_, best)| score > best) {
            selection = Some((i as u32, score));
        }
    }
    selection.map(|(i, _)| i).ok_or(if found {
        TerminationReason::InsufficientWork
    } else {
        TerminationReason::Unsupported
    })
}

fn plan_allocations(
    reqs: &[vk::MemoryRequirements; 4],
    memory: &vk::PhysicalDeviceMemoryProperties,
    available: &[u64; vk::MAX_MEMORY_HEAPS],
) -> Result<[u32; 4], TerminationReason> {
    let mut remaining = *available;
    let mut total = 0u64;
    let mut types = [0u32; 4];
    for index in [SOURCE, DESTINATION, UPLOAD, READBACK] {
        let req = reqs[index];
        let ty = memory_type(index, req, memory, &remaining)?;
        total = total
            .checked_add(req.size)
            .ok_or(TerminationReason::InsufficientWork)?;
        if total > MAX_ALLOCATED {
            return Err(TerminationReason::InsufficientWork);
        }
        types[index] = ty;
        remaining[memory.memory_types[ty as usize].heap_index as usize] -= req.size;
    }
    Ok(types)
}

fn try_with_adaptive_capacity<T>(
    mut capacity: u32,
    mut attempt: impl FnMut(u32) -> Result<T, TerminationReason>,
) -> Result<(u32, T), TerminationReason> {
    if capacity == 0 {
        return Err(TerminationReason::Unsupported);
    }
    loop {
        match attempt(capacity) {
            Ok(value) => return Ok((capacity, value)),
            Err(TerminationReason::InsufficientWork) if capacity > 1 => {
                capacity /= 2;
            }
            Err(reason) => return Err(reason),
        }
    }
}

impl Buffers {
    pub(crate) fn new(ctx: &Device, max_capacity: u32) -> Result<Self, TerminationReason> {
        let (_, buffers) =
            try_with_adaptive_capacity(max_capacity, |capacity| Self::try_new(ctx, capacity))?;
        Ok(buffers)
    }

    fn create_slots(
        ctx: &Device,
        capacity: u32,
    ) -> Result<(Self, [vk::MemoryRequirements; 4]), TerminationReason> {
        use vk::BufferUsageFlags as Usage;
        let device = &ctx.handle;
        let mut buffers = Self {
            device: device.clone(),
            slots: Default::default(),
            capacity,
        };
        let usages = [
            Usage::TRANSFER_SRC,
            Usage::TRANSFER_DST | Usage::STORAGE_BUFFER,
            Usage::TRANSFER_SRC | Usage::TRANSFER_DST | Usage::STORAGE_BUFFER,
            Usage::TRANSFER_DST,
        ];
        let mut reqs = [vk::MemoryRequirements::default(); 4];
        for (index, usage) in usages.into_iter().enumerate() {
            let info = vk::BufferCreateInfo::default()
                .size(u64::from(capacity) * 4)
                .usage(usage)
                .sharing_mode(vk::SharingMode::EXCLUSIVE);
            let buffer = unsafe { device.create_buffer(&info, None) }.map_err(classify_vk)?;
            buffers.slots[index].buffer = buffer;
            reqs[index] = unsafe { device.get_buffer_memory_requirements(buffer) };
        }
        Ok((buffers, reqs))
    }

    #[cfg(test)]
    pub(crate) fn probe_heap_budget(
        ctx: &Device,
        capacity: u32,
    ) -> Result<[u64; vk::MAX_MEMORY_HEAPS], TerminationReason> {
        let (_buffers, reqs) = Self::create_slots(ctx, capacity)?;
        let types = plan_allocations(&reqs, &ctx.memory, &ctx.available)?;
        let mut needed = [0u64; vk::MAX_MEMORY_HEAPS];
        for index in [SOURCE, DESTINATION, UPLOAD, READBACK] {
            let heap = ctx.memory.memory_types[types[index] as usize].heap_index as usize;
            needed[heap] += reqs[index].size;
        }
        Ok(needed)
    }

    fn try_new(ctx: &Device, capacity: u32) -> Result<Self, TerminationReason> {
        let device = &ctx.handle;
        let (mut buffers, reqs) = Self::create_slots(ctx, capacity)?;

        // Charge actual allocation requirements, including alignment and shared heap use,
        // before allocating any Vulkan memory.
        let types = plan_allocations(&reqs, &ctx.memory, &ctx.available)?;
        for (index, slot) in buffers.slots.iter_mut().enumerate() {
            let ty = types[index];
            let mut dedicated = vk::MemoryDedicatedAllocateInfo::default().buffer(slot.buffer);
            let info = vk::MemoryAllocateInfo::default()
                .allocation_size(reqs[index].size)
                .memory_type_index(ty)
                .push_next(&mut dedicated);
            slot.memory = unsafe { device.allocate_memory(&info, None) }.map_err(classify_vk)?;
            unsafe { device.bind_buffer_memory(slot.buffer, slot.memory, 0) }
                .map_err(classify_vk)?;
            if matches!(index, UPLOAD | READBACK) {
                let raw = unsafe {
                    device.map_memory(slot.memory, 0, vk::WHOLE_SIZE, vk::MemoryMapFlags::empty())
                }
                .map_err(classify_vk)?;
                slot.mapped =
                    Some(NonNull::new(raw.cast::<u32>()).ok_or(TerminationReason::WorkerExit)?);
                slot.coherent = ctx.memory.memory_types[ty as usize]
                    .property_flags
                    .contains(vk::MemoryPropertyFlags::HOST_COHERENT);
            }
        }
        Ok(buffers)
    }

    pub(crate) fn capacity(&self) -> u32 {
        self.capacity
    }

    pub(crate) fn handle(&self, index: usize) -> vk::Buffer {
        self.slots[index].buffer
    }

    pub(crate) fn upload_words(&mut self, count: u32) -> &mut [u32] {
        assert!(count <= self.capacity);
        // This dedicated allocation is persistently mapped. The preceding submission retired
        // before the next batch is allowed to reuse any of its four buffers.
        unsafe {
            slice::from_raw_parts_mut(self.slots[UPLOAD].mapped.unwrap().as_ptr(), count as usize)
        }
    }

    pub(crate) fn readback_words(&self, count: u32) -> &[u32] {
        assert!(count <= self.capacity);
        // The caller has observed this submission's fence and invalidated any noncoherent map.
        unsafe {
            slice::from_raw_parts(
                self.slots[READBACK].mapped.unwrap().as_ptr(),
                count as usize,
            )
        }
    }

    #[cfg(test)]
    pub(crate) fn flip_readback_bit(&mut self, offset: u32) {
        assert!(offset < self.capacity);
        // Called only after the fence and invalidation, with exclusive access. The altered
        // batch terminates with DataMismatch and is never reused for another submission.
        unsafe {
            *self.slots[READBACK]
                .mapped
                .unwrap()
                .as_ptr()
                .add(offset as usize) ^= 1;
        }
    }

    fn range(&self, index: usize) -> vk::MappedMemoryRange<'_> {
        // Mapping the complete dedicated allocation makes offset zero and WHOLE_SIZE valid
        // even if the final partial batch ends inside a nonCoherentAtomSize interval.
        vk::MappedMemoryRange::default()
            .memory(self.slots[index].memory)
            .offset(0)
            .size(vk::WHOLE_SIZE)
    }

    pub(crate) fn flush(&self) -> Result<(), TerminationReason> {
        if !self.slots[UPLOAD].coherent {
            unsafe {
                self.device
                    .flush_mapped_memory_ranges(&[self.range(UPLOAD)])
            }
            .map_err(classify_vk)?;
        }
        Ok(())
    }

    pub(crate) fn invalidate(&self) -> Result<(), TerminationReason> {
        if !self.slots[READBACK].coherent {
            unsafe {
                self.device
                    .invalidate_mapped_memory_ranges(&[self.range(READBACK)])
            }
            .map_err(classify_vk)?;
        }
        Ok(())
    }
}

impl Drop for Buffers {
    fn drop(&mut self) {
        for slot in &self.slots {
            unsafe {
                if slot.mapped.is_some() {
                    self.device.unmap_memory(slot.memory);
                }
                self.device.destroy_buffer(slot.buffer, None);
                self.device.free_memory(slot.memory, None);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn different_memory_types_on_one_heap_share_one_budget() {
        use vk::MemoryPropertyFlags as Flags;
        let mut memory = vk::PhysicalDeviceMemoryProperties {
            memory_type_count: 2,
            memory_heap_count: 1,
            ..Default::default()
        };
        memory.memory_types[0].property_flags = Flags::DEVICE_LOCAL;
        memory.memory_types[1].property_flags = Flags::HOST_VISIBLE;
        let req = vk::MemoryRequirements {
            size: 32,
            alignment: 4,
            memory_type_bits: 3,
        };
        let mut remaining = [0; vk::MAX_MEMORY_HEAPS];
        remaining[0] = 64;
        for slot in [SOURCE, DESTINATION] {
            let index = memory_type(slot, req, &memory, &remaining).unwrap();
            remaining[memory.memory_types[index as usize].heap_index as usize] -= req.size;
        }
        assert_eq!(
            memory_type(UPLOAD, req, &memory, &remaining),
            Err(TerminationReason::InsufficientWork)
        );
        let only_local = vk::MemoryRequirements {
            memory_type_bits: 1,
            ..req
        };
        assert_eq!(
            memory_type(UPLOAD, only_local, &memory, &remaining),
            Err(TerminationReason::Unsupported)
        );
    }

    #[test]
    fn adaptive_capacity_shrinks_on_tight_heap_budget() {
        use vk::MemoryPropertyFlags as Flags;
        let mut memory = vk::PhysicalDeviceMemoryProperties {
            memory_type_count: 2,
            memory_heap_count: 1,
            ..Default::default()
        };
        memory.memory_types[0].property_flags = Flags::DEVICE_LOCAL;
        memory.memory_types[1].property_flags = Flags::HOST_VISIBLE | Flags::HOST_COHERENT;
        let mut available = [0; vk::MAX_MEMORY_HEAPS];
        available[0] = 64 * 1024;
        let mut tried = Vec::new();
        let (chosen, types) = try_with_adaptive_capacity(65_536, |cap| {
            tried.push(cap);
            let req = vk::MemoryRequirements {
                size: u64::from(cap) * 4,
                alignment: 4,
                memory_type_bits: 0b11,
            };
            plan_allocations(&[req; 4], &memory, &available)
        })
        .unwrap();
        assert_eq!(chosen, 4_096);
        assert_eq!(tried, [65_536, 32_768, 16_384, 8_192, 4_096]);
        assert_eq!(types, [1, 0, 0, 1]);
    }

    #[test]
    fn adaptive_capacity_shrinks_on_max_allocated_alignment_budget() {
        use vk::MemoryPropertyFlags as Flags;
        let mut memory = vk::PhysicalDeviceMemoryProperties {
            memory_type_count: 2,
            memory_heap_count: 2,
            ..Default::default()
        };
        memory.memory_types[0].property_flags = Flags::DEVICE_LOCAL;
        memory.memory_types[0].heap_index = 0;
        memory.memory_types[1].property_flags = Flags::HOST_VISIBLE | Flags::HOST_COHERENT;
        memory.memory_types[1].heap_index = 1;
        let mut available = [0; vk::MAX_MEMORY_HEAPS];
        available[0] = 1024 * 1024 * 1024;
        available[1] = 1024 * 1024 * 1024;

        let mut tried = Vec::new();
        let (chosen, types) = try_with_adaptive_capacity(65_536, |cap| {
            tried.push(cap);
            // Simulate a driver whose allocation alignment pushes 65,536 words past MAX_ALLOCATED
            // (4 * 3 MiB = 12 MiB > 8 MiB) while 32,768 words fits (4 * 2 MiB = 8 MiB).
            let aligned_size = if cap > 32_768 {
                3 * 1024 * 1024
            } else {
                2 * 1024 * 1024
            };
            let req = vk::MemoryRequirements {
                size: aligned_size,
                alignment: 4096,
                memory_type_bits: 0b11,
            };
            plan_allocations(&[req; 4], &memory, &available)
        })
        .unwrap();
        assert_eq!(chosen, 32_768);
        assert_eq!(tried, [65_536, 32_768]);
        assert_eq!(types, [1, 0, 0, 1]);
    }

    #[test]
    fn adaptive_capacity_aborts_immediately_on_unsupported_and_non_budget_errors() {
        use vk::MemoryPropertyFlags as Flags;
        let mut memory = vk::PhysicalDeviceMemoryProperties {
            memory_type_count: 1,
            memory_heap_count: 1,
            ..Default::default()
        };
        memory.memory_types[0].property_flags = Flags::DEVICE_LOCAL;
        let mut available = [0; vk::MAX_MEMORY_HEAPS];
        available[0] = 1024 * 1024 * 1024;

        // Even when total > MAX_ALLOCATED, missing HOST_VISIBLE must abort immediately as Unsupported.
        let mut attempts = 0;
        let result = try_with_adaptive_capacity(65_536, |cap| {
            attempts += 1;
            let req = vk::MemoryRequirements {
                size: (u64::from(cap) * 4).max(4 * 1024 * 1024),
                alignment: 4,
                memory_type_bits: 0b1,
            };
            plan_allocations(&[req; 4], &memory, &available)
        });
        assert_eq!(result, Err(TerminationReason::Unsupported));
        assert_eq!(attempts, 1);

        for terminal in [
            TerminationReason::OutOfMemory,
            TerminationReason::DeviceLost,
            TerminationReason::WorkerExit,
        ] {
            let mut calls = 0;
            let res: Result<(u32, ()), _> = try_with_adaptive_capacity(65_536, |_| {
                calls += 1;
                Err(terminal)
            });
            assert_eq!(res, Err(terminal));
            assert_eq!(calls, 1);
        }

        // Exhausted budget at capacity == 1 terminates with InsufficientWork.
        let mut tried = Vec::new();
        let exhausted: Result<(u32, ()), _> = try_with_adaptive_capacity(4, |cap| {
            tried.push(cap);
            Err(TerminationReason::InsufficientWork)
        });
        assert_eq!(exhausted, Err(TerminationReason::InsufficientWork));
        assert_eq!(tried, [4, 2, 1]);

        let zero_calls = std::cell::Cell::new(0);
        let zero: Result<(u32, ()), _> = try_with_adaptive_capacity(0, |_| {
            zero_calls.set(zero_calls.get() + 1);
            Ok(())
        });
        assert_eq!(zero, Err(TerminationReason::Unsupported));
        assert_eq!(zero_calls.get(), 0);
    }
}
