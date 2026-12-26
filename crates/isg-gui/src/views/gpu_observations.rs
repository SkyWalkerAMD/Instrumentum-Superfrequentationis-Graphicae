use super::plugins::page;
use egui::{ComboBox, Ui};
use isg_protocol::{GpuObservation, Reading, SampleStatus, TimeBasis};
use std::collections::BTreeMap;
use std::time::Duration;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum StatusFilter {
    #[default]
    All,
    Ok,
    UnavailableOrUnsupported,
}

impl StatusFilter {
    const ALL: [Self; 3] = [Self::All, Self::Ok, Self::UnavailableOrUnsupported];

    fn label(self) -> &'static str {
        match self {
            Self::All => "All",
            Self::Ok => "OK",
            Self::UnavailableOrUnsupported => "Unavailable & Unsupported",
        }
    }

    fn matches(self, status: SampleStatus) -> bool {
        match self {
            Self::All => true,
            Self::Ok => status == SampleStatus::Ok,
            Self::UnavailableOrUnsupported => {
                matches!(
                    status,
                    SampleStatus::Unavailable | SampleStatus::Unsupported
                )
            }
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum GroupFilter {
    #[default]
    All,
    Thermal,
    Clocks,
    Power,
    Memory,
    PcieEcc,
    Fans,
    Display,
    OverDrive,
}

impl GroupFilter {
    const ALL: [Self; 9] = [
        Self::All,
        Self::Thermal,
        Self::Clocks,
        Self::Power,
        Self::Memory,
        Self::PcieEcc,
        Self::Fans,
        Self::Display,
        Self::OverDrive,
    ];

    fn label(self) -> &'static str {
        match self {
            Self::All => "All",
            Self::Thermal => "Thermal",
            Self::Clocks => "Clocks",
            Self::Power => "Power",
            Self::Memory => "Memory",
            Self::PcieEcc => "PCIe & ECC",
            Self::Fans => "Fans",
            Self::Display => "Display",
            Self::OverDrive => "OverDrive",
        }
    }

    fn matches(self, reading: &Reading) -> bool {
        self == Self::All || classify_group(reading) == Some(self)
    }
}

fn classify_group(reading: &Reading) -> Option<GroupFilter> {
    let provider = reading.key.provider.to_ascii_lowercase();
    let channel = reading.key.channel_id.to_ascii_lowercase();
    let metric = reading.key.metric.to_ascii_lowercase();
    let unit = reading.key.unit.as_str();

    if channel.starts_with("pp_od_clk_voltage")
        || channel.starts_with("gpu_od/")
        || channel.starts_with("overdrive")
        || channel == "tuning"
        || channel.starts_with("fan_curve/")
        || metric.starts_with("configured_")
        || metric.starts_with("driver_fan_point_")
        || metric.starts_with("fan_curve_")
        || metric.ends_with("_range_min")
        || metric.ends_with("_range_max")
        || metric.starts_with("fan_zero_rpm_")
        || metric.starts_with("fan_minimum_pwm")
        || metric.starts_with("fan_target_temperature")
        || metric.starts_with("acoustic_limit_rpm")
        || metric.starts_with("acoustic_target_rpm")
    {
        return Some(GroupFilter::OverDrive);
    }
    if provider == "drm-sysfs"
        || channel == "drm"
        || metric.starts_with("connector_")
        || metric.starts_with("display_")
    {
        return Some(GroupFilter::Display);
    }
    if metric.starts_with("clock_reason_") {
        return Some(GroupFilter::Clocks);
    }
    if channel == "pcie"
        || channel == "ecc"
        || channel.starts_with("ras/")
        || channel.contains("pcie")
        || metric.contains("pcie")
        || metric.contains("link_speed")
        || metric.contains("link_width")
        || metric.contains("ecc")
        || metric.contains("err_count")
        || metric.contains("bad_pages")
        || metric.contains("replay_count")
        || metric.contains("replay_counter")
    {
        return Some(GroupFilter::PcieEcc);
    }
    if metric.contains("temp")
        || metric.contains("thermal")
        || metric.contains("hotspot")
        || matches!(unit, "C" | "°C" | "m°C" | "degC")
    {
        return Some(GroupFilter::Thermal);
    }
    if channel.starts_with("fan")
        || channel.contains("/fan")
        || channel.contains("/pwm")
        || channel == "tachometer"
        || metric.starts_with("fan_")
        || metric.contains("rpm")
        || metric.contains("pwm")
        || metric == "driver_speed"
    {
        return Some(GroupFilter::Fans);
    }
    if metric.contains("power")
        || metric.contains("energy")
        || metric.contains("voltage")
        || channel.contains("/power")
        || channel.contains("/in0")
        || matches!(unit, "W" | "mW" | "uW" | "mJ" | "J" | "mV" | "V")
    {
        return Some(GroupFilter::Power);
    }
    if metric.contains("clock")
        || metric.contains("freq")
        || metric.contains("sclk")
        || metric.contains("mclk")
        || metric.contains("socclk")
        || metric.contains("fclk")
        || metric == "pstate"
        || channel.contains("freq")
        || channel.starts_with("pp_dpm_")
        || channel == "clock_sensor"
        || unit == "MHz"
    {
        return Some(GroupFilter::Clocks);
    }
    if channel == "memory"
        || channel.starts_with("mem_info_")
        || channel == "mem_busy_percent"
        || channel.contains("bar1")
        || metric.contains("vram")
        || metric.contains("gtt")
        || metric.contains("bar1")
        || metric.contains("memory")
        || unit == "bytes"
    {
        return Some(GroupFilter::Memory);
    }
    None
}

pub(super) fn show_observation(
    ui: &mut Ui,
    observation: &GpuObservation,
    simulated: bool,
    clock_bounds: &BTreeMap<u64, u64>,
    since_reply: Duration,
    age_since_seen: impl Fn(&Reading) -> Duration,
) {
    let origin = if simulated {
        "Synthetic readings"
    } else {
        "Hardware readings"
    };
    ui.label(format!("{origin} · Provider {}", observation.provider));
    if observation.readings.is_empty() {
        ui.weak("The provider reported no readings for this GPU.");
        return;
    }

    let filter_id = ui.make_persistent_id(("gpu-reading-filter", &observation.binding, simulated));
    let (mut status_filter, mut group_filter) = ui.data(|data| {
        data.get_temp::<(StatusFilter, GroupFilter)>(filter_id)
            .unwrap_or_default()
    });
    let previous_filter = (status_filter, group_filter);

    ui.horizontal_wrapped(|ui| {
        let status_label = ui.label("Status");
        ComboBox::from_id_salt(("gpu-obs-status-filter", &observation.binding, simulated))
            .selected_text(status_filter.label())
            .show_ui(ui, |ui| {
                for option in StatusFilter::ALL {
                    ui.selectable_value(&mut status_filter, option, option.label());
                }
            })
            .response
            .labelled_by(status_label.id);

        let group_label = ui.label("Group");
        ComboBox::from_id_salt(("gpu-obs-group-filter", &observation.binding, simulated))
            .selected_text(group_filter.label())
            .show_ui(ui, |ui| {
                for option in GroupFilter::ALL {
                    ui.selectable_value(&mut group_filter, option, option.label());
                }
            })
            .response
            .labelled_by(group_label.id);

        if (status_filter != StatusFilter::All || group_filter != GroupFilter::All)
            && ui.button("Clear filters").clicked()
        {
            status_filter = StatusFilter::All;
            group_filter = GroupFilter::All;
        }
    });
    ui.data_mut(|data| data.insert_temp(filter_id, (status_filter, group_filter)));

    let filtered: Vec<&Reading> = observation
        .readings
        .iter()
        .filter(|reading| status_filter.matches(reading.status) && group_filter.matches(reading))
        .collect();

    if status_filter != StatusFilter::All || group_filter != GroupFilter::All {
        ui.small(format!(
            "Showing {} of {} readings",
            filtered.len(),
            observation.readings.len()
        ));
    }

    let page_id = ui.make_persistent_id(("gpu-reading-page", &observation.binding, simulated));
    let mut index = ui.data(|data| data.get_temp::<usize>(page_id).unwrap_or_default());
    if (status_filter, group_filter) != previous_filter {
        index = 0;
    }
    if filtered.is_empty() {
        ui.data_mut(|data| data.insert_temp(page_id, 0usize));
        ui.weak("No readings match the active filters.");
        return;
    }
    let visible = page(ui, "GPU readings", &mut index, filtered.len());
    ui.data_mut(|data| data.insert_temp(page_id, index));
    for reading in &filtered[visible] {
        let minimum_age = timed_collection(reading)
            .and_then(|at| clock_bounds.get(&reading.bus_epoch)?.checked_sub(at))
            .map(|ns| {
                let source_age = Duration::from_nanos(ns);
                if simulated {
                    source_age
                } else {
                    source_age
                        .saturating_add(since_reply)
                        .max(age_since_seen(reading))
                }
            });
        show_reading(ui, reading, minimum_age);
    }
}

pub(super) fn update_clock_bounds(bounds: &mut BTreeMap<u64, u64>, readings: &[Reading]) {
    if readings.is_empty() {
        return;
    }
    // Each collection bounds the time on its bus, even if that particular
    // sensor is missing on the next poll. Retire epochs once the bus changes.
    let mut current = BTreeMap::new();
    for reading in readings {
        let seen = bounds.get(&reading.bus_epoch).copied();
        if let Some(at) = timed_collection(reading).max(seen) {
            let stamp = current.entry(reading.bus_epoch).or_insert(at);
            *stamp = (*stamp).max(at);
        }
    }
    *bounds = current;
}

fn timed_collection(reading: &Reading) -> Option<u64> {
    if reading.time_basis == TimeBasis::Unknown || reading.status == SampleStatus::UnknownTime {
        return None;
    }
    reading.collected_at_mono_ns
}

fn show_reading(ui: &mut Ui, reading: &Reading, minimum_age: Option<Duration>) {
    let key = &reading.key;
    let stale = minimum_age.is_some_and(|age| age >= Duration::from_nanos(reading.ttl_ns));
    let status = match reading.status {
        SampleStatus::Ok => "OK",
        SampleStatus::Pending => "Pending",
        SampleStatus::Timeout => "Timeout",
        SampleStatus::Unavailable => "Unavailable",
        SampleStatus::Unsupported => "Unsupported",
        SampleStatus::PermissionDenied => "Permission denied",
        SampleStatus::UnknownTime => "Unknown collection time",
    };
    ui.separator();
    ui.horizontal_wrapped(|ui| {
        ui.strong(format!("{} / {}", key.channel_id, key.metric));
        let value = match reading.value {
            Some(v) if stale || reading.status != SampleStatus::Ok => {
                format!("Last reported {v} {}", key.unit)
            }
            Some(v) => format!("{v} {}", key.unit),
            None => format!("No value ({})", key.unit),
        };
        ui.monospace(value);
        ui.label(status);
        if stale {
            ui.colored_label(ui.visuals().warn_fg_color, "Stale");
        }
    });
    let basis = match reading.time_basis {
        TimeBasis::DirectRead => "Direct read",
        TimeBasis::SourceSample => "Provider acquisition time",
        TimeBasis::Unknown => "Time basis unknown",
    };
    let collected = reading
        .collected_at_mono_ns
        .map_or_else(|| "unknown".into(), |at| format!("{at} ns"));
    let age = minimum_age.map_or_else(
        || "Age unknown".into(),
        |age| format!("Age ≥ {} ns", age.as_nanos()),
    );
    ui.small(format!("Source {} / {}", key.provider, key.device_id));
    ui.small(format!(
        "{basis} · Collected {collected} · {age} · TTL {} ns",
        reading.ttl_ns
    ))
    .on_hover_ui(|ui| {
        ui.label(format!(
            "Bus epoch {} · Provider epoch {}",
            reading.bus_epoch, reading.provider_epoch
        ));
        if let Some(seq) = reading.sample_seq {
            ui.label(format!("Sample sequence {seq}"));
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use isg_protocol::{GpuBinding, GpuVendor, StreamKey};

    fn reading(
        channel: &str,
        status: SampleStatus,
        at: Option<u64>,
        value: Option<f64>,
    ) -> Reading {
        Reading {
            key: StreamKey {
                provider: "board.sensor".into(),
                device_id: "0000:01:00.0".into(),
                channel_id: channel.into(),
                metric: "power_draw".into(),
                unit: "W".into(),
            },
            bus_epoch: 1,
            provider_epoch: "board-a".into(),
            sample_seq: at,
            value,
            collected_at_mono_ns: at,
            time_basis: TimeBasis::SourceSample,
            status,
            ttl_ns: 100,
        }
    }

    fn render(
        readings: Vec<Reading>,
        simulated: bool,
        since_reply: Duration,
        age_since_seen: Duration,
    ) -> Vec<String> {
        let observation = GpuObservation {
            binding: GpuBinding {
                bdf: "0000:01:00.0".parse().unwrap(),
                uuid: None,
                generation: 3,
                vendor: GpuVendor::Amd,
            },
            provider: "board".into(),
            readings,
        };
        let mut clocks = BTreeMap::new();
        update_clock_bounds(&mut clocks, &observation.readings);
        let output = egui::Context::default().run(
            egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(920.0, 1200.0),
                )),
                ..Default::default()
            },
            |ctx| {
                egui::CentralPanel::default().show(ctx, |ui| {
                    show_observation(ui, &observation, simulated, &clocks, since_reply, |_| {
                        age_since_seen
                    });
                });
            },
        );
        output
            .shapes
            .into_iter()
            .filter_map(|shape| match shape.shape {
                egui::Shape::Text(t) => Some(t.galley.text().to_owned()),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn rendered_sources_values_and_statuses_stay_distinct() {
        let mut readings = vec![reading("rail0", SampleStatus::Ok, Some(42), Some(0.0))];
        for (channel, status) in [
            ("rail1", SampleStatus::Unavailable),
            ("rail2", SampleStatus::Timeout),
            ("rail3", SampleStatus::PermissionDenied),
            ("rail4", SampleStatus::Pending),
            ("rail5", SampleStatus::Unsupported),
            ("rail6", SampleStatus::UnknownTime),
        ] {
            readings.push(reading(channel, status, None, None));
        }
        readings.last_mut().unwrap().time_basis = TimeBasis::Unknown;
        let text = render(
            readings,
            true,
            Duration::from_secs(30),
            Duration::from_secs(50),
        );
        for expected in [
            "Synthetic readings · Provider board",
            "rail0 / power_draw",
            "0 W",
            "OK",
            "Source board.sensor / 0000:01:00.0",
            "Provider acquisition time · Collected 42 ns · Age ≥ 0 ns · TTL 100 ns",
            "No value (W)",
            "Unavailable",
            "Timeout",
            "Permission denied",
            "Pending",
            "Unsupported",
            "Unknown collection time",
            "Time basis unknown · Collected unknown · Age unknown · TTL 100 ns",
        ] {
            assert!(
                text.iter().any(|label| label == expected),
                "{expected:?} missing from {text:?}"
            );
        }
        assert!(!text.iter().any(|label| label == "Stale"));
    }

    #[test]
    fn expiry_uses_evidence_from_the_same_clock_and_preserves_status() {
        let mut first = reading("rail0", SampleStatus::Timeout, Some(50), Some(0.0));
        let later = reading("rail1", SampleStatus::Ok, Some(150), Some(8.0));
        let mut other_epoch = reading("rail2", SampleStatus::Ok, Some(50_000), Some(2.0));
        other_epoch.bus_epoch = 2;
        let rows = vec![first.clone(), later, other_epoch];
        let text = render(rows, true, Duration::MAX, Duration::MAX);
        assert_eq!(text.iter().filter(|label| *label == "Stale").count(), 1);
        assert!(text.iter().any(|label| label == "Last reported 0 W"));
        assert!(text.iter().any(|label| label == "Timeout"));

        first.status = SampleStatus::Ok;
        first.time_basis = TimeBasis::DirectRead;
        for (since_reply_ns, age_since_seen_ns) in [(100, 0), (0, 100)] {
            let text = render(
                vec![first.clone()],
                false,
                Duration::from_nanos(since_reply_ns),
                Duration::from_nanos(age_since_seen_ns),
            );
            for expected in [
                "Hardware readings · Provider board",
                "Stale",
                "OK",
                "Direct read · Collected 50 ns · Age ≥ 100 ns · TTL 100 ns",
            ] {
                assert!(
                    text.iter().any(|label| label == expected),
                    "{expected:?} missing from {text:?}"
                );
            }
        }
    }

    fn custom_reading(
        provider: &str,
        channel: &str,
        metric: &str,
        unit: &str,
        status: SampleStatus,
        value: Option<f64>,
    ) -> Reading {
        Reading {
            key: StreamKey {
                provider: provider.into(),
                device_id: "0000:01:00.0".into(),
                channel_id: channel.into(),
                metric: metric.into(),
                unit: unit.into(),
            },
            bus_epoch: 1,
            provider_epoch: "1".into(),
            sample_seq: Some(1),
            value,
            collected_at_mono_ns: Some(100),
            time_basis: TimeBasis::DirectRead,
            status,
            ttl_ns: 1_000_000_000,
        }
    }

    #[test]
    fn reading_group_classifier_covers_all_eight_groups() {
        for (provider, channel, metric, unit, expected) in [
            (
                "amdgpu-sysfs",
                "hwmon/hwmon1/temp1_input",
                "gpu_temperature",
                "C",
                GroupFilter::Thermal,
            ),
            (
                "nvml",
                "memory",
                "memory_temperature",
                "C",
                GroupFilter::Thermal,
            ),
            (
                "nvml",
                "gpu",
                "clock_reason_software_power_cap",
                "bool",
                GroupFilter::Clocks,
            ),
            ("nvml", "graphics", "clock", "MHz", GroupFilter::Clocks),
            ("nvml", "gpu", "power_usage", "mW", GroupFilter::Power),
            ("nvml", "memory", "used", "bytes", GroupFilter::Memory),
            (
                "amdgpu-sysfs",
                "mem_info_vram_used",
                "vram_used",
                "bytes",
                GroupFilter::Memory,
            ),
            (
                "nvml",
                "pcie",
                "current_link_generation",
                "gen",
                GroupFilter::PcieEcc,
            ),
            (
                "nvml",
                "ecc",
                "corrected_volatile",
                "count",
                GroupFilter::PcieEcc,
            ),
            (
                "amdgpu-sysfs",
                "ras/gpu_vram_bad_pages",
                "gpu_vram_bad_pages",
                "count",
                GroupFilter::PcieEcc,
            ),
            ("nvml", "fan0", "driver_speed", "%", GroupFilter::Fans),
            (
                "amdgpu-sysfs",
                "hwmon/hwmon1/pwm1",
                "fan_pwm_setting",
                "PWM",
                GroupFilter::Fans,
            ),
            (
                "drm-sysfs",
                "card0-DP-1",
                "connector_connected",
                "bool",
                GroupFilter::Display,
            ),
            (
                "amdgpu-sysfs",
                "pp_od_clk_voltage#OD_SCLK[0]",
                "configured_core_min_clock",
                "MHz",
                GroupFilter::OverDrive,
            ),
            (
                "sim-amdgpu",
                "tuning",
                "configured_voltage_offset",
                "mV",
                GroupFilter::OverDrive,
            ),
        ] {
            let item = custom_reading(provider, channel, metric, unit, SampleStatus::Ok, Some(1.0));
            assert_eq!(
                classify_group(&item),
                Some(expected),
                "unexpected group for {provider}/{channel}/{metric}"
            );
        }
    }

    #[test]
    fn filter_bar_filters_by_status_and_group_and_defaults_to_all() {
        let observation = GpuObservation {
            binding: GpuBinding {
                bdf: "0000:01:00.0".parse().unwrap(),
                uuid: None,
                generation: 3,
                vendor: GpuVendor::Amd,
            },
            provider: "amdgpu-sysfs".into(),
            readings: vec![
                custom_reading(
                    "amdgpu-sysfs",
                    "edge",
                    "gpu_temperature",
                    "C",
                    SampleStatus::Ok,
                    Some(55.0),
                ),
                custom_reading(
                    "amdgpu-sysfs",
                    "clock_sensor",
                    "graphics_clock",
                    "MHz",
                    SampleStatus::Unsupported,
                    None,
                ),
                custom_reading(
                    "drm-sysfs",
                    "card0-DP-1",
                    "connector_connected",
                    "bool",
                    SampleStatus::Unavailable,
                    None,
                ),
                custom_reading(
                    "amdgpu-sysfs",
                    "tuning",
                    "configured_core_max_clock",
                    "MHz",
                    SampleStatus::Timeout,
                    None,
                ),
            ],
        };
        let mut clocks = BTreeMap::new();
        update_clock_bounds(&mut clocks, &observation.readings);
        let ctx = egui::Context::default();
        let run = |ctx: &egui::Context, events: Vec<egui::Event>| -> Vec<(String, egui::Rect)> {
            let output = ctx.run(
                egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(
                        egui::Pos2::ZERO,
                        egui::vec2(920.0, 1200.0),
                    )),
                    events,
                    ..Default::default()
                },
                |ctx| {
                    egui::CentralPanel::default().show(ctx, |ui| {
                        show_observation(ui, &observation, true, &clocks, Duration::ZERO, |_| {
                            Duration::ZERO
                        });
                    });
                },
            );
            output
                .shapes
                .into_iter()
                .filter_map(|shape| match shape.shape {
                    egui::Shape::Text(t)
                        if shape.clip_rect.intersects(t.visual_bounding_rect()) =>
                    {
                        Some((t.galley.text().to_owned(), t.visual_bounding_rect()))
                    }
                    _ => None,
                })
                .collect()
        };
        let snapshot = |ctx: &egui::Context| {
            let _ = run(ctx, vec![]);
            run(ctx, vec![])
        };
        let click_at = |ctx: &egui::Context, pos: egui::Pos2| {
            for pressed in [true, false] {
                let _ = run(
                    ctx,
                    vec![
                        egui::Event::PointerMoved(pos),
                        egui::Event::PointerButton {
                            pos,
                            button: egui::PointerButton::Primary,
                            pressed,
                            modifiers: egui::Modifiers::NONE,
                        },
                    ],
                );
            }
        };

        // Default All / All renders all four readings.
        let initial = snapshot(&ctx);
        for expected in [
            "edge / gpu_temperature",
            "clock_sensor / graphics_clock",
            "card0-DP-1 / connector_connected",
            "tuning / configured_core_max_clock",
        ] {
            assert!(
                initial.iter().any(|(text, _)| text == expected),
                "{expected:?} missing in default All/All view"
            );
        }

        // Open Status ComboBox (first "All" button) and choose "OK".
        let all_positions: Vec<egui::Pos2> = initial
            .iter()
            .filter(|(text, _)| text == "All")
            .map(|(_, rect)| rect.center())
            .collect();
        assert_eq!(all_positions.len(), 2);
        click_at(&ctx, all_positions[0]);
        let popup_ok = snapshot(&ctx);
        // The ComboBox popup paints on a foreground layer after CentralPanel readings.
        let ok_pos = popup_ok
            .iter()
            .rfind(|(text, _)| text == "OK")
            .expect("OK option in Status popup")
            .1
            .center();
        click_at(&ctx, ok_pos);
        let filtered_ok = snapshot(&ctx);
        assert!(filtered_ok
            .iter()
            .any(|(t, _)| t == "Showing 1 of 4 readings"));
        assert!(filtered_ok
            .iter()
            .any(|(t, _)| t == "edge / gpu_temperature"));
        assert!(!filtered_ok
            .iter()
            .any(|(t, _)| t == "clock_sensor / graphics_clock"));

        // Switch Status ComboBox to "Unavailable & Unsupported".
        let status_ok_pos = filtered_ok
            .iter()
            .find(|(text, _)| text == "OK")
            .expect("Status OK button")
            .1
            .center();
        click_at(&ctx, status_ok_pos);
        let popup = snapshot(&ctx);
        let unavail_pos = popup
            .iter()
            .find(|(text, _)| text == "Unavailable & Unsupported")
            .expect("Unavailable & Unsupported option")
            .1
            .center();
        click_at(&ctx, unavail_pos);
        let filtered_status = snapshot(&ctx);
        assert!(filtered_status
            .iter()
            .any(|(t, _)| t == "Showing 2 of 4 readings"));
        assert!(filtered_status
            .iter()
            .any(|(t, _)| t == "clock_sensor / graphics_clock"));
        assert!(filtered_status
            .iter()
            .any(|(t, _)| t == "card0-DP-1 / connector_connected"));
        assert!(!filtered_status
            .iter()
            .any(|(t, _)| t == "edge / gpu_temperature"));
        assert!(!filtered_status
            .iter()
            .any(|(t, _)| t == "tuning / configured_core_max_clock"));

        // Further narrow Group ComboBox to "Display".
        let group_all_pos = filtered_status
            .iter()
            .find(|(text, _)| text == "All")
            .expect("Group All button")
            .1
            .center();
        click_at(&ctx, group_all_pos);
        let group_popup = snapshot(&ctx);
        let display_pos = group_popup
            .iter()
            .find(|(text, _)| text == "Display")
            .expect("Display option")
            .1
            .center();
        click_at(&ctx, display_pos);
        let filtered_both = snapshot(&ctx);
        assert!(filtered_both
            .iter()
            .any(|(t, _)| t == "Showing 1 of 4 readings"));
        assert!(filtered_both
            .iter()
            .any(|(t, _)| t == "card0-DP-1 / connector_connected"));
        assert!(!filtered_both
            .iter()
            .any(|(t, _)| t == "clock_sensor / graphics_clock"));

        // Clear filters restores All / All.
        let clear_pos = filtered_both
            .iter()
            .find(|(text, _)| text == "Clear filters")
            .expect("Clear filters button")
            .1
            .center();
        click_at(&ctx, clear_pos);
        let restored = snapshot(&ctx);
        assert!(restored.iter().any(|(t, _)| t == "edge / gpu_temperature"));
        assert!(restored
            .iter()
            .any(|(t, _)| t == "tuning / configured_core_max_clock"));
    }
}
