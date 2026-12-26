use crate::state::Store;
use egui::{Color32, Id, RichText, Ui};
use egui_plot::{Line, Plot, Points};
use isg_protocol::{Sample, SampleStatus, StreamKey, TimeBasis};
use std::collections::BTreeMap;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub(crate) enum Group {
    #[default]
    Frequency,
    Temperature,
    Power,
    Fans,
    Throttling,
}

impl Group {
    const ALL: [(Self, &'static str); 5] = [
        (Self::Frequency, "Clocks"),
        (Self::Temperature, "Temperatures"),
        (Self::Power, "Power"),
        (Self::Fans, "Fans"),
        (Self::Throttling, "Throttling"),
    ];
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Sensor {
    CoreClock,
    MemoryClock,
    CoreTemp,
    Hotspot,
    MemoryTemp,
    MemoryJunction,
    ChipTemp,
    PowerDraw,
    MechanicalRpm,
    ThermalLimit,
    ClockReasons,
    Other,
}

fn indexed_location(name: &str, marker: &str) -> bool {
    name.match_indices(marker).any(|(at, _)| {
        let suffix = name[at + marker.len()..].trim_start_matches(['.', '_', '-', ' ', '#', '[']);
        let id = suffix
            .split(|c: char| !c.is_ascii_alphanumeric())
            .next()
            .unwrap_or("");
        id.as_bytes().first().is_some_and(u8::is_ascii_digit)
    })
}

fn classify(key: &StreamKey) -> Option<(Group, Sensor)> {
    let metric = key.metric.to_ascii_lowercase();
    let channel = key.channel_id.to_ascii_lowercase();
    let named = format!("{channel}.{metric}");
    let memory = ["memory", "vram", "gddr"]
        .iter()
        .any(|name| named.contains(name));

    if metric.contains("throttl")
        || metric.starts_with("clock_reason_")
        || (metric.contains("clock") && metric.contains("event_reason"))
        || metric.contains("limit_active")
    {
        let sensor = if metric == "thermal_limit_active" {
            Sensor::ThermalLimit
        } else {
            Sensor::ClockReasons
        };
        return Some((Group::Throttling, sensor));
    }
    if metric.contains("temp") || ["C", "°C", "m°C", "degC"].contains(&key.unit.as_str()) {
        let numbered_memory_channel =
            ["vram", "memory", "gddr7.", "gddr6x."]
                .iter()
                .any(|prefix| {
                    channel.strip_prefix(prefix).is_some_and(|s| {
                        let s = s.trim_start_matches(['.', '_', '-']);
                        !s.is_empty() && s.bytes().all(|c| c.is_ascii_digit())
                    })
                });
        let summary = [
            "max",
            "peak",
            "average",
            "mean",
            "threshold",
            "limit",
            "highest",
            "shutdown",
            "slowdown",
        ]
        .iter()
        .any(|name| metric.contains(name));
        let sensor = if summary {
            Sensor::Other
        } else if memory
            && (numbered_memory_channel
                || ["chip", "die"]
                    .iter()
                    .any(|marker| indexed_location(&named, marker)))
        {
            Sensor::ChipTemp
        } else if !memory
            && (named.contains("hotspot")
                || named.contains("hot_spot")
                || named.contains("hot spot"))
        {
            Sensor::Hotspot
        } else if memory && named.contains("junction") {
            Sensor::MemoryJunction
        } else if memory {
            Sensor::MemoryTemp
        } else if matches!(metric.as_str(), "gpu_temperature" | "core_temperature")
            || (matches!(channel.as_str(), "gpu" | "core")
                && matches!(metric.as_str(), "temperature" | "temp"))
        {
            Sensor::CoreTemp
        } else {
            Sensor::Other
        };
        return Some((Group::Temperature, sensor));
    }
    if channel.starts_with("fan") || metric.contains("rpm") || metric.starts_with("fan_") {
        let sensor = if matches!(metric.as_str(), "mechanical_rpm" | "tachometer_rpm") {
            Sensor::MechanicalRpm
        } else {
            Sensor::Other
        };
        return Some((Group::Fans, sensor));
    }
    if metric.contains("power") || matches!(key.unit.as_str(), "W" | "mW") {
        let sensor = if matches!(
            metric.as_str(),
            "power_usage" | "power_instant" | "power_average_1s" | "power" | "power_draw"
        ) {
            Sensor::PowerDraw
        } else {
            Sensor::Other
        };
        return Some((Group::Power, sensor));
    }
    if metric.contains("clock") || metric.contains("freq") {
        let policy = [
            "offset",
            "target",
            "limit",
            "locked",
            "requested",
            "max",
            "min",
            "boost",
            "base",
        ]
        .iter()
        .any(|name| metric.contains(name));
        let sensor = if policy {
            Sensor::Other
        } else if memory {
            Sensor::MemoryClock
        } else if ["core", "graphics", "gpu"]
            .iter()
            .any(|name| named.contains(name))
        {
            Sensor::CoreClock
        } else {
            Sensor::Other
        };
        return Some((Group::Frequency, sensor));
    }
    None
}

fn title(key: &StreamKey, sensor: Sensor) -> String {
    let named = match (sensor, key.metric.as_str()) {
        (Sensor::CoreClock, _) => "Core clock",
        (Sensor::MemoryClock, _) => "Memory clock",
        (Sensor::CoreTemp, _) => "GPU core",
        (Sensor::Hotspot, _) => "GPU hotspot",
        (Sensor::MemoryJunction, _) => "Memory junction",
        (Sensor::MemoryTemp, "memory_temperature") if key.channel_id == "memory" => {
            "Memory temperature (aggregate)"
        }
        (Sensor::MemoryTemp, _) => "Memory temperature",
        (Sensor::ChipTemp, _) => "VRAM chip",
        (_, "gpu_max_temperature") => "GPU maximum sensor",
        (_, "slowdown_temperature") => "Slowdown threshold",
        (_, "shutdown_temperature") => "Shutdown threshold",
        (_, "power_usage") => "Driver power reading",
        (_, "power_instant") => "Instantaneous power",
        (_, "power_average_1s") => "Average power (1 s)",
        (_, "power_limit") => "Configured power limit",
        (_, "enforced_power_limit") => "Enforced power limit",
        (_, "thermal_limit_active") => "Thermal slowdown active",
        (_, "manual") => "Manual fan policy",
        (_, "target") => "Fan target",
        (_, "driver_speed") => "Driver fan speed",
        (_, "expected_rpm") => "Expected fan speed",
        (Sensor::MechanicalRpm, _) => "Measured fan speed",
        _ => return key.metric.replace('_', " "),
    };
    named.into()
}

fn chart_unit(unit: &str) -> &str {
    match unit {
        "mW" => "W",
        "C" | "degC" | "m°C" => "°C",
        _ => unit,
    }
}

fn in_chart_units(value: f64, unit: &str) -> f64 {
    if matches!(unit, "mW" | "m°C") {
        value / 1000.0
    } else {
        value
    }
}

fn value_text(sample: &Sample) -> String {
    let Some(value) = sample.value.filter(|v| v.is_finite()) else {
        return "—".into();
    };
    let unit = chart_unit(&sample.key.unit);
    let value = in_chart_units(value, &sample.key.unit);
    if unit == "bool" && (value == 0.0 || value == 1.0) {
        return if value == 0.0 {
            "False (0)"
        } else {
            "True (1)"
        }
        .into();
    }
    if value.fract() == 0.0 {
        format!("{value:.0} {unit}")
    } else if value.abs() < 0.001 {
        format!("{value:.2e} {unit}")
    } else {
        let rounded = format!("{value:.3}");
        format!(
            "{} {unit}",
            rounded.trim_end_matches('0').trim_end_matches('.')
        )
    }
}

fn quality(sample: &Sample, fresh: bool) -> &'static str {
    match (fresh, sample.last_status) {
        (true, SampleStatus::Ok) => "Fresh",
        (true, SampleStatus::Pending) => "Fresh · read pending",
        (_, SampleStatus::Pending) => "Stale · pending",
        (_, SampleStatus::Timeout) => "Stale · timeout",
        (_, SampleStatus::Unavailable) => "Stale · unavailable",
        (_, SampleStatus::Unsupported) if sample.value.is_some() => "Stale · unsupported",
        (_, SampleStatus::Unsupported) => "Unsupported",
        (_, SampleStatus::PermissionDenied) => "Stale · permission denied",
        (_, SampleStatus::UnknownTime) => "Stale · unknown time",
        _ => "Stale",
    }
}

fn color(index: usize, dark: bool) -> Color32 {
    let colors = if dark {
        [
            [86, 207, 200],
            [249, 172, 93],
            [129, 180, 252],
            [211, 158, 237],
            [159, 205, 108],
            [245, 147, 150],
        ]
    } else {
        [
            [0, 108, 103],
            [161, 83, 9],
            [43, 96, 168],
            [131, 58, 154],
            [65, 110, 35],
            [168, 51, 64],
        ]
    };
    if let Some(&[r, g, b]) = colors.get(index) {
        Color32::from_rgb(r, g, b)
    } else {
        let hue = (0.17 + (index - colors.len()) as f32 * 0.618_034).fract();
        egui::ecolor::Hsva::new(
            hue,
            if dark { 0.50 } else { 0.75 },
            if dark { 0.93 } else { 0.56 },
            1.0,
        )
        .into()
    }
}

// Only connect observations that can belong to a continuous, valid acquisition interval.
// A repeated sample sequence is the same observation even if it was published again.
fn segments<'a>(
    history: impl Iterator<Item = &'a Sample>,
    current: &'a Sample,
    now: u64,
) -> Vec<Vec<[f64; 2]>> {
    let mut lines = Vec::new();
    let mut line = Vec::new();
    let mut previous: Option<(u64, u64, u64)> = None;
    for s in history.chain(std::iter::once(current)) {
        let point = s
            .collected_at_mono_ns
            .zip(s.sample_seq)
            .zip(s.value)
            .filter(|((at, seq), v)| {
                s.key == current.key
                    && s.bus_epoch == current.bus_epoch
                    && !s.provider_epoch.is_empty()
                    && s.provider_epoch == current.provider_epoch
                    && *at <= now
                    && *seq > 0
                    && v.is_finite()
                    && !s.stale
                    && s.time_basis != TimeBasis::Unknown
                    && matches!(s.last_status, SampleStatus::Ok | SampleStatus::Pending)
            });
        if let Some(((at, seq), value)) = point {
            if previous.is_some_and(|(prev_at, prev_seq, _)| (at, seq) == (prev_at, prev_seq)) {
                continue;
            }
            if previous.is_some_and(|(prev_at, prev_seq, ttl)| {
                seq <= prev_seq || at < prev_at || at.saturating_sub(prev_at) >= ttl
            }) && !line.is_empty()
            {
                lines.push(std::mem::take(&mut line));
            }
            line.push([
                -(now.saturating_sub(at) as f64) / 1e9,
                in_chart_units(value, &s.key.unit),
            ]);
            previous = Some((at, seq, s.ttl_ns));
        } else {
            if !line.is_empty() {
                lines.push(std::mem::take(&mut line));
            }
            previous = None;
        }
    }
    if !line.is_empty() {
        lines.push(line);
    }
    lines
}

fn plot(
    ui: &mut Ui,
    store: &Store,
    group: Group,
    unit: &str,
    series: &[(usize, &Sample)],
    now: u64,
) {
    let dark = ui.visuals().dark_mode;
    let epoch = store.telemetry.as_ref().map(|frame| frame.bus_epoch);
    let id = ("isg_scope", store.selection_epoch(), epoch, group, unit);
    let traces: Vec<_> = series
        .iter()
        .filter_map(|&(index, sample)| {
            let history = store.history.get(&sample.key).into_iter().flatten();
            let lines = segments(history, sample, now);
            (!lines.is_empty()).then_some((index, &sample.key, lines))
        })
        .collect();
    if traces.is_empty() {
        ui.weak(format!("No timestamped readings to plot ({unit})"));
        return;
    }
    Plot::new(id)
        .height(150.0)
        .allow_drag(false)
        .allow_scroll(false)
        .allow_zoom(false)
        .allow_boxed_zoom(false)
        .include_x(0.0)
        .x_axis_label("Time from now (s)")
        .y_axis_label(unit)
        .label_formatter(move |name, point| {
            format!("{name}\n{:.3} s  ·  {:.3} {unit}", point.x, point.y)
        })
        .show(ui, |plot_ui| {
            for (index, key, lines) in traces {
                let name = format!(
                    "{} / {} / {} / {} [{}]",
                    key.provider, key.device_id, key.channel_id, key.metric, key.unit
                );
                for (i, line) in lines.into_iter().enumerate() {
                    let item_id = Id::new((key, i));
                    if line.len() == 1 || unit == "bool" || group == Group::Throttling {
                        plot_ui.points(
                            Points::new(&name, line)
                                .id(item_id)
                                .color(color(index, dark))
                                .radius(2.8_f32),
                        );
                    } else {
                        plot_ui.line(
                            Line::new(&name, line)
                                .id(item_id)
                                .color(color(index, dark))
                                .width(1.8_f32),
                        );
                    }
                }
            }
        });
}

fn source_row(ui: &mut Ui, store: &Store, index: usize, sensor: Sensor, sample: &Sample) {
    let key = &sample.key;
    let fresh = store.sample_is_fresh(sample);
    let text = value_text(sample);
    ui.horizontal_wrapped(|ui| {
        ui.colored_label(color(index, ui.visuals().dark_mode), "■");
        if sensor == Sensor::ChipTemp {
            let memory = store
                .selected_caps()
                .and_then(|c| c.capabilities.get("memory_type"))
                .map_or("VRAM", String::as_str);
            let location = if matches!(key.channel_id.as_str(), "gpu" | "vram" | "memory") {
                &key.metric
            } else {
                &key.channel_id
            };
            ui.strong(format!("{memory} chip · {location}"));
        } else {
            ui.strong(title(key, sensor));
        }
        ui.monospace(if !fresh && sample.value.is_some() {
            format!("Last {text}")
        } else {
            text
        });
        if fresh {
            ui.small(quality(sample, fresh));
        } else {
            ui.label(
                RichText::new(quality(sample, fresh))
                    .small()
                    .color(ui.visuals().warn_fg_color),
            );
        }
    });
    let collected = sample.collected_at_mono_ns.map_or_else(
        || "no acquisition time".into(),
        |time| {
            format!(
                "t = {}.{:03} s",
                time / 1_000_000_000,
                time % 1_000_000_000 / 1_000_000
            )
        },
    );
    ui.small(format!(
        "{} / {} / {} [{}]  ·  {collected}",
        key.provider, key.channel_id, key.metric, key.unit
    ))
    .on_hover_ui(|ui| {
        ui.strong(&key.device_id);
        ui.label(format!(
            "Provider epoch {} · bus epoch {}",
            sample.provider_epoch, sample.bus_epoch
        ));
        ui.label(match sample.time_basis {
            TimeBasis::DirectRead => "Direct hardware read",
            TimeBasis::SourceSample => "Provider acquisition time",
            TimeBasis::Unknown => "Time basis unknown",
        });
        if let Some(at) = sample.collected_at_mono_ns {
            ui.label(format!("Collected at {at} ns"));
            if let Some(age) = store.server_now_ns().and_then(|now| now.checked_sub(at)) {
                ui.label(format!("Age {:.3} s", age as f64 / 1e9));
            }
        }
        if let Some(at) = sample.last_attempt_mono_ns {
            ui.label(format!("Last attempt {at} ns"));
        }
        ui.label(format!("Source TTL {} ns", sample.ttl_ns));
    });
}

fn missing(ui: &mut Ui, group: Group, samples: &[(Sensor, &Sample)], store: &Store) {
    let memory = store
        .selected_caps()
        .and_then(|c| c.capabilities.get("memory_type"))
        .map_or("VRAM", String::as_str);
    let chip = format!("Individual {memory} chip temperatures");
    if group == Group::Fans {
        if let Some(caps) = store.selected_caps().filter(|caps| !caps.fans.is_empty()) {
            for fan in &caps.fans {
                let channel = format!("fan{}", fan.index);
                if !samples.iter().any(|(s, sample)| {
                    *s == Sensor::MechanicalRpm && sample.key.channel_id == channel
                }) {
                    ui.weak(format!("Fan {} measured speed  —  Not reported", fan.index));
                }
            }
            return;
        }
    }
    let expected: &[(Sensor, &str)] = match group {
        Group::Frequency => &[
            (Sensor::CoreClock, "Core clock"),
            (Sensor::MemoryClock, "Memory clock"),
        ],
        Group::Temperature => &[
            (Sensor::CoreTemp, "GPU core"),
            (Sensor::Hotspot, "GPU hotspot"),
            (Sensor::MemoryTemp, "Memory temperature"),
            (Sensor::MemoryJunction, "Memory junction"),
            (Sensor::ChipTemp, &chip),
        ],
        Group::Power => &[(Sensor::PowerDraw, "Measured power draw")],
        Group::Fans => &[(Sensor::MechanicalRpm, "Measured fan speed")],
        Group::Throttling => &[
            (Sensor::ThermalLimit, "Thermal slowdown"),
            (Sensor::ClockReasons, "Other clock-event reasons"),
        ],
    };
    for (kind, name) in expected {
        if !samples.iter().any(|(s, _)| s == kind) {
            ui.weak(format!("{name}  —  Not reported"));
        }
    }
}

pub(crate) fn show(ui: &mut Ui, store: &Store, group: &mut Group) {
    ui.heading("Live telemetry");
    ui.horizontal_wrapped(|ui| {
        for (item, name) in Group::ALL {
            ui.selectable_value(group, item, name);
        }
    });
    ui.separator();
    let Some(frame) = &store.telemetry else {
        ui.weak("Waiting for a telemetry frame");
        return;
    };
    let mut samples: Vec<_> = frame
        .samples
        .iter()
        .filter_map(|s| {
            let (kind, sensor) = classify(&s.key)?;
            (kind == *group && s.bus_epoch == frame.bus_epoch).then_some((sensor, s))
        })
        .collect();
    samples.sort_by(|a, b| a.1.key.cmp(&b.1.key));
    let mut units: BTreeMap<&str, Vec<_>> = BTreeMap::new();
    for (index, (_, sample)) in samples.iter().enumerate() {
        units
            .entry(chart_unit(&sample.key.unit))
            .or_default()
            .push((index, *sample));
    }
    let now = store.server_now_ns().unwrap_or(frame.published_at_mono_ns);
    for (unit, series) in units {
        plot(ui, store, *group, unit, &series, now);
    }
    for (i, &(sensor, sample)) in samples.iter().enumerate() {
        source_row(ui, store, i, sensor, sample);
        ui.separator();
    }
    missing(ui, *group, &samples, store);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(channel: &str, metric: &str, unit: &str) -> StreamKey {
        StreamKey {
            provider: "board".into(),
            device_id: "card".into(),
            channel_id: channel.into(),
            metric: metric.into(),
            unit: unit.into(),
        }
    }

    fn sample(seq: u64, at: u64, value: Option<f64>) -> Sample {
        Sample {
            key: key("gpu", "power_usage", "mW"),
            bus_epoch: 3,
            provider_epoch: "board-a".into(),
            sample_seq: Some(seq),
            value,
            collected_at_mono_ns: Some(at),
            time_basis: TimeBasis::SourceSample,
            last_attempt_mono_ns: Some(at),
            last_status: SampleStatus::Ok,
            ttl_ns: 10_000_000_000,
            stale: false,
        }
    }

    #[test]
    fn temperatures_and_fans_keep_the_measurement_identity() {
        let sensor = |c, m, u| classify(&key(c, m, u)).unwrap().1;
        assert_eq!(sensor("gpu", "gpu_max_temperature", "C"), Sensor::Other);
        assert_eq!(sensor("gpu", "hotspot_temperature", "C"), Sensor::Hotspot);
        assert_eq!(
            sensor("memory", "memory_temperature", "C"),
            Sensor::MemoryTemp
        );
        assert_eq!(
            sensor("memory", "memory_junction_temperature", "C"),
            Sensor::MemoryJunction
        );
        assert_eq!(sensor("gddr7.chip3", "temperature", "C"), Sensor::ChipTemp);
        assert_eq!(sensor("vram12", "temperature", "C"), Sensor::ChipTemp);
        assert_eq!(sensor("memory", "chip_max_temperature", "C"), Sensor::Other);
        assert_ne!(
            sensor("memory", "hotspot_temperature", "C"),
            Sensor::Hotspot
        );
        assert_ne!(sensor("memory", "clock_offset", "MHz"), Sensor::MemoryClock);
        assert_eq!(
            sensor("gpu", "thermal_limit_active", "bool"),
            Sensor::ThermalLimit
        );
        assert_eq!(sensor("fan0", "expected_rpm", "RPM"), Sensor::Other);
        assert_eq!(
            sensor("fan0", "mechanical_rpm", "RPM"),
            Sensor::MechanicalRpm
        );
    }

    #[test]
    fn all_nine_clock_reason_metrics_classify_into_throttling() {
        let reasons = [
            "clock_reason_gpu_idle",
            "clock_reason_applications_clocks_setting",
            "clock_reason_software_power_cap",
            "clock_reason_sync_boost",
            "clock_reason_hardware_slowdown",
            "clock_reason_software_thermal_slowdown",
            "clock_reason_hardware_thermal_slowdown",
            "clock_reason_hardware_power_brake",
            "clock_reason_display_clock_setting",
        ];
        assert_eq!(reasons.len(), 9);
        for metric in reasons {
            let classified = classify(&key("gpu", metric, "bool"));
            assert_eq!(
                classified,
                Some((Group::Throttling, Sensor::ClockReasons)),
                "{metric} must classify into Group::Throttling"
            );
        }
        assert_eq!(
            classify(&key("gpu", "CLOCK_REASON_SOFTWARE_POWER_CAP", "bool")),
            Some((Group::Throttling, Sensor::ClockReasons))
        );
        assert_eq!(
            classify(&key("gpu", "power_usage", "mW")),
            Some((Group::Power, Sensor::PowerDraw))
        );
        assert_eq!(
            classify(&key("graphics", "clock", "MHz")),
            Some((Group::Frequency, Sensor::CoreClock))
        );
    }

    #[test]
    fn plot_uses_raw_collection_times_and_breaks_failure_and_expiration_gaps() {
        let sec = 1_000_000_000;
        let first = sample(1, 4 * sec, Some(125_500.0));
        let mut failed = first.clone();
        failed.last_status = SampleStatus::Timeout;
        failed.stale = true;
        let second = sample(2, 8 * sec, Some(0.0));
        let third = sample(3, 18 * sec, Some(7_000.0));
        let history = [&first, &first, &failed, &second, &third];
        assert_eq!(
            segments(history.into_iter(), &third, 20 * sec),
            vec![vec![[-16.0, 125.5]], vec![[-12.0, 0.0]], vec![[-2.0, 7.0]]]
        );
        assert_eq!(value_text(&sample(1, 0, None)), "—");
        assert_eq!(value_text(&first), "125.5 W");
        assert_eq!(quality(&failed, false), "Stale · timeout");
        assert_eq!(quality(&first, false), "Stale");
    }

    #[test]
    fn plot_rejects_other_sources_epochs_and_unusable_timestamps() {
        let current = sample(8, 7, Some(0.0));
        let mut provider = current.clone();
        provider.key.provider = "other board".into();
        let mut bus = current.clone();
        bus.bus_epoch = 2;
        let mut source = current.clone();
        source.provider_epoch = "old".into();
        let mut unknown = current.clone();
        unknown.time_basis = TimeBasis::Unknown;
        let future = sample(7, 20, Some(99.0));
        let missing = sample(6, 5, None);
        let history = [&provider, &bus, &source, &unknown, &future, &missing];
        assert_eq!(
            segments(history.into_iter(), &current, 7),
            vec![vec![[0.0, 0.0]]]
        );
        assert!(segments(std::iter::empty(), &missing, 7).is_empty());
    }
}
