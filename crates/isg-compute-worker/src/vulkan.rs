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
const SOFTWARE_MAX_BATCH_WORDS: u32 = MAX_BATCH_WORDS;
const GROUP_SIZE: u32 = 64;
const SHADER: &[u8] = include_bytes!("../shaders/stress.spv");
const QUERY_FLAGS: vk::QueryResultFlags = vk::QueryResultFlags::from_raw(
    vk::QueryResultFlags::TYPE_64.as_raw() | vk::QueryResultFlags::WAIT.as_raw(),
);

pub(crate) fn max_batch_words(target: Target<'_>) -> u32 {
    match target {
        Target::Software => SOFTWARE_MAX_BATCH_WORDS,
        Target::Physical(_) => MAX_BATCH_WORDS,
    }
}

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
    fn new(device: Device, plan: &StressPlan, max_batch: u32) -> Result<Self, TerminationReason> {
        let requested = plan.expected_min_work.min(u64::from(max_batch)) as u32;
        let requested = requested.min(device.max_storage_range / 4);
        if requested == 0 {
            return Err(TerminationReason::Unsupported);
        }
        let buffers = Buffers::new(&device, requested)?;
        let capacity = buffers.capacity();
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

    fn gpu_ticks(&self, host_window: Duration) -> Result<Option<u64>, TerminationReason> {
        if self.queries == vk::QueryPool::null() {
            return Ok(None);
        }
        let mut ticks = [0u64; 2];
        match unsafe {
            self.device
                .handle
                .get_query_pool_results(self.queries, 0, &mut ticks, QUERY_FLAGS)
        } {
            Ok(()) => Ok(timestamp_ticks(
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

fn timestamp_ticks(ticks: [u64; 2], bits: u32, period: f32, host_window: Duration) -> Option<u64> {
    if !(1..=64).contains(&bits) || !period.is_finite() || period <= 0.0 {
        return None;
    }
    let period = f64::from(period);
    // A host bracket long enough for a full counter period cannot disambiguate multiple wraps.
    if host_window.as_nanos() as f64 >= 2.0_f64.powi(bits as i32) * period {
        return None;
    }
    let mask = u64::MAX >> (64 - bits);
    Some(ticks[1].wrapping_sub(ticks[0]) & mask)
}

fn ticks_to_ns(total_ticks: u128, period: f32) -> Option<u64> {
    if total_ticks == 0 || !period.is_finite() || period <= 0.0 {
        return None;
    }
    let elapsed = (total_ticks as f64 * f64::from(period)).round();
    (elapsed.is_finite() && elapsed >= 1.0 && elapsed < u64::MAX as f64).then_some(elapsed as u64)
}

fn accumulate_ticks(total: Option<u128>, batch: Option<u64>) -> Option<u128> {
    total
        .zip(batch)
        .and_then(|(sum, ticks)| sum.checked_add(u128::from(ticks)))
}

fn accumulate_host_ns(total: Option<u64>, batch: Option<u64>) -> Option<u64> {
    total.zip(batch).and_then(|(sum, ns)| sum.checked_add(ns))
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
            state: Some(Resources::new(
                Device::open(target)?,
                plan,
                max_batch_words(target),
            )?),
            plan: plan.clone(),
            #[cfg(test)]
            fault_index: None,
        })
    }

    #[cfg(test)]
    pub(crate) fn from_device(
        device: Device,
        plan: &StressPlan,
        target: Target<'_>,
    ) -> Result<Self, TerminationReason> {
        plan.validate()
            .map_err(|_| TerminationReason::ProtocolError)?;
        if plan.require_sim
            || matches!(target, Target::Physical(binding) if binding != &plan.binding)
        {
            return Err(TerminationReason::Unsupported);
        }
        Ok(Self {
            state: Some(Resources::new(device, plan, max_batch_words(target))?),
            plan: plan.clone(),
            fault_index: None,
        })
    }

    #[cfg(test)]
    pub(crate) fn batch_capacity(&self) -> u32 {
        self.state.as_ref().unwrap().capacity
    }

    #[cfg(test)]
    pub(crate) fn inject_readback_bit_error(&mut self, index: u64) {
        self.fault_index = Some(index);
    }

    pub(crate) fn device_name(&self) -> &str {
        &self.state.as_ref().unwrap().device.name
    }

    pub(crate) fn supports_timestamps(&self) -> bool {
        let device = &self.state.as_ref().unwrap().device;
        (1..=64).contains(&device.timestamp_bits)
            && device.timestamp_period.is_finite()
            && device.timestamp_period > 0.0
    }

    pub(crate) fn execute(
        self,
        plan: &StressPlan,
        deadline: Instant,
        control: impl FnMut() -> Option<TerminationReason>,
        progress: impl FnMut(u64, u64) -> bool,
    ) -> Outcome {
        self.execute_with_clock(plan, deadline, control, progress, Instant::now)
    }

    fn execute_with_clock(
        mut self,
        plan: &StressPlan,
        deadline: Instant,
        mut control: impl FnMut() -> Option<TerminationReason>,
        mut progress: impl FnMut(u64, u64) -> bool,
        mut now: impl FnMut() -> Instant,
    ) -> Outcome {
        if plan != &self.plan {
            return Outcome::empty(TerminationReason::ProtocolError);
        }
        let state = self.state.as_mut().unwrap();
        let mut result = Outcome::empty(TerminationReason::InsufficientWork);
        let mut measured_ticks = Some(0u128);
        let mut measured_host_ns = Some(0u64);
        let run = (|| {
            while result.completed_work < plan.expected_min_work {
                check_control(deadline, &mut control, &mut now)?;
                let first = result.completed_work as u32;
                let count = (plan.expected_min_work - result.completed_work)
                    .min(u64::from(state.capacity)) as u32;
                fill_input(plan.seed, first, state.buffers.upload_words(count));
                state.buffers.flush()?;
                state.record(count, plan.workload)?;
                check_control(deadline, &mut control, &mut now)?;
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
                match plan.workload {
                    StressWorkload::Vram => {
                        measured_ticks =
                            accumulate_ticks(measured_ticks, state.gpu_ticks(host_window)?);
                    }
                    StressWorkload::Interconnect => {
                        measured_host_ns = accumulate_host_ns(
                            measured_host_ns,
                            u64::try_from(host_window.as_nanos()).ok(),
                        );
                    }
                }
            }
            check_control(deadline, &mut control, &mut now)
        })();
        result.reason = run.err().unwrap_or(TerminationReason::Completed);
        result.abandon_driver = state.pending;
        if result.reason == TerminationReason::Completed {
            let (elapsed_ns, basis) = match plan.workload {
                StressWorkload::Vram => (
                    measured_ticks
                        .and_then(|ticks| ticks_to_ns(ticks, state.device.timestamp_period)),
                    BandwidthTimeBasis::DeviceTimestamp,
                ),
                StressWorkload::Interconnect => (
                    measured_host_ns.filter(|ns| *ns > 0),
                    BandwidthTimeBasis::HostRoundTrip,
                ),
            };
            result.measurement = elapsed_ns.and_then(|elapsed_ns| {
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
    now: &mut impl FnMut() -> Instant,
) -> Result<(), TerminationReason> {
    if now() >= deadline {
        Err(TerminationReason::TimedOut)
    } else {
        control().map_or(Ok(()), Err)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn query_flags_include_64_bit_and_wait() {
        assert!(QUERY_FLAGS.contains(vk::QueryResultFlags::TYPE_64));
        assert!(QUERY_FLAGS.contains(vk::QueryResultFlags::WAIT));
        assert_eq!(
            QUERY_FLAGS.as_raw(),
            (vk::QueryResultFlags::TYPE_64 | vk::QueryResultFlags::WAIT).as_raw()
        );
    }

    #[test]
    fn timestamp_ticks_handles_wrap_zero_and_invalid_inputs() {
        let window = Duration::from_nanos(12);
        assert_eq!(timestamp_ticks([253, 2], 8, 1.0, window), Some(5));
        assert_eq!(timestamp_ticks([u64::MAX - 2, 2], 64, 1.0, window), Some(5));
        assert_eq!(
            timestamp_ticks([253, 2], 8, 1.0, Duration::from_nanos(256)),
            None
        );
        // Sub-period tiny tail batches (such as 3 words) may legitimately report 0 ticks.
        assert_eq!(timestamp_ticks([42, 42], 64, 1000.0, window), Some(0));
        assert_eq!(timestamp_ticks([0, 0], 64, 1.0, window), Some(0));
        assert_eq!(timestamp_ticks([0, 1], 0, 1.0, window), None);
        assert_eq!(timestamp_ticks([0, 1], 65, 1.0, window), None);
        assert_eq!(timestamp_ticks([0, 1], 64, 0.0, window), None);
        assert_eq!(timestamp_ticks([0, 1], 64, -1.0, window), None);
        assert_eq!(timestamp_ticks([0, 1], 64, f32::NAN, window), None);
        assert_eq!(timestamp_ticks([0, 1], 64, f32::INFINITY, window), None);
    }

    #[test]
    fn ticks_to_ns_rejects_zero_and_invalid_periods_and_converts_once() {
        assert_eq!(ticks_to_ns(0, 1.0), None);
        assert_eq!(ticks_to_ns(1, 0.4), None);
        assert_eq!(ticks_to_ns(1, 0.6), Some(1));
        assert_eq!(ticks_to_ns(500, 10.416_667), Some(5208));
        // Converting once at run end avoids per-batch float rounding drift.
        assert_eq!(ticks_to_ns(100, 10.4), Some(1040));
        assert_eq!(ticks_to_ns(10, 0.0), None);
        assert_eq!(ticks_to_ns(10, -2.0), None);
        assert_eq!(ticks_to_ns(10, f32::NAN), None);
        assert_eq!(ticks_to_ns(10, f32::INFINITY), None);
        assert_eq!(ticks_to_ns(u128::MAX, 1.0), None);
    }

    #[test]
    fn multi_batch_accumulation_accepts_zero_tail_and_poisons_on_none() {
        let mut total = Some(0u128);
        for batch in [Some(500), Some(0)] {
            total = accumulate_ticks(total, batch);
        }
        assert_eq!(total, Some(500));
        assert_eq!(
            total.and_then(|ticks| ticks_to_ns(ticks, 10.416_667)),
            Some(5208)
        );

        let all_zero = accumulate_ticks(Some(0), Some(0));
        assert_eq!(all_zero, Some(0));
        assert_eq!(all_zero.and_then(|ticks| ticks_to_ns(ticks, 1.0)), None);

        let poisoned = accumulate_ticks(accumulate_ticks(Some(0), Some(500)), None);
        assert_eq!(poisoned, None);
        assert_eq!(accumulate_ticks(poisoned, Some(100)), None);
        assert_eq!(accumulate_ticks(Some(u128::MAX), Some(1)), None);

        let host_with_zero_tail =
            accumulate_host_ns(accumulate_host_ns(Some(0), Some(5_000)), Some(0));
        assert_eq!(host_with_zero_tail.filter(|ns| *ns > 0), Some(5_000));
        let host_all_zero = accumulate_host_ns(Some(0), Some(0));
        assert_eq!(host_all_zero.filter(|ns| *ns > 0), None);
        assert_eq!(accumulate_host_ns(Some(5_000), None), None);
        assert_eq!(accumulate_host_ns(Some(u64::MAX), Some(1)), None);
    }

    #[test]
    fn software_target_preserves_65536_batch_cap() {
        assert_eq!(max_batch_words(Target::Software), 65_536);
    }

    fn software_plan(workload: StressWorkload, words: u64) -> StressPlan {
        use isg_protocol::v04::{GpuBinding, GpuVendor};
        StressPlan {
            binding: GpuBinding {
                bdf: "ffff:ff:1f.7".parse().expect("valid placeholder BDF"),
                uuid: None,
                generation: 1,
                vendor: GpuVendor::Amd,
            },
            workload,
            expected_min_work: words,
            timeout_ms: 120_000,
            seed: 0x6a09_e667,
            require_sim: false,
        }
    }

    #[test]
    #[ignore = "requires a software Vulkan ICD"]
    fn software_lavapipe_mid_run_cancel() {
        use std::cell::Cell;

        for workload in [StressWorkload::Vram, StressWorkload::Interconnect] {
            let plan = software_plan(workload, 65_539);
            let deadline = Instant::now() + Duration::from_millis(plan.timeout_ms);
            let device = Vulkan::open(&plan, Target::Software).expect("open software Vulkan");
            let cancel = Cell::new(false);
            let mut progress = Vec::new();
            let outcome = device.execute(
                &plan,
                deadline,
                || cancel.get().then_some(TerminationReason::Cancelled),
                |completed, errors| {
                    progress.push((completed, errors));
                    if completed >= 65_536 {
                        cancel.set(true);
                    }
                    true
                },
            );
            assert_eq!(outcome.reason, TerminationReason::Cancelled);
            assert_eq!(outcome.completed_work, 65_536);
            assert_eq!(outcome.data_errors, 0);
            assert_eq!(outcome.submitted_batches, 1);
            assert_eq!(outcome.retired_batches, 1);
            assert_eq!(outcome.measurement, None);
            assert!(!outcome.abandon_driver);
            assert_eq!(progress, [(65_536, 0)]);
        }
    }

    #[test]
    #[ignore = "requires a software Vulkan ICD"]
    fn software_lavapipe_timeout_pre_start_and_mid_run() {
        use std::cell::Cell;

        let plan = software_plan(StressWorkload::Vram, 65_539);

        // Pre-start expired deadline aborts before submitting any batch.
        let device = Vulkan::open(&plan, Target::Software).expect("open software Vulkan");
        let expired = Instant::now()
            .checked_sub(Duration::from_millis(1))
            .unwrap_or_else(Instant::now);
        let mut pre_progress = Vec::new();
        let pre = device.execute(
            &plan,
            expired,
            || None,
            |completed, errors| {
                pre_progress.push((completed, errors));
                true
            },
        );
        assert_eq!(pre.reason, TerminationReason::TimedOut);
        assert_eq!(pre.completed_work, 0);
        assert_eq!(pre.data_errors, 0);
        assert_eq!(pre.submitted_batches, 0);
        assert_eq!(pre.retired_batches, 0);
        assert_eq!(pre.measurement, None);
        assert!(!pre.abandon_driver);
        assert!(pre_progress.is_empty());

        // Mid-run timeout signaled through control (matching transport::run_job) preserves batch 1.
        let device = Vulkan::open(&plan, Target::Software).expect("open software Vulkan");
        let timed_out = Cell::new(false);
        let mut ctrl_progress = Vec::new();
        let mid_ctrl = device.execute(
            &plan,
            Instant::now() + Duration::from_millis(plan.timeout_ms),
            || timed_out.get().then_some(TerminationReason::TimedOut),
            |completed, errors| {
                ctrl_progress.push((completed, errors));
                if completed >= 65_536 {
                    timed_out.set(true);
                }
                true
            },
        );
        assert_eq!(mid_ctrl.reason, TerminationReason::TimedOut);
        assert_eq!(mid_ctrl.completed_work, 65_536);
        assert_eq!(mid_ctrl.data_errors, 0);
        assert_eq!(mid_ctrl.submitted_batches, 1);
        assert_eq!(mid_ctrl.retired_batches, 1);
        assert_eq!(mid_ctrl.measurement, None);
        assert!(!mid_ctrl.abandon_driver);
        assert_eq!(ctrl_progress, [(65_536, 0)]);

        // Mid-run deadline expiration via clock boundary between batch 1 and batch 2.
        let device = Vulkan::open(&plan, Target::Software).expect("open software Vulkan");
        let start = Instant::now();
        let deadline = start + Duration::from_millis(plan.timeout_ms);
        let expired_after_batch1 = Cell::new(false);
        let mut clock_progress = Vec::new();
        let mid_clock = device.execute_with_clock(
            &plan,
            deadline,
            || None,
            |completed, errors| {
                clock_progress.push((completed, errors));
                if completed >= 65_536 {
                    expired_after_batch1.set(true);
                }
                true
            },
            || {
                if expired_after_batch1.get() {
                    deadline + Duration::from_millis(1)
                } else {
                    start
                }
            },
        );
        assert_eq!(mid_clock.reason, TerminationReason::TimedOut);
        assert_eq!(mid_clock.completed_work, 65_536);
        assert_eq!(mid_clock.data_errors, 0);
        assert_eq!(mid_clock.submitted_batches, 1);
        assert_eq!(mid_clock.retired_batches, 1);
        assert_eq!(mid_clock.measurement, None);
        assert!(!mid_clock.abandon_driver);
        assert_eq!(clock_progress, [(65_536, 0)]);
    }

    #[test]
    #[ignore = "requires a software Vulkan ICD"]
    fn software_lavapipe_interconnect_bit_error_batch1_and_tail() {
        let plan = software_plan(StressWorkload::Interconnect, 65_539);
        let deadline = Instant::now() + Duration::from_millis(plan.timeout_ms);

        // Batch 1 wraparound edge (index 65_535) must abort early without submitting batch 2.
        let mut batch1_device =
            Vulkan::open(&plan, Target::Software).expect("open software Vulkan");
        batch1_device.inject_readback_bit_error(65_535);
        let mut batch1_progress = Vec::new();
        let batch1 = batch1_device.execute(
            &plan,
            deadline,
            || None,
            |completed, errors| {
                batch1_progress.push((completed, errors));
                true
            },
        );
        assert_eq!(batch1.reason, TerminationReason::DataMismatch);
        assert_eq!(batch1.completed_work, 65_536);
        assert_eq!(batch1.data_errors, 1);
        assert_eq!(batch1.submitted_batches, 1);
        assert_eq!(batch1.retired_batches, 1);
        assert_eq!(batch1.measurement, None);
        assert!(!batch1.abandon_driver);
        assert_eq!(batch1_progress, [(65_536, 1)]);

        // Batch 2 3-word wraparound tail (index 65_537) detects 1-bit corruption after clean batch 1.
        let mut tail_device = Vulkan::open(&plan, Target::Software).expect("open software Vulkan");
        tail_device.inject_readback_bit_error(65_537);
        let mut tail_progress = Vec::new();
        let tail = tail_device.execute(
            &plan,
            deadline,
            || None,
            |completed, errors| {
                tail_progress.push((completed, errors));
                true
            },
        );
        assert_eq!(tail.reason, TerminationReason::DataMismatch);
        assert_eq!(tail.completed_work, 65_539);
        assert_eq!(tail.data_errors, 1);
        assert_eq!(tail.submitted_batches, 2);
        assert_eq!(tail.retired_batches, 2);
        assert_eq!(tail.measurement, None);
        assert!(!tail.abandon_driver);
        assert_eq!(tail_progress, [(65_536, 0), (65_539, 1)]);
    }

    #[test]
    #[ignore = "requires a software Vulkan ICD"]
    fn software_lavapipe_progress_disconnect_worker_exit() {
        let plan = software_plan(StressWorkload::Vram, 65_539);
        let deadline = Instant::now() + Duration::from_millis(plan.timeout_ms);

        // Broken progress callback aborts after batch 1 with WorkerExit.
        let device = Vulkan::open(&plan, Target::Software).expect("open software Vulkan");
        let mut progress = Vec::new();
        let outcome = device.execute(
            &plan,
            deadline,
            || None,
            |completed, errors| {
                progress.push((completed, errors));
                false
            },
        );
        assert_eq!(outcome.reason, TerminationReason::WorkerExit);
        assert_eq!(outcome.completed_work, 65_536);
        assert_eq!(outcome.data_errors, 0);
        assert_eq!(outcome.submitted_batches, 1);
        assert_eq!(outcome.retired_batches, 1);
        assert_eq!(outcome.measurement, None);
        assert!(!outcome.abandon_driver);
        assert_eq!(progress, [(65_536, 0)]);

        // DataMismatch takes precedence if both a bit error and progress disconnect occur.
        let mut mismatch_device =
            Vulkan::open(&plan, Target::Software).expect("open software Vulkan");
        mismatch_device.inject_readback_bit_error(0);
        let mismatch = mismatch_device.execute(&plan, deadline, || None, |_, _| false);
        assert_eq!(mismatch.reason, TerminationReason::DataMismatch);
        assert_eq!(mismatch.completed_work, 65_536);
        assert_eq!(mismatch.data_errors, 1);
        assert_eq!(mismatch.submitted_batches, 1);
        assert_eq!(mismatch.retired_batches, 1);
        assert_eq!(mismatch.measurement, None);
        assert!(!mismatch.abandon_driver);
    }

    #[test]
    #[ignore = "requires a software Vulkan ICD"]
    fn software_lavapipe_target_guards() {
        use isg_protocol::v04::GpuVendor;

        // require_sim == true is rejected before touching Vulkan for both Software and Physical.
        let mut sim_plan = software_plan(StressWorkload::Vram, 64);
        sim_plan.require_sim = true;
        assert_eq!(
            Vulkan::open(&sim_plan, Target::Software).err(),
            Some(TerminationReason::Unsupported)
        );
        assert_eq!(
            Vulkan::open(&sim_plan, Target::Physical(&sim_plan.binding)).err(),
            Some(TerminationReason::Unsupported)
        );

        // Physical target on a Lavapipe-only host returns Unsupported for both AMD and NVIDIA.
        for vendor in [GpuVendor::Amd, GpuVendor::Nvidia] {
            let mut phys_plan = software_plan(StressWorkload::Vram, 64);
            phys_plan.binding.vendor = vendor;
            assert_eq!(
                Vulkan::open(&phys_plan, Target::Physical(&phys_plan.binding)).err(),
                Some(TerminationReason::Unsupported)
            );
        }

        // Mismatched physical binding against plan.binding returns Unsupported immediately.
        let phys_plan = software_plan(StressWorkload::Vram, 64);
        let mut other_binding = phys_plan.binding.clone();
        other_binding.bdf = "0000:01:00.0".parse().unwrap();
        assert_eq!(
            Vulkan::open(&phys_plan, Target::Physical(&other_binding)).err(),
            Some(TerminationReason::Unsupported)
        );

        // Invalid plan rejected with ProtocolError; mismatched execute plan returns ProtocolError.
        let mut invalid_plan = software_plan(StressWorkload::Vram, 0);
        assert_eq!(
            Vulkan::open(&invalid_plan, Target::Software).err(),
            Some(TerminationReason::ProtocolError)
        );
        invalid_plan.expected_min_work = 64;
        let device = Vulkan::open(&invalid_plan, Target::Software).expect("open software Vulkan");
        let other_plan = software_plan(StressWorkload::Interconnect, 64);
        let wrong = device.execute(
            &other_plan,
            Instant::now() + Duration::from_secs(10),
            || None,
            |_, _| panic!("progress must not run on plan mismatch"),
        );
        assert_eq!(wrong.reason, TerminationReason::ProtocolError);
        assert_eq!(wrong.completed_work, 0);
        assert_eq!(wrong.submitted_batches, 0);
        assert!(!wrong.abandon_driver);
    }

    #[test]
    #[ignore = "requires a software Vulkan ICD"]
    fn software_lavapipe_dispatch_boundaries_and_adaptive_shrink() {
        // Part 1: Verify stress.spv shader workgroup boundaries on live Lavapipe.
        for workload in [StressWorkload::Vram, StressWorkload::Interconnect] {
            let expected_basis = match workload {
                StressWorkload::Vram => BandwidthTimeBasis::DeviceTimestamp,
                StressWorkload::Interconnect => BandwidthTimeBasis::HostRoundTrip,
            };
            for words in [1u64, 63, 64, 65, 65_536] {
                let plan = software_plan(workload, words);
                let deadline = Instant::now() + Duration::from_millis(plan.timeout_ms);
                let device = Vulkan::open(&plan, Target::Software).expect("open software Vulkan");
                assert!(!device.device_name().trim().is_empty());
                if workload == StressWorkload::Vram {
                    assert!(device.supports_timestamps());
                }
                let mut progress = Vec::new();
                let outcome = device.execute(
                    &plan,
                    deadline,
                    || None,
                    |completed, errors| {
                        progress.push((completed, errors));
                        true
                    },
                );
                assert_eq!(
                    outcome.reason,
                    TerminationReason::Completed,
                    "{workload:?} words={words}"
                );
                assert_eq!(outcome.completed_work, words);
                assert_eq!(outcome.data_errors, 0);
                assert_eq!(outcome.submitted_batches, 1);
                assert_eq!(outcome.retired_batches, 1);
                assert!(!outcome.abandon_driver);
                assert_eq!(progress, [(words, 0)]);
                if words == 65_536 {
                    let measurement = outcome
                        .measurement
                        .expect("full batch must produce bandwidth measurement");
                    assert_eq!(measurement.bytes, 8 * words);
                    assert_eq!(measurement.time_basis, expected_basis);
                    assert!(measurement
                        .rate(workload)
                        .is_some_and(|rate| rate.is_finite() && rate > 0.0));
                } else if let Some(measurement) = outcome.measurement {
                    assert_eq!(measurement.bytes, 8 * words);
                    assert_eq!(measurement.time_basis, expected_basis);
                    assert!(measurement
                        .rate(workload)
                        .is_some_and(|rate| rate.is_finite() && rate > 0.0));
                }
            }
        }

        // Part 2: Live Lavapipe Buffers::new adaptive capacity shrink across multiple batches.
        for workload in [StressWorkload::Vram, StressWorkload::Interconnect] {
            let expected_basis = match workload {
                StressWorkload::Vram => BandwidthTimeBasis::DeviceTimestamp,
                StressWorkload::Interconnect => BandwidthTimeBasis::HostRoundTrip,
            };
            let mut device = Device::open(Target::Software).expect("open software Vulkan device");
            let budget_4096 =
                Buffers::probe_heap_budget(&device, 4_096).expect("probe 4096-word heap budget");
            let budget_8193 =
                Buffers::probe_heap_budget(&device, 8_193).expect("probe 8193-word heap budget");
            assert!(
                budget_8193
                    .iter()
                    .zip(budget_4096.iter())
                    .any(|(hi, lo)| hi > lo),
                "8193-word allocation must require strictly more heap budget than 4096 words"
            );

            // Exhausted budget fails with InsufficientWork without leaking buffers.
            device.available = [0; vk::MAX_MEMORY_HEAPS];
            assert_eq!(
                Buffers::new(&device, 16_387).err(),
                Some(TerminationReason::InsufficientWork)
            );

            // Tightened budget forces 16_387 -> 8_193 -> 4_096 shrink on live Lavapipe.
            device.available = budget_4096;
            let shrunk = Buffers::new(&device, 16_387).expect("adaptive shrink to 4096 words");
            assert_eq!(shrunk.capacity(), 4_096);
            drop(shrunk);

            // Execute 16_387 words (4 * 4_096 + 3 tail = 5 batches) end-to-end on shrunk buffers.
            let plan = software_plan(workload, 16_387);
            let deadline = Instant::now() + Duration::from_millis(plan.timeout_ms);
            let vulkan = Vulkan::from_device(device, &plan, Target::Software)
                .expect("open shrunk software Vulkan");
            assert_eq!(vulkan.batch_capacity(), 4_096);
            let mut progress = Vec::new();
            let outcome = vulkan.execute(
                &plan,
                deadline,
                || None,
                |completed, errors| {
                    progress.push((completed, errors));
                    true
                },
            );
            assert_eq!(outcome.reason, TerminationReason::Completed);
            assert_eq!(outcome.completed_work, 16_387);
            assert_eq!(outcome.data_errors, 0);
            assert_eq!(outcome.submitted_batches, 5);
            assert_eq!(outcome.retired_batches, 5);
            assert!(!outcome.abandon_driver);
            assert_eq!(
                progress,
                [
                    (4_096, 0),
                    (8_192, 0),
                    (12_288, 0),
                    (16_384, 0),
                    (16_387, 0)
                ]
            );
            let measurement = outcome
                .measurement
                .expect("multi-batch shrunk run must produce bandwidth measurement");
            assert_eq!(measurement.bytes, 8 * 16_387);
            assert_eq!(measurement.time_basis, expected_basis);
            assert!(measurement
                .rate(workload)
                .is_some_and(|rate| rate.is_finite() && rate > 0.0));
        }
    }
}
