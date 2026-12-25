//! Read the connector state exported below a bound PCI device in Linux sysfs.
use isg_protocol::{
    GpuBinding, GpuObservation, GpuVendor, Reading, SampleStatus, StreamKey, TimeBasis,
};
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read};
use std::os::fd::AsRawFd;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};

pub(crate) const PROVIDER: &str = "drm-sysfs";
const MAX_CONNECTORS: usize = 128;

fn invalid() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, "unrecognised DRM sysfs data")
}

fn directory(path: &Path) -> io::Result<File> {
    OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .open(path)
}

fn pinned(dir: &File) -> PathBuf {
    PathBuf::from(format!("/proc/self/fd/{}", dir.as_raw_fd()))
}

fn attribute(dir: &File, name: &str) -> io::Result<String> {
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NONBLOCK | libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .open(pinned(dir).join(name))?;
    if !file.metadata()?.is_file() {
        return Err(invalid());
    }
    let mut value = String::new();
    file.take(65).read_to_string(&mut value)?;
    if value.len() > 64 {
        return Err(invalid());
    }
    Ok(value.trim().to_owned())
}

fn status(err: io::Error) -> SampleStatus {
    match err.kind() {
        io::ErrorKind::NotFound | io::ErrorKind::Unsupported => SampleStatus::Unsupported,
        io::ErrorKind::PermissionDenied => SampleStatus::PermissionDenied,
        _ => SampleStatus::Unavailable,
    }
}

fn flag(dir: &File, attr: &str, on: &str, off: &str) -> Result<f64, SampleStatus> {
    match attribute(dir, attr).map_err(status)?.as_str() {
        value if value == on => Ok(1.0),
        value if value == off => Ok(0.0),
        _ => Err(SampleStatus::Unavailable),
    }
}

struct Connector {
    name: String,
    connected: Result<f64, SampleStatus>,
    enabled: Result<f64, SampleStatus>,
}

fn connectors(sys: &Path, binding: &GpuBinding) -> io::Result<Vec<Connector>> {
    let bdf = binding.bdf.as_str();
    let pci = sys.join("bus/pci/devices").join(bdf);
    let real = pci.canonicalize()?;
    if !real.starts_with(sys.join("devices"))
        || real.file_name().and_then(|n| n.to_str()) != Some(bdf)
    {
        return Err(invalid());
    }
    let device = directory(&real)?;
    let vendor = match binding.vendor {
        GpuVendor::Amd => "0x1002",
        GpuVendor::Nvidia => "0x10de",
    };
    if attribute(&device, "vendor")? != vendor {
        return Err(invalid());
    }
    let drm = directory(&pinned(&device).join("drm"))?;
    let mut found = Vec::new();
    for card in fs::read_dir(pinned(&drm))? {
        let card = card?;
        let card_name = card.file_name();
        let Some(name) = card_name.to_str() else {
            continue;
        };
        if !name
            .strip_prefix("card")
            .is_some_and(|i| !i.is_empty() && i.bytes().all(|b| b.is_ascii_digit()))
            || !card.file_type()?.is_dir()
        {
            continue;
        }
        let card = directory(&card.path())?;
        let prefix = format!("{name}-");
        for entry in fs::read_dir(pinned(&card))? {
            let entry = entry?;
            let entry_name = entry.file_name();
            let Some(name) = entry_name.to_str() else {
                continue;
            };
            let Some(output) = name.strip_prefix(&prefix) else {
                continue;
            };
            if output.is_empty()
                || name.len() > 80
                || !output
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'-')
                || !entry.file_type()?.is_dir()
            {
                continue;
            }
            if found.len() == MAX_CONNECTORS {
                return Err(invalid());
            }
            let connector = directory(&entry.path())?;
            found.push(Connector {
                name: name.to_owned(),
                connected: flag(&connector, "status", "connected", "disconnected"),
                enabled: flag(&connector, "enabled", "enabled", "disabled"),
            });
        }
    }
    let before = device.metadata()?;
    let after = fs::metadata(&pci)?;
    if (before.dev(), before.ino()) != (after.dev(), after.ino()) {
        return Err(invalid());
    }
    found.sort_by(|a, b| a.name.cmp(&b.name));
    Ok(found)
}

fn append_at(observation: &mut GpuObservation, sys: &Path, epoch: u64, now: u64) {
    let binding = &observation.binding;
    let result = connectors(sys, binding).map_err(status);
    let mut add = |channel: &str, metric: &str, unit: &str, value: Result<f64, SampleStatus>| {
        observation.readings.push(Reading {
            key: StreamKey {
                provider: PROVIDER.into(),
                device_id: binding.bdf.to_string(),
                channel_id: channel.into(),
                metric: metric.into(),
                unit: unit.into(),
            },
            bus_epoch: epoch,
            provider_epoch: binding.generation.to_string(),
            sample_seq: None,
            collected_at_mono_ns: value.is_ok().then_some(now),
            time_basis: TimeBasis::DirectRead,
            status: value.as_ref().err().copied().unwrap_or(SampleStatus::Ok),
            value: value.ok(),
            ttl_ns: 1_000_000_000,
        });
    };
    add(
        "drm",
        "connector_count",
        "count",
        result.as_ref().map(|v| v.len() as f64).map_err(|e| *e),
    );
    if let Ok(outputs) = result {
        for output in outputs {
            add(
                &output.name,
                "connector_connected",
                "bool",
                output.connected,
            );
            add(&output.name, "connector_enabled", "bool", output.enabled);
        }
    }
}

pub(crate) fn append(observation: &mut GpuObservation, epoch: u64, now: u64) {
    append_at(observation, Path::new("/sys"), epoch, now);
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink;

    #[test]
    fn connector_samples_follow_one_gpu_and_distinguish_unknown_from_off() {
        let root = tempfile::tempdir().unwrap();
        let sys = root.path();
        fs::create_dir_all(sys.join("bus/pci/devices")).unwrap();
        for (bdf, card, flags) in [
            ("0000:42:00.0", "card2", ("connected", "disabled")),
            ("0000:43:00.0", "card7", ("unknown", "enabled")),
        ] {
            let device = sys.join("devices").join(bdf);
            let output = device.join("drm").join(card).join(format!("{card}-DP-1"));
            fs::create_dir_all(&output).unwrap();
            fs::write(device.join("vendor"), "0x1002\n").unwrap();
            fs::write(output.join("status"), flags.0).unwrap();
            fs::write(output.join("enabled"), flags.1).unwrap();
            symlink(device, sys.join("bus/pci/devices").join(bdf)).unwrap();
        }
        let mut gpu = GpuObservation {
            binding: GpuBinding {
                bdf: "0000:42:00.0".parse().unwrap(),
                vendor: GpuVendor::Amd,
                uuid: None,
                generation: 3,
            },
            provider: "amdgpu-sysfs".into(),
            readings: Vec::new(),
        };
        append_at(&mut gpu, sys, 6, 20);
        gpu.validate().unwrap();
        assert_eq!(
            gpu.readings.iter().map(|r| r.value).collect::<Vec<_>>(),
            [Some(1.0), Some(1.0), Some(0.0)]
        );
        assert_eq!(gpu.readings[1].key.channel_id, "card2-DP-1");
        gpu.binding.bdf = "0000:43:00.0".parse().unwrap();
        gpu.readings.clear();
        append_at(&mut gpu, sys, 6, 22);
        assert_eq!(gpu.readings[1].status, SampleStatus::Unavailable);
        assert_eq!(gpu.readings[1].value, None);
        assert_eq!(gpu.readings[2].value, Some(1.0));
        gpu.binding.vendor = GpuVendor::Nvidia;
        gpu.readings.clear();
        append_at(&mut gpu, sys, 6, 23);
        assert_eq!(gpu.readings.len(), 1);
        assert_eq!(gpu.readings[0].status, SampleStatus::Unavailable);
    }
}
