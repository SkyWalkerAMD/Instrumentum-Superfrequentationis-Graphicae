use std::{
    io::Cursor,
    time::{Duration, Instant},
};

use ash::vk;
use isg_protocol::v04::{
    BandwidthSample, BandwidthTimeBasis, StressPlan, StressWorkload, TerminationReason,
};

pub(crate) use crate::device::Target;
use crate::{
    buffers::{Buffers, DESTINATION, READBACK, SOURCE, UPLOAD},
    device::Device,
    fence::{classify_vk, poll_fence},
    job::Outcome,
    reference::{error_count, fill_input},
};

pub(crate) const MAX_BATCH_WORDS: u32 = 65_536;
const GROUP_SIZE: u32 = 64;
const SHADER: &[u8] = include_bytes!("../shaders/stress.spv");

// Buffers must be dropped before their owning logical device. Other Vulkan child handles
// are destroyed in Resources::drop, including those created during partial initialization.
struct Resources {
    buffers: Buffers,
    device: Device,
    capacity: u32,
    pool: vk::CommandPool,
    command: vk::CommandBuffer,
    fence: vk::Fence,
    descriptors: vk::DescriptorPool,
    set_layout: vk::DescriptorSetLayout,
    set: vk::DescriptorSet,
    layout: vk::PipelineLayout,
    pipeline: vk::Pipeline,
    queries: vk::QueryPool,
    pending: bool,
}

impl Resources {
    fn new(device: Device, plan: &StressPlan) -> Result<Self, TerminationReason> {
        let capacity = plan.expected_min_work.min(u64::from(MAX_BATCH_WORDS)) as u32;
        let capacity = capacity.min(device.max_storage_range / 4);
        if capacity == 0 {
            return Err(TerminationReason::Unsupported);
        }
        let buffers = Buffers::new(&device, capacity)?;
        let mut state = Self {
            device,
            buffers,
            capacity,
            pool: vk::CommandPool::null(),
            command: vk::CommandBuffer::null(),
            fence: vk::Fence::null(),
            descriptors: vk::DescriptorPool::null(),
            set_layout: vk::DescriptorSetLayout::null(),
            set: vk::DescriptorSet::null(),
            layout: vk::PipelineLayout::null(),
            pipeline: vk::Pipeline::null(),
            queries: vk::QueryPool::null(),
            pending: false,
        };
        state.create_pipeline()?;
        state.create_submission_objects(plan.workload)?;
        Ok(state)
    }

    fn create_pipeline(&mut self) -> Result<(), TerminationReason> {
        let device = &self.device.handle;
        let bindings = [0, 1].map(|binding| {
            vk::DescriptorSetLayoutBinding::default()
                .binding(binding)
                .descriptor_count(1)
                .descriptor_type(vk::DescriptorType::STORAGE_BUFFER)
                .stage_flags(vk::ShaderStageFlags::COMPUTE)
        });
        let info = vk::DescriptorSetLayoutCreateInfo::default().bindings(&bindings);
        self.set_layout =
            unsafe { device.create_descriptor_set_layout(&info, None) }.map_err(classify_vk)?;
        let sets = [self.set_layout];
        let ranges = [vk::PushConstantRange::default()
            .stage_flags(vk::ShaderStageFlags::COMPUTE)
            .size(8)];
        let info = vk::PipelineLayoutCreateInfo::default()
            .set_layouts(&sets)
            .push_constant_ranges(&ranges);
        self.layout = unsafe { device.create_pipeline_layout(&info, None) }.map_err(classify_vk)?;

        let words = ash::util::read_spv(&mut Cursor::new(SHADER))
            .map_err(|_| TerminationReason::WorkerExit)?;
        let info = vk::ShaderModuleCreateInfo::default().code(&words);
        let shader = unsafe { device.create_shader_module(&info, None) }.map_err(classify_vk)?;
        let stage = vk::PipelineShaderStageCreateInfo::default()
            .stage(vk::ShaderStageFlags::COMPUTE)
            .module(shader)
            .name(c"main");
        let create = [vk::ComputePipelineCreateInfo::default()
            .stage(stage)
            .layout(self.layout)];
        let result =
            unsafe { device.create_compute_pipelines(vk::PipelineCache::null(), &create, None) };
        unsafe { device.destroy_shader_module(shader, None) };
        self.pipeline = match result {
            Ok(handles) => handles[0],
            Err((handles, error)) => {
                for handle in handles {
                    unsafe { device.destroy_pipeline(handle, None) };
                }
                return Err(classify_vk(error));
            }
        };
        let sizes = [vk::DescriptorPoolSize::default()
            .ty(vk::DescriptorType::STORAGE_BUFFER)
            .descriptor_count(2)];
        let info = vk::DescriptorPoolCreateInfo::default()
            .max_sets(1)
            .pool_sizes(&sizes);
        self.descriptors =
            unsafe { device.create_descriptor_pool(&info, None) }.map_err(classify_vk)?;
        let info = vk::DescriptorSetAllocateInfo::default()
            .descriptor_pool(self.descriptors)
            .set_layouts(&sets);
        self.set = unsafe { device.allocate_descriptor_sets(&info) }.map_err(classify_vk)?[0];
        let buffers = [SOURCE, DESTINATION].map(|i| {
            vk::DescriptorBufferInfo::default()
                .buffer(self.buffers.handle(i))
                .range(u64::from(self.capacity) * 4)
        });
        for (binding, buffer) in buffers.iter().enumerate() {
            let write = vk::WriteDescriptorSet::default()
                .dst_set(self.set)
                .dst_binding(binding as u32)
                .descriptor_type(vk::DescriptorType::STORAGE_BUFFER)
                .buffer_info(std::slice::from_ref(buffer));
            unsafe { device.update_descriptor_sets(&[write], &[]) };
        }
        Ok(())
    }

    fn create_submission_objects(
        &mut self,
        workload: StressWorkload,
    ) -> Result<(), TerminationReason> {
        let device = &self.device.handle;
        let info = vk::CommandPoolCreateInfo::default()
            .queue_family_index(self.device.family)
            .flags(vk::CommandPoolCreateFlags::RESET_COMMAND_BUFFER);
        self.pool = unsafe { device.create_command_pool(&info, None) }.map_err(classify_vk)?;
        let info = vk::CommandBufferAllocateInfo::default()
            .command_pool(self.pool)
            .level(vk::CommandBufferLevel::PRIMARY)
            .command_buffer_count(1);
        self.command = unsafe { device.allocate_command_buffers(&info) }.map_err(classify_vk)?[0];
        self.fence = unsafe { device.create_fence(&vk::FenceCreateInfo::default(), None) }
            .map_err(classify_vk)?;
        if workload == StressWorkload::Vram
            && (1..=64).contains(&self.device.timestamp_bits)
            && self.device.timestamp_period.is_finite()
            && self.device.timestamp_period > 0.0
        {
            let info = vk::QueryPoolCreateInfo::default()
                .query_type(vk::QueryType::TIMESTAMP)
                .query_count(2);
            self.queries = unsafe { device.create_query_pool(&info, None) }.map_err(classify_vk)?;
        }
        Ok(())
    }

    fn barrier(
        &self,
        from: vk::PipelineStageFlags,
        to: vk::PipelineStageFlags,
        writes: vk::AccessFlags,
        reads: vk::AccessFlags,
    ) {
        let barrier = vk::MemoryBarrier::default()
            .src_access_mask(writes)
            .dst_access_mask(reads);
        unsafe {
            self.device.handle.cmd_pipeline_barrier(
                self.command,
                from,
                to,
                vk::DependencyFlags::empty(),
                &[barrier],
                &[],
                &[],
            );
        }
    }

    fn record(&self, count: u32, workload: StressWorkload) -> Result<(), TerminationReason> {
        use vk::{AccessFlags as Access, PipelineStageFlags as Stage};
        let device = &self.device.handle;
        let cmd = self.command;
        let bytes = u64::from(count) * 4;
        let region = [vk::BufferCopy::default().size(bytes)];
        let input = self.buffers.handle(SOURCE);
        let output = self.buffers.handle(DESTINATION);
        let mut push = [0u8; 8];
        push[..4].copy_from_slice(&count.to_ne_bytes());
        push[4..]
            .copy_from_slice(&u32::from(workload == StressWorkload::Interconnect).to_ne_bytes());
        unsafe {
            device.reset_fences(&[self.fence]).map_err(classify_vk)?;
            device
                .reset_command_buffer(cmd, vk::CommandBufferResetFlags::empty())
                .map_err(classify_vk)?;
            let begin = vk::CommandBufferBeginInfo::default()
                .flags(vk::CommandBufferUsageFlags::ONE_TIME_SUBMIT);
            device
                .begin_command_buffer(cmd, &begin)
                .map_err(classify_vk)?;
            if self.queries != vk::QueryPool::null() {
                device.cmd_reset_query_pool(cmd, self.queries, 0, 2);
            }
            self.barrier(
                Stage::HOST,
                Stage::TRANSFER,
                Access::HOST_WRITE,
                Access::TRANSFER_READ,
            );
            device.cmd_copy_buffer(cmd, self.buffers.handle(UPLOAD), input, &region);
            device.cmd_fill_buffer(cmd, output, 0, bytes, 0x5a73_19ce);
            self.barrier(
                Stage::TRANSFER,
                Stage::ALL_COMMANDS,
                Access::TRANSFER_WRITE,
                Access::SHADER_READ | Access::SHADER_WRITE,
            );
            device.cmd_bind_pipeline(cmd, vk::PipelineBindPoint::COMPUTE, self.pipeline);
            device.cmd_bind_descriptor_sets(
                cmd,
                vk::PipelineBindPoint::COMPUTE,
                self.layout,
                0,
                &[self.set],
                &[],
            );
            device.cmd_push_constants(cmd, self.layout, vk::ShaderStageFlags::COMPUTE, 0, &push);
            if self.queries != vk::QueryPool::null() {
                device.cmd_write_timestamp(cmd, Stage::TOP_OF_PIPE, self.queries, 0);
                self.barrier(
                    Stage::ALL_COMMANDS,
                    Stage::COMPUTE_SHADER,
                    Access::empty(),
                    Access::empty(),
                );
            }
            device.cmd_dispatch(cmd, count.div_ceil(GROUP_SIZE), 1, 1);
            if self.queries != vk::QueryPool::null() {
                device.cmd_write_timestamp(cmd, Stage::BOTTOM_OF_PIPE, self.queries, 1);
            }
            self.barrier(
                Stage::ALL_COMMANDS,
                Stage::TRANSFER,
                Access::SHADER_WRITE,
                Access::TRANSFER_READ,
            );
            device.cmd_copy_buffer(cmd, output, self.buffers.handle(READBACK), &region);
            self.barrier(
                Stage::TRANSFER,
                Stage::HOST,
                Access::TRANSFER_WRITE,
                Access::HOST_READ,
            );
            device.end_command_buffer(cmd).map_err(classify_vk)
        }
    }

    fn gpu_interval(&self, host_window: Duration) -> Result<Option<u64>, TerminationReason> {
        if self.queries == vk::QueryPool::null() {
            return Ok(None);
        }
        let mut ticks = [0u64; 2];
        match unsafe {
            self.device.handle.get_query_pool_results(
                self.queries,
                0,
                &mut ticks,
                vk::QueryResultFlags::TYPE_64,
            )
        } {
            Ok(()) => Ok(timestamp_ns(
                ticks,
                self.device.timestamp_bits,
                self.device.timestamp_period,
                host_window,
            )),
            Err(vk::Result::NOT_READY) => Ok(None),
            Err(error) => Err(classify_vk(error)),
        }
    }
}

impl Drop for Resources {
    fn drop(&mut self) {
        let device = &self.device.handle;
        unsafe {
            device.destroy_fence(self.fence, None);
            device.destroy_command_pool(self.pool, None);
            device.destroy_query_pool(self.queries, None);
            device.destroy_descriptor_pool(self.descriptors, None);
            device.destroy_pipeline(self.pipeline, None);
            device.destroy_pipeline_layout(self.layout, None);
            device.destroy_descriptor_set_layout(self.set_layout, None);
        }
    }
}

fn timestamp_ns(ticks: [u64; 2], bits: u32, period: f32, host_window: Duration) -> Option<u64> {
    if !(1..=64).contains(&bits) || !period.is_finite() || period <= 0.0 {
        return None;
    }
    let period = f64::from(period);
    // A host bracket long enough for a full counter period cannot disambiguate multiple wraps.
    if host_window.as_nanos() as f64 >= 2.0_f64.powi(bits as i32) * period {
        return None;
    }
    let mask = u64::MAX >> (64 - bits);
    let elapsed = ((ticks[1].wrapping_sub(ticks[0]) & mask) as f64 * period).round();
    (elapsed >= 1.0 && elapsed < u64::MAX as f64).then_some(elapsed as u64)
}

pub(crate) struct Vulkan {
    state: Option<Resources>,
    plan: StressPlan,
    #[cfg(test)]
    fault_index: Option<u64>,
}

impl Vulkan {
    pub(crate) fn open(plan: &StressPlan, target: Target<'_>) -> Result<Self, TerminationReason> {
        plan.validate()
            .map_err(|_| TerminationReason::ProtocolError)?;
        if plan.require_sim
            || matches!(target, Target::Physical(binding) if binding != &plan.binding)
        {
            return Err(TerminationReason::Unsupported);
        }
        Ok(Self {
            state: Some(Resources::new(Device::open(target)?, plan)?),
            plan: plan.clone(),
            #[cfg(test)]
            fault_index: None,
        })
    }

    #[cfg(test)]
    pub(crate) fn inject_readback_bit_error(&mut self, index: u64) {
        self.fault_index = Some(index);
    }

    pub(crate) fn device_name(&self) -> &str {
        &self.state.as_ref().unwrap().device.name
    }

    pub(crate) fn execute(
        mut self,
        plan: &StressPlan,
        deadline: Instant,
        mut control: impl FnMut() -> Option<TerminationReason>,
        mut progress: impl FnMut(u64, u64) -> bool,
    ) -> Outcome {
        if plan != &self.plan {
            return Outcome::empty(TerminationReason::ProtocolError);
        }
        let state = self.state.as_mut().unwrap();
        let mut result = Outcome::empty(TerminationReason::InsufficientWork);
        let mut measured = Some(0u64);
        let run = (|| {
            while result.completed_work < plan.expected_min_work {
                check_control(deadline, &mut control)?;
                let first = result.completed_work as u32;
                let count = (plan.expected_min_work - result.completed_work)
                    .min(u64::from(state.capacity)) as u32;
                fill_input(plan.seed, first, state.buffers.upload_words(count));
                state.buffers.flush()?;
                state.record(count, plan.workload)?;
                check_control(deadline, &mut control)?;
                let commands = [state.command];
                let submits = [vk::SubmitInfo::default().command_buffers(&commands)];
                let device = &state.device.handle;
                let start = Instant::now();
                // An error from the driver cannot prove that a submission retired.
                state.pending = true;
                unsafe { device.queue_submit(state.device.queue, &submits, state.fence) }
                    .map_err(classify_vk)?;
                result.submitted_batches += 1;
                let mut stop_request = None;
                let fence = poll_fence(
                    deadline,
                    || {
                        stop_request = control();
                        stop_request.is_some()
                    },
                    |ns| unsafe { device.wait_for_fences(&[state.fence], true, ns) },
                );
                if let Err(stop) = fence {
                    // One nonblocking status query may establish retirement during cancellation.
                    let retired = stop.retired
                        || (stop.reason != TerminationReason::DeviceLost
                            && unsafe { device.get_fence_status(state.fence) } == Ok(true));
                    state.pending = !retired;
                    result.retired_batches += u64::from(retired);
                    return Err(if stop.reason == TerminationReason::Cancelled {
                        stop_request.unwrap_or(stop.reason)
                    } else {
                        stop.reason
                    });
                }
                state.pending = false;
                result.retired_batches += 1;
                state.buffers.invalidate()?;
                let host_window = start.elapsed();
                #[cfg(test)]
                if let Some(offset) = self
                    .fault_index
                    .and_then(|index| index.checked_sub(result.completed_work))
                    .filter(|offset| *offset < u64::from(count))
                {
                    state.buffers.flip_readback_bit(offset as u32);
                }
                let errors = error_count(
                    plan.workload,
                    plan.seed,
                    first,
                    state.buffers.readback_words(count),
                );
                result.completed_work += u64::from(count);
                result.data_errors += errors;
                let reported = progress(result.completed_work, result.data_errors);
                if errors != 0 {
                    return Err(TerminationReason::DataMismatch);
                }
                if !reported {
                    return Err(TerminationReason::WorkerExit);
                }
                let duration = match plan.workload {
                    StressWorkload::Vram => state.gpu_interval(host_window)?,
                    StressWorkload::Interconnect => u64::try_from(host_window.as_nanos())
                        .ok()
                        .filter(|n| *n > 0),
                };
                measured = measured
                    .zip(duration)
                    .and_then(|(sum, ns)| sum.checked_add(ns));
            }
            check_control(deadline, &mut control)
        })();
        result.reason = run.err().unwrap_or(TerminationReason::Completed);
        result.abandon_driver = state.pending;
        if result.reason == TerminationReason::Completed {
            let basis = match plan.workload {
                StressWorkload::Vram => BandwidthTimeBasis::DeviceTimestamp,
                StressWorkload::Interconnect => BandwidthTimeBasis::HostRoundTrip,
            };
            result.measurement = measured.filter(|ns| *ns > 0).and_then(|elapsed_ns| {
                Some(BandwidthSample {
                    bytes: plan.workload.bytes_for_work(result.completed_work)?,
                    elapsed_ns,
                    time_basis: basis,
                })
            });
        }
        result
    }
}

impl Drop for Vulkan {
    fn drop(&mut self) {
        if self.state.as_ref().is_some_and(|state| state.pending) {
            // The one-job process exits immediately after reporting this condition. Keep the
            // loader, device, command buffer and memory alive until the kernel reaps the process.
            std::mem::forget(self.state.take());
        }
    }
}

fn check_control(
    deadline: Instant,
    control: &mut impl FnMut() -> Option<TerminationReason>,
) -> Result<(), TerminationReason> {
    if Instant::now() >= deadline {
        Err(TerminationReason::TimedOut)
    } else {
        control().map_or(Ok(()), Err)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn timestamp_wrap_requires_an_unambiguous_bracket() {
        let window = Duration::from_nanos(12);
        assert_eq!(timestamp_ns([253, 2], 8, 1.0, window), Some(5));
        assert_eq!(
            timestamp_ns([253, 2], 8, 1.0, Duration::from_nanos(256)),
            None
        );
        assert_eq!(timestamp_ns([0, 0], 64, 1.0, window), None);
        assert_eq!(timestamp_ns([0, 1], 0, 1.0, window), None);
    }
}
