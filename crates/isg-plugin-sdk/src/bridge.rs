use crate::{identifier, invalid};
use isg_protocol::SourceDescriptor;
use std::{io, path::Path};

/// Administrator-selected binding or synthetic capture for the shipped bridge.
#[derive(Debug, Clone, Copy)]
pub enum HidBridgeSource<'a> {
    Replay(&'a Path),
    Passive(&'a Path),
}

/// The two connectors each expose six input currents (A) and two independent
/// alarm channels (bool). The device string is the administrator's binding ID.
pub fn hid_sources(device: &str) -> io::Result<Vec<SourceDescriptor>> {
    if !identifier(device) {
        return Err(invalid("invalid HID device binding ID"));
    }
    let mut sources = Vec::with_capacity(16);
    for connector in 1..=2 {
        let group = format!("c{connector}");
        let mut add = |channel: String, metric: &str, unit: &str| {
            sources.push(SourceDescriptor {
                id: format!("{channel}.{metric}"),
                device: device.into(),
                channel,
                metric: metric.into(),
                unit: unit.into(),
                min_period_ms: 100,
                ttl_ms: crate::replay::TTL_MS,
            })
        };
        for pin in 1..=6 {
            add(format!("{group}.pin{pin}"), "current", "A");
        }
        add(group.clone(), "software_alarm", "bool");
        add(group, "firmware_alarm", "bool");
    }
    Ok(sources)
}

/// Run the reference telemetry provider under its dedicated supervisor account.
/// Physical binding metadata and replay files are root-protected. The standard
/// daemon runs with UID/GID 0 and authenticates this managed process in return.
pub async fn run_hid_bridge(
    socket: &Path,
    provider: &str,
    device: &str,
    source: HidBridgeSource<'_>,
) -> io::Result<()> {
    #[cfg(target_os = "linux")]
    {
        use crate::{
            linux::{connect, serve_stream, trusted_file, PassiveReader},
            HostCredentials,
        };
        use nix::unistd::{getegid, geteuid, getgroups};
        let gid = getegid();
        if geteuid().is_root() || gid.as_raw() == 0 || getgroups()?.iter().any(|g| *g != gid) {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "bridge requires a dedicated unprivileged UID and GID",
            ));
        }
        let stream = connect(
            socket,
            HostCredentials {
                uid: 0,
                gid: 0,
                pid: None,
            },
        )
        .await?;
        let input = match source {
            HidBridgeSource::Replay(path) => Input::Replay {
                capture: crate::HidReplay::from_reader(io::BufReader::new(trusted_file(path)?))?,
                started_ns: None,
            },
            HidBridgeSource::Passive(path) => Input::Passive {
                reader: Some(PassiveReader::open(path, socket, device)?),
                state: crate::replay::HidState::default(),
                lost_at: None,
            },
        };
        let mut backend = Bridge {
            provider: provider.into(),
            sources: hid_sources(device)?,
            input,
        };
        serve_stream(stream, provider, &mut backend).await
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = (socket, provider, device, source);
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "passive provider requires Linux",
        ))
    }
}

#[cfg(any(target_os = "linux", test))]
enum Input {
    Replay {
        capture: crate::HidReplay,
        started_ns: Option<u64>,
    },
    #[cfg(target_os = "linux")]
    Passive {
        reader: Option<crate::linux::PassiveReader>,
        state: crate::replay::HidState,
        lost_at: Option<u64>,
    },
}

#[cfg(any(target_os = "linux", test))]
impl Input {
    fn sample(&mut self, now: u64) -> io::Result<(crate::HidObservation, bool)> {
        match self {
            Self::Replay {
                capture,
                started_ns,
            } => {
                let elapsed = now.saturating_sub(*started_ns.get_or_insert(now));
                Ok((
                    capture.at(capture.first_mono_ns().saturating_add(elapsed))?,
                    true,
                ))
            }
            #[cfg(target_os = "linux")]
            Self::Passive {
                reader,
                state,
                lost_at,
            } => {
                if lost_at.is_some_and(|at| now.saturating_sub(at) >= 1_000_000_000) {
                    return Err(io::Error::new(
                        io::ErrorKind::NotConnected,
                        "passive input requires a new authenticated session",
                    ));
                }
                if let Some(device) = reader {
                    for _ in 0..32 {
                        match device.next_input() {
                            Ok(Some((at, input))) => state.input(input, at)?,
                            Ok(None) => break,
                            Err(_) => {
                                state.disconnect();
                                *lost_at = Some(now);
                                *reader = None;
                                break;
                            }
                        }
                    }
                }
                Ok((state.snapshot(crate::linux::boottime_ns()?), false))
            }
        }
    }
}

#[cfg(any(target_os = "linux", test))]
struct Bridge {
    provider: String,
    sources: Vec<SourceDescriptor>,
    input: Input,
}

#[cfg(any(target_os = "linux", test))]
impl crate::TelemetryProvider for Bridge {
    fn sources(&self) -> &[SourceDescriptor] {
        &self.sources
    }

    fn poll(
        &mut self,
        ids: &[String],
        now_mono_ns: u64,
    ) -> io::Result<Vec<isg_protocol::PluginSampleV2>> {
        use isg_protocol::{PluginSampleV2, PluginStatus, TimeBasis};
        let (observation, synthetic) = self.input.sample(now_mono_ns)?;
        ids.iter()
            .map(|id| {
                let i = self
                    .sources
                    .iter()
                    .position(|s| &s.id == id)
                    .ok_or_else(|| invalid("unregistered HID source"))?;
                let c = &observation.connectors[i / 8];
                let (value, seq, at, stale) = match i % 8 {
                    0..=5 => (
                        c.currents_ma[i % 8].map(|ma| f64::from(ma) / 1000.0),
                        c.current_seq,
                        c.current_at_mono_ns,
                        c.currents_stale,
                    ),
                    6 => (
                        c.software_alarm.map(|b| f64::from(u8::from(b))),
                        c.current_seq,
                        c.current_at_mono_ns,
                        c.currents_stale,
                    ),
                    _ => (
                        c.firmware_alarm.map(|b| f64::from(u8::from(b))),
                        c.firmware_seq,
                        c.firmware_at_mono_ns,
                        c.firmware_stale,
                    ),
                };
                let ageable = !synthetic && value.is_some();
                Ok(PluginSampleV2 {
                    id: id.clone(),
                    provider: self.provider.clone(),
                    status: if value.is_some() {
                        PluginStatus::Ok
                    } else {
                        PluginStatus::Unavailable
                    },
                    value,
                    sample_seq: if ageable { seq } else { None },
                    collected_at_mono_ns: if ageable { at } else { None },
                    time_basis: if ageable {
                        TimeBasis::DirectRead
                    } else {
                        TimeBasis::Unknown
                    },
                    ttl_ms: crate::replay::TTL_MS,
                    stale: !ageable || stale,
                })
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{HidInput, HidRecord, HidReplay, TelemetryProvider};
    use isg_protocol::{PluginStatus, TimeBasis};

    #[test]
    fn bridge_declares_fixed_metrics_and_replay_cannot_gain_boot_clock_freshness() {
        let sources = hid_sources("psu-a").unwrap();
        assert_eq!(sources.len(), 16);
        assert_eq!(
            (&*sources[0].channel, &*sources[0].metric, &*sources[0].unit),
            ("c1.pin1", "current", "A")
        );
        assert_eq!(sources[15].id, "c2.firmware_alarm");
        let row = HidRecord::input(
            10,
            &HidInput::Currents {
                connector: 1,
                milliamps: [Some(12_001); 6],
            },
        )
        .unwrap();
        let capture =
            HidReplay::from_reader(std::io::Cursor::new(serde_json::to_vec(&row).unwrap()))
                .unwrap();
        let mut backend = Bridge {
            sources,
            provider: "passive".into(),
            input: Input::Replay {
                capture,
                started_ns: None,
            },
        };
        for now in [9, 10_000_000_000] {
            let rows = backend
                .poll(
                    &[
                        "c1.pin1.current".into(),
                        "c1.software_alarm".into(),
                        "c1.firmware_alarm".into(),
                    ],
                    now,
                )
                .unwrap();
            assert_eq!(rows[0].value, Some(12.001));
            assert_eq!(rows[1].value, Some(1.0));
            assert_eq!(rows[2].status, PluginStatus::Unavailable);
            assert!(rows.iter().all(|r| r.stale
                && r.sample_seq.is_none()
                && r.collected_at_mono_ns.is_none()
                && r.time_basis == TimeBasis::Unknown));
        }
        assert!(backend.poll(&["unregistered".into()], 10).is_err());
        assert!(hid_sources("../psu").is_err());
    }
}
