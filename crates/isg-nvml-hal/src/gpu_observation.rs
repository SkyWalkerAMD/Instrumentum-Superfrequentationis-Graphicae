use isg_protocol::{Reading, SampleStatus, TimeBasis};

/// Keep the measurement in its source unit alongside decimal GB/s. Drivers
/// that spell the prefix ambiguously still provide a usable raw observation.
pub fn pcie_observations(readings: &mut Vec<Reading>) {
    let mut normalized = Vec::new();
    for raw in readings.iter_mut().filter(|r| r.key.channel_id == "pcie") {
        let direction = match raw.key.metric.as_str() {
            "transmit" => "transmit",
            "receive" => "receive",
            _ => continue,
        };
        let mut rate = raw.clone();
        raw.key.metric = format!("{direction}_native");
        rate.key.metric = format!("{direction}_gb_s");
        rate.key.unit = "GB/s".into();
        let bytes_per_unit = match raw.key.unit.as_str() {
            "B/s" => Some(1.0),
            "kB/s" => Some(1_000.0),
            "KiB/s" => Some(1_024.0),
            _ => None,
        };
        rate.value = raw.value.and_then(|value| {
            let gb_s = value * (bytes_per_unit? / 1_000_000_000.0);
            (raw.status == SampleStatus::Ok && value >= 0.0 && gb_s.is_finite()).then_some(gb_s)
        });
        if rate.value.is_none() {
            if rate.status == SampleStatus::Ok {
                rate.status = SampleStatus::Unavailable;
            }
            rate.sample_seq = None;
            rate.collected_at_mono_ns = None;
            rate.time_basis = TimeBasis::Unknown;
        }
        normalized.push(rate);
    }
    readings.extend(normalized);
}

#[cfg(test)]
mod tests {
    use super::*;
    use isg_protocol::StreamKey;

    #[test]
    fn decimal_binary_and_unknown_prefixes_preserve_the_native_observation() {
        for (unit, value, expected) in [
            ("B/s", 1_000_000_000.0, Some(1.0)),
            ("kB/s", 1_000_000.0, Some(1.0)),
            ("KiB/s", 976_562.5, Some(1.0)),
            ("KB/s", 1_000_000.0, None),
        ] {
            let original = Reading {
                key: StreamKey {
                    provider: "fixture".into(),
                    device_id: "gpu-a".into(),
                    channel_id: "pcie".into(),
                    metric: "transmit".into(),
                    unit: unit.into(),
                },
                bus_epoch: 1,
                provider_epoch: "1".into(),
                sample_seq: Some(3),
                value: Some(value),
                collected_at_mono_ns: Some(15),
                time_basis: TimeBasis::SourceSample,
                status: SampleStatus::Ok,
                ttl_ns: 200_000_000,
            };
            let mut readings = vec![original];
            pcie_observations(&mut readings);
            let (raw, rate) = (&readings[0], &readings[1]);
            assert_eq!((raw.key.unit.as_str(), raw.value), (unit, Some(value)));
            assert_eq!(
                (rate.key.metric.as_str(), rate.key.unit.as_str(), rate.value),
                ("transmit_gb_s", "GB/s", expected)
            );
            assert_eq!(rate.collected_at_mono_ns, expected.map(|_| 15));
            assert_eq!(rate.status == SampleStatus::Ok, expected.is_some());
        }
    }
}
