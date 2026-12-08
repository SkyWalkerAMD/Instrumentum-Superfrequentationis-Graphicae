use super::GpuPanel;
use crate::state::{GpuMethod, Queued, Route, Store};
use egui::{
    CentralPanel, Context, Event, FullOutput, Modifiers, PointerButton, Pos2, RawInput, Rect,
};
use isg_protocol::{
    BandwidthSample, BandwidthTimeBasis, ComputeBackend, EffectiveRole, GpuBinding, GpuObservation,
    GpuObservations, GpuQuery, GpuVendor, Reading, SampleStatus, StreamKey, StressLookup,
    StressPlan, StressStatus, StressWorkload, TerminationReason, TimeBasis, WhoAmI,
};
use serde::Serialize;
use std::time::{Duration, Instant};

const RUN_ID: u64 = u64::MAX;
const CANCEL_PENDING: &str = "Cancellation requested · awaiting terminal status";

fn card() -> GpuBinding {
    GpuBinding {
        bdf: "0000:47:00.0".parse().unwrap(),
        uuid: None,
        generation: 41,
        vendor: GpuVendor::Amd,
    }
}

#[test]
fn disappearing_reference_cannot_make_an_unchanged_simulated_sample_fresh() {
    let mut gui = Desktop::new(true, EffectiveRole::Monitor);
    gui.snapshot();
    let sample = Reading {
        key: StreamKey {
            provider: "board".into(),
            device_id: card().bdf.to_string(),
            channel_id: "rail".into(),
            metric: "power".into(),
            unit: "W".into(),
        },
        bus_epoch: 4,
        provider_epoch: "instance".into(),
        sample_seq: Some(1),
        value: Some(3.0),
        collected_at_mono_ns: Some(50),
        time_basis: TimeBasis::SourceSample,
        status: SampleStatus::Ok,
        ttl_ns: 100,
    };
    let mut reference = sample.clone();
    reference.key.channel_id = "reference".into();
    reference.collected_at_mono_ns = Some(150);
    let mut observation = GpuObservation {
        binding: card(),
        provider: "board".into(),
        readings: vec![sample, reference],
    };
    for count in [2, 1] {
        observation.readings.truncate(count);
        gui.panel
            .observe(observation.clone(), Instant::now())
            .unwrap();
        let frame = gui.snapshot();
        label(&frame, "Last reported 3 W");
        label(&frame, "Stale");
    }
    observation.readings[0].bus_epoch += 1;
    gui.panel.observe(observation, Instant::now()).unwrap();
    let fresh = gui.snapshot();
    label(&fresh, "3 W");
    assert!(!painted(&fresh).any(|(text, _)| text == "Stale"));
    gui.panel.change_selection(&mut gui.store, None);
    assert!(gui.panel.clock_bounds.is_empty());
}

fn painted(frame: &FullOutput) -> impl Iterator<Item = (&str, Rect)> {
    frame.shapes.iter().filter_map(|shape| match &shape.shape {
        egui::Shape::Text(text) if shape.clip_rect.intersects(text.visual_bounding_rect()) => {
            Some((text.galley.text(), text.visual_bounding_rect()))
        }
        _ => None,
    })
}

fn label(frame: &FullOutput, name: &str) -> Rect {
    painted(frame)
        .find(|(text, _)| *text == name)
        .unwrap_or_else(|| panic!("missing painted text {name:?}"))
        .1
}

fn assert_rows(frame: &FullOutput, expected: &[(&str, &str)]) {
    let texts: Vec<_> = painted(frame).map(|(text, _)| text).collect();
    for &(name, value) in expected {
        assert!(
            texts.windows(2).any(|row| row == [name, value]),
            "missing row {name:?} / {value:?} in {texts:?}"
        );
    }
}

fn assert_no_verdict(frame: &FullOutput) {
    assert!(!painted(frame)
        .any(|(text, _)| { text.ends_with(" · Passed") || text.ends_with(" · Did not pass") }));
}

struct Desktop {
    ctx: Context,
    panel: GpuPanel,
    store: Store,
}

impl Desktop {
    fn new(simulated: bool, role: EffectiveRole) -> Self {
        let mut store = Store::new(false);
        store.online(
            1,
            Ok(WhoAmI {
                can_write: role == EffectiveRole::Administrator,
                effective_role: role,
                sim_mode: simulated,
            }),
        );
        let mut desktop = Self {
            ctx: Context::default(),
            panel: GpuPanel::default(),
            store,
        };
        desktop.frame(vec![]);
        desktop.observations(card(), false);
        desktop.frame(vec![]);
        desktop.observations(card(), true);
        desktop
    }

    fn frame(&mut self, events: Vec<Event>) -> FullOutput {
        self.ctx.run(
            RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, egui::vec2(1120.0, 950.0))),
                events,
                ..Default::default()
            },
            |ctx| {
                CentralPanel::default().show(ctx, |ui| self.panel.show(ui, &mut self.store));
            },
        )
    }

    fn snapshot(&mut self) -> FullOutput {
        // Grids measure the first frame after a new binding or run is displayed.
        self.frame(vec![]);
        self.frame(vec![])
    }

    fn pointer(&mut self, pos: Pos2, pressed: bool) {
        self.frame(vec![
            Event::PointerMoved(pos),
            Event::PointerButton {
                pos,
                button: PointerButton::Primary,
                pressed,
                modifiers: Modifiers::NONE,
            },
        ]);
    }

    fn click(&mut self, name: &str) {
        let pos = label(&self.snapshot(), name).center();
        self.pointer(pos, true);
        self.pointer(pos, false);
    }

    fn take(&mut self, method: &str) -> Queued {
        let queued = self
            .store
            .next_call(Instant::now())
            .expect("expected queued GPU RPC");
        assert_eq!(queued.call.method, method);
        assert!(matches!(&queued.route, Route::Gpu(_)));
        queued
    }

    fn reply(&mut self, queued: Queued, evidence: impl Serialize) {
        self.store.complete(
            queued,
            Ok(serde_json::to_value(evidence).unwrap()),
            Instant::now(),
        );
    }

    fn observations(&mut self, binding: GpuBinding, selected: bool) {
        let queued = self.take(if selected {
            "gpu.observations"
        } else {
            "gpu.inventory"
        });
        let simulated = self.store.sim_mode();
        assert!(!queued.call.write);
        assert_eq!(
            serde_json::from_value::<GpuQuery>(queued.call.params.clone()).unwrap(),
            GpuQuery {
                device: selected.then(|| binding.bdf.clone()),
                require_sim: simulated,
            }
        );
        self.reply(
            queued,
            GpuObservations {
                simulated,
                devices: vec![GpuObservation {
                    binding,
                    provider: "fixture-amd".into(),
                    readings: vec![],
                }],
            },
        );
        // Make periodic refreshes explicit so fixture ordering never depends on CI load.
        let later = Some(Instant::now() + Duration::from_secs(3600));
        if selected {
            self.panel.observation_due = later;
        } else {
            self.panel.inventory_due = later;
        }
    }

    fn start(&mut self) -> (Queued, StressPlan) {
        self.click("Start stress");
        let queued = self.take("stress.start");
        assert!(queued.call.write);
        let plan = serde_json::from_value(queued.call.params.clone()).unwrap();
        (queued, plan)
    }

    fn lookup(&mut self, method: &str) -> Queued {
        let queued = self.take(method);
        assert_eq!(queued.call.write, method == "stress.cancel");
        assert_eq!(
            serde_json::from_value::<StressLookup>(queued.call.params.clone()).unwrap(),
            StressLookup {
                binding: card(),
                run_id: RUN_ID,
                require_sim: self.store.sim_mode(),
            }
        );
        self.panel.status_due = Some(Instant::now() + Duration::from_secs(3600));
        queued
    }
}

#[test]
fn simulated_start_poll_and_cancel_show_only_verified_work_and_confirmed_outcome() {
    let mut gui = Desktop::new(true, EffectiveRole::Administrator);
    let idle = gui.snapshot();
    for text in [
        "AMD · 0000:47:00.0",
        "Generation 41 · UUID unavailable",
        "Simulated GPU",
        "No run selected",
    ] {
        label(&idle, text);
    }
    let (start, plan) = gui.start();
    assert_eq!(plan.binding, card());
    assert!(plan.require_sim);
    assert_eq!(plan.workload, StressWorkload::Vram);
    let pending = gui.snapshot();
    label(&pending, "Start pending");
    assert_no_verdict(&pending);

    let mut status = StressStatus::new(RUN_ID, &plan, true);
    gui.reply(start, &status);
    let running = gui.snapshot();
    label(&running, "Running");
    label(&running, "Run 18446744073709551615 · 0000:47:00.0 · VRAM");
    assert_no_verdict(&running);
    let poll = gui.lookup("stress.status");
    status.completed_work = 73;
    gui.reply(poll, &status);
    let partial = format!("73 / {}", plan.expected_min_work);
    let progress = gui.snapshot();
    assert_rows(
        &progress,
        &[
            ("Verified u32 values", &partial),
            ("Data errors", "0"),
            ("Execution backend", "Simulator"),
            ("VRAM bandwidth (GiB/s)", "Unavailable"),
        ],
    );
    assert_no_verdict(&progress);

    gui.click("Cancel run");
    let cancel = gui.lookup("stress.cancel");
    let pending = gui.snapshot();
    label(&pending, CANCEL_PENDING);
    assert_no_verdict(&pending);
    gui.reply(cancel, &status);
    gui.panel.status_due = None;
    let acknowledged = gui.snapshot();
    label(&acknowledged, CANCEL_PENDING);
    assert_no_verdict(&acknowledged);
    let poll = gui.lookup("stress.status");
    status.termination_reason = Some(TerminationReason::Cancelled);
    gui.reply(poll, &status);
    let final_frame = gui.snapshot();
    label(&final_frame, "Final status");
    label(&final_frame, "Cancelled · Did not pass");
    assert_rows(&final_frame, &[("Verified u32 values", &partial)]);
}

#[test]
fn monitor_can_lookup_full_width_run_id_and_sees_completed_zero_work_did_not_pass() {
    let mut gui = Desktop::new(true, EffectiveRole::Monitor);
    gui.click("Start stress");
    assert!(!gui.store.gpu_pending(GpuMethod::Start));

    let form = gui.snapshot();
    let left = label(&form, "Run ID");
    let right = label(&form, "Monitor run");
    let input = egui::pos2((left.right() + right.left()) / 2.0, left.center().y);
    gui.pointer(input, true);
    gui.pointer(input, false);
    gui.frame(vec![Event::Text(RUN_ID.to_string())]);
    gui.click("Monitor run");
    let lookup = gui.lookup("stress.status");
    label(&gui.snapshot(), "Looking up run");
    let plan = StressPlan {
        binding: card(),
        workload: StressWorkload::Vram,
        expected_min_work: 64,
        timeout_ms: 1200,
        seed: 3,
        require_sim: true,
    };
    let mut status = StressStatus::new(RUN_ID, &plan, true);
    gui.reply(lookup, &status);
    gui.panel.status_due = None;
    let running = gui.snapshot();
    label(&running, "Running");
    let poll = gui.lookup("stress.status");
    gui.click("Cancel run");
    assert!(!gui.store.gpu_pending(GpuMethod::Cancel));
    status.termination_reason = Some(TerminationReason::Completed);
    gui.reply(poll, &status);
    let terminal = gui.snapshot();
    label(&terminal, "Completed · Did not pass");
    assert_rows(
        &terminal,
        &[("Verified u32 values", "0 / 64"), ("Data errors", "0")],
    );
}

#[test]
fn pasted_run_ids_never_submit_a_truncated_prefix() {
    for (input, accepted) in [
        ("18446744073709551615", true),
        ("18446744073709551616", false),
        ("184467440737095516159", false),
        ("000000000000000000001", false),
    ] {
        let mut gui = Desktop::new(true, EffectiveRole::Monitor);
        let form = gui.snapshot();
        let left = label(&form, "Run ID");
        let right = label(&form, "Monitor run");
        let field = egui::pos2((left.right() + right.left()) / 2.0, left.center().y);
        gui.pointer(field, true);
        gui.pointer(field, false);
        gui.frame(vec![Event::Paste(input.into())]);
        gui.click("Monitor run");
        assert_eq!(
            gui.store.gpu_pending(GpuMethod::Status),
            accepted,
            "{input}"
        );
        if accepted {
            gui.lookup("stress.status");
        }
    }
}

#[test]
fn measured_hardware_bandwidth_uses_the_workloads_unit_and_timing_source() {
    for (workload, control, basis, metric, value, interval) in [
        (
            StressWorkload::Vram,
            "VRAM",
            BandwidthTimeBasis::DeviceTimestamp,
            "VRAM bandwidth (GiB/s)",
            "1",
            "1073741824 bytes / 1000000000 ns · device timestamps",
        ),
        (
            StressWorkload::Interconnect,
            "Interconnect",
            BandwidthTimeBasis::HostRoundTrip,
            "Interconnect bandwidth (GB/s)",
            "1.073741824",
            "1073741824 bytes / 1000000000 ns · host round trip",
        ),
    ] {
        let mut gui = Desktop::new(false, EffectiveRole::Administrator);
        gui.click(control);
        let (start, plan) = gui.start();
        assert_eq!(plan.workload, workload);
        assert!(!plan.require_sim);
        let mut status = StressStatus::new(RUN_ID, &plan, false);
        status.completed_work = 134_217_728;
        status.backend = Some(ComputeBackend::VulkanHardware);
        status.measurement = Some(BandwidthSample {
            bytes: 1_073_741_824,
            elapsed_ns: 1_000_000_000,
            time_basis: basis,
        });
        match workload {
            StressWorkload::Vram => status.vram_gib_s = Some(1.0),
            StressWorkload::Interconnect => status.interconnect_gb_s = Some(1.073741824),
        }
        status.termination_reason = Some(TerminationReason::Completed);
        gui.reply(start, &status);
        let terminal = gui.snapshot();
        label(&terminal, "Hardware GPU");
        label(&terminal, "Completed · Passed");
        assert_rows(
            &terminal,
            &[
                (metric, value),
                ("Measurement", interval),
                ("Execution backend", "Vulkan hardware"),
            ],
        );
        assert_eq!(
            painted(&terminal)
                .filter(|(text, _)| text.contains(" bandwidth ("))
                .count(),
            1
        );
    }
}

#[test]
fn replacing_gpu_between_pointer_press_and_release_requires_a_new_selection_and_click() {
    let mut gui = Desktop::new(true, EffectiveRole::Administrator);
    let pos = label(&gui.snapshot(), "Start stress").center();
    gui.panel.inventory_due = None;
    gui.pointer(pos, true);
    let replacement = GpuBinding {
        generation: 42,
        ..card()
    };
    gui.observations(replacement.clone(), false);
    gui.pointer(pos, false);
    let removed = gui.snapshot();
    label(&removed, "Select a GPU from the current inventory.");
    assert!(!gui.store.gpu_pending(GpuMethod::Start));
    assert!(!painted(&removed).any(|(text, _)| text == "Start stress"));

    gui.click("Select GPU");
    gui.click("AMD · 0000:47:00.0");
    let selected = gui.snapshot();
    label(&selected, "Generation 42 · UUID unavailable");
    gui.observations(replacement.clone(), true);
    let (_, plan) = gui.start();
    assert_eq!(plan.binding, replacement);
}

#[test]
fn unsent_start_and_cancel_are_retryable_while_a_transmitted_start_can_be_unconfirmed() {
    use isg_protocol::RpcError;
    let timeout = || RpcError::new(-32011, "Timed out");
    let mut gui = Desktop::new(true, EffectiveRole::Administrator);
    let (start, _) = gui.start();
    gui.store.complete(start, Err(timeout()), Instant::now());
    let not_sent = gui.snapshot();
    label(&not_sent, "No run selected");
    assert!(gui.panel.run.can_start());
    let (start, plan) = gui.start();
    let status = StressStatus::new(RUN_ID, &plan, true);
    gui.reply(start, &status);
    gui.snapshot();
    let poll = gui.lookup("stress.status");
    gui.reply(poll, &status);
    gui.click("Cancel run");
    let cancel = gui.lookup("stress.cancel");
    gui.store.complete(cancel, Err(timeout()), Instant::now());
    let live = gui.snapshot();
    label(&live, "Running");
    assert!(gui.panel.run.can_cancel());

    let mut other = Desktop::new(true, EffectiveRole::Administrator);
    let (start, _) = other.start();
    let Route::Gpu(route) = &start.route else {
        unreachable!()
    };
    route.dispatch.mark_sending();
    other.store.complete(start, Err(timeout()), Instant::now());
    label(&other.snapshot(), "Start outcome unconfirmed");
    assert!(!other.panel.run.can_start());
}

#[test]
fn a_confirmed_terminal_in_the_same_event_pump_as_disconnect_keeps_its_run_id_and_verdict() {
    let mut gui = Desktop::new(true, EffectiveRole::Administrator);
    let (start, plan) = gui.start();
    let mut terminal = StressStatus::new(RUN_ID, &plan, true);
    terminal.completed_work = plan.expected_min_work;
    terminal.termination_reason = Some(TerminationReason::Completed);
    gui.reply(start, &terminal);
    gui.store.offline(1, "Socket closed.".into());
    let last = gui.snapshot();
    label(&last, "Last known stress state before disconnect");
    label(&last, "Completed · Passed");
    assert_eq!(gui.panel.run.latest().unwrap().run_id, RUN_ID);
}
