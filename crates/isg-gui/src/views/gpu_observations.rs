use super::plugins::page;
use egui::Ui;
use isg_protocol::{GpuObservation, Reading, SampleStatus, TimeBasis};
use std::collections::BTreeMap;
use std::time::Duration;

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

    let page_id = ui.make_persistent_id(("gpu-reading-page", &observation.binding, simulated));
    let mut index = ui.data(|data| data.get_temp::<usize>(page_id).unwrap_or_default());
    let visible = page(ui, "GPU readings", &mut index, observation.readings.len());
    ui.data_mut(|data| data.insert_temp(page_id, index));
    for reading in &observation.readings[visible] {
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
}
