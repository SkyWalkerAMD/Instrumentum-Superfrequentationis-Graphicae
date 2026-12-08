use crate::os::{instance_id, os_error};
use crate::service::conflict;
use isg_protocol::{DeviceIdentity, IsgError, IsgResult, PciBdf, ScanLimits};
use isg_scanner_engine::ScanBaseline;
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    fs::{self, File, OpenOptions},
    io::{Read, Write},
    os::unix::fs::{MetadataExt, OpenOptionsExt},
    path::Path,
};

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Recovery {
    pub(crate) identity: DeviceIdentity,
    pub(crate) boot: String,
    pub(crate) job_id: u64,
    pub(crate) limits: ScanLimits,
    pub(crate) baseline: ScanBaseline,
    // A guarded scan can lose power between observing an alarm and syncing
    // its decision. Retain the existing emergency policy's ceiling in advance.
    #[serde(default)]
    pub(crate) guarded_recovery_mw: Option<u32>,
    #[serde(default)]
    pub(crate) protection_ceiling_mw: Option<u32>,
    #[serde(skip)]
    pub(crate) protection_fault: bool,
    #[serde(skip)]
    pub(crate) orphaned: bool,
}

fn name(bdf: &PciBdf) -> String {
    format!("scan-{}.json", bdf.as_str().replace(':', "_"))
}

pub(crate) fn read(dir: &Path) -> IsgResult<BTreeMap<PciBdf, Recovery>> {
    // ConfigStore has already checked the ownership and protection of this path.
    let mut rows = BTreeMap::new();
    for entry in fs::read_dir(dir).map_err(os_error)? {
        let entry = entry.map_err(os_error)?;
        let filename = entry.file_name();
        let Some(filename) = filename
            .to_str()
            .filter(|f| f.starts_with("scan-") && f.ends_with(".json"))
        else {
            continue;
        };
        let file = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_NONBLOCK)
            .open(entry.path())
            .map_err(os_error)?;
        let metadata = file.metadata().map_err(os_error)?;
        if !metadata.is_file()
            || metadata.nlink() != 1
            || metadata.mode() & 0o077 != 0
            || metadata.uid() != nix::unistd::geteuid().as_raw()
            || metadata.len() > 131_072
        {
            return Err(conflict("untrusted scan recovery record"));
        }
        let mut data = Vec::new();
        file.take(131_073)
            .read_to_end(&mut data)
            .map_err(os_error)?;
        let mut row: Recovery = serde_json::from_slice(&data)
            .map_err(|_| IsgError::invalid("invalid scan recovery record"))?;
        row.orphaned = true;
        if row.job_id == 0
            || row.boot.is_empty()
            || name(&row.identity.bdf) != filename
            || row.guarded_recovery_mw == Some(0)
            || row.protection_ceiling_mw == Some(0)
        {
            return Err(conflict("scan recovery identity mismatch"));
        }
        rows.insert(row.identity.bdf.clone(), row);
    }
    Ok(rows)
}

pub(crate) fn save(dir: &Path, row: &Recovery) -> IsgResult<()> {
    let target = dir.join(name(&row.identity.bdf));
    if target.try_exists().map_err(os_error)? {
        return Err(conflict("a scan recovery record already exists"));
    }
    persist(dir, row)
}

pub(crate) fn persist(dir: &Path, row: &Recovery) -> IsgResult<()> {
    let target = dir.join(name(&row.identity.bdf));
    let temporary = dir.join(format!(".scan-{:x}.tmp", instance_id().map_err(os_error)?));
    let data = serde_json::to_vec(row).map_err(|_| IsgError::invalid("invalid scan snapshot"))?;
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .open(&temporary)
        .map_err(os_error)?;
    let result = (|| {
        file.write_all(&data)?;
        file.sync_all()?;
        fs::rename(&temporary, target)?;
        File::open(dir)?.sync_all()
    })();
    if result.is_err() {
        let _ = fs::remove_file(temporary);
    }
    result.map_err(os_error)
}

pub(crate) fn finish(dir: &Path, device: &PciBdf) -> IsgResult<()> {
    fs::remove_file(dir.join(name(device))).map_err(os_error)?;
    File::open(dir)
        .and_then(|dir| dir.sync_all())
        .map_err(os_error)
}
