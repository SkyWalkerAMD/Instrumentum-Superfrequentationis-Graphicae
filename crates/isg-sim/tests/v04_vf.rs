#![cfg(target_os = "linux")]

mod common;

use isg_nvml_hal::{GpuBackend, VfSample, DEFAULT_VF_CACHE_MS};
use isg_protocol::v04::{VfAdjustment, VfDomain, VfTable};
use isg_protocol::{ClockDomain, ClockRange, DeviceIdentity, ErrorKind, Setting, SimFault, VfLock};
use isg_scanner_engine::ScanBackend;
use isg_sim::{Program, ScanModel, VirtualHardware};
use std::{path::Path, sync::Barrier, thread};
use tempfile::TempDir;

const GRAPHICS: VfDomain = VfDomain::Graphics;

fn open(dir: &Path) -> VirtualHardware {
    VirtualHardware::open(dir, "modern-pair", 570).unwrap()
}

fn equipment() -> (TempDir, VirtualHardware, [DeviceIdentity; 2]) {
    let dir = common::private_dir();
    let mut hw = open(dir.path());
    let ids: Vec<_> = hw
        .devices()
        .unwrap()
        .into_iter()
        .map(|d| d.identity)
        .collect();
    (dir, hw, ids.try_into().unwrap())
}

fn current(hw: &mut VirtualHardware, id: &DeviceIdentity) -> VfSample {
    hw.vf_read(id, GRAPHICS, VfTable::Current, DEFAULT_VF_CACHE_MS)
        .unwrap()
}

fn adjustment(index: u16, offset_mhz: i32) -> VfAdjustment {
    VfAdjustment { index, offset_mhz }
}

#[test]
fn observations_preserve_captured_byte_rates_and_legacy_streams() {
    let (_dir, mut hw, [card, other]) = equipment();
    let pending = hw.observe_gpu(&card, 3, 0).unwrap();
    assert!(pending
        .iter()
        .any(|r| r.key.metric == "transmit_gb_s" && r.value.is_none()));
    for (stream, value) in [("pcie.transmit", 1_000_000_000.0), ("pcie.receive", 0.0)] {
        hw.program(
            &card.bdf,
            &Program::Capture {
                stream: stream.into(),
                value,
            },
        )
        .unwrap();
    }
    let readings = hw.observe_gpu(&card, 3, 0).unwrap();
    for (metric, unit, value) in [
        ("transmit_native", "B/s", 1_000_000_000.0),
        ("receive_native", "B/s", 0.0),
        ("transmit_gb_s", "GB/s", 1.0),
        ("receive_gb_s", "GB/s", 0.0),
    ] {
        let row = readings.iter().find(|r| r.key.metric == metric).unwrap();
        assert_eq!(row.key.device_id, card.uuid);
        assert_eq!(row.key.provider, "sim.pcie");
        assert_eq!((row.key.unit.as_str(), row.value), (unit, Some(value)));
        assert_eq!(row.collected_at_mono_ns, Some(0));
    }
    assert!(hw
        .observe_gpu(&other, 3, 0)
        .unwrap()
        .iter()
        .any(|r| r.key.metric == "transmit_native" && r.value.is_none()));
    assert!(hw
        .readings(&card.bdf, 3, 0)
        .unwrap()
        .iter()
        .all(|r| r.key.channel_id != "pcie"));
}

#[test]
fn concurrent_sparse_writes_preserve_both_rows_in_the_scanner_and_fresh_hal_table() {
    let (dir, mut reader, [card, other]) = equipment();
    reader
        .program(
            &card.bdf,
            &Program::ScannerBaseline {
                offsets_mhz: (0..256).map(|i| i % 13).collect(),
                lock: VfLock::Node { index: 41 },
            },
        )
        .unwrap();
    let baseline = reader.scanner(&card).baseline().unwrap().curve;
    let mut expected = baseline.clone();
    let updates = [adjustment(0, -25), adjustment(255, 37)];
    for update in &updates {
        expected.points[usize::from(update.index)].offset_mhz = f64::from(update.offset_mhz);
    }
    assert_eq!(current(&mut reader, &card).curve, baseline);
    let other_before = current(&mut reader, &other);

    let mut writers = [open(dir.path()), open(dir.path())];
    for writer in &mut writers {
        assert_eq!(current(writer, &card).curve, baseline);
        assert!(current(writer, &card).cached);
    }
    let start = Barrier::new(updates.len());
    thread::scope(|scope| {
        for (mut writer, update) in writers.into_iter().zip(updates) {
            let id = &card;
            let start = &start;
            scope.spawn(move || {
                start.wait();
                let observed = writer.vf_write(id, GRAPHICS, &[update]).unwrap();
                assert!(!observed.cached);
                assert_eq!(
                    observed.curve.points[usize::from(update.index)].offset_mhz,
                    f64::from(update.offset_mhz)
                );
            });
        }
    });

    let after = current(&mut reader, &card);
    assert!(!after.cached);
    assert_eq!(after.curve, expected);
    assert_eq!(reader.scanner(&card).baseline().unwrap().curve, expected);
    let reopened = open(dir.path())
        .vf_read(&card, GRAPHICS, VfTable::Current, 0)
        .unwrap();
    assert!(!reopened.cached);
    assert_eq!(reopened.curve, expected);
    let other_after = current(&mut reader, &other);
    assert!(other_after.cached);
    assert_eq!(other_after.curve, other_before.curve);
    assert_eq!(
        reader.scanner(&other).baseline().unwrap().curve,
        other_before.curve
    );

    let base = reader
        .vf_read(&card, GRAPHICS, VfTable::Base, DEFAULT_VF_CACHE_MS)
        .unwrap();
    let mut expected_base = baseline;
    expected_base.lock = VfLock::None;
    for p in &mut expected_base.points {
        p.offset_mhz = 0.0;
    }
    assert_eq!(base.curve, expected_base);
    assert_eq!(current(&mut reader, &card).curve, expected);
}

#[test]
fn current_expires_at_two_seconds_and_zero_ttl_always_fetches() {
    let (_dir, mut hw, [card, _]) = equipment();
    assert_eq!(DEFAULT_VF_CACHE_MS, 2_000);
    let first = current(&mut hw, &card);
    assert!(!first.cached);
    hw.inject(&card.bdf, &SimFault::Advance { ms: 1_999 })
        .unwrap();
    let within = current(&mut hw, &card);
    assert!(within.cached);
    assert_eq!(within.cache_age_ms, 1_999);
    assert_eq!(within.sampled_at_ns, first.sampled_at_ns);
    hw.inject(&card.bdf, &SimFault::Advance { ms: 1 }).unwrap();
    let expired = current(&mut hw, &card);
    assert!(!expired.cached);
    assert_eq!(expired.cache_age_ms, 0);
    assert_eq!(expired.sampled_at_ns, first.sampled_at_ns + 2_000_000_000);
    assert!(current(&mut hw, &card).cached);
    for delta in [0, 1] {
        hw.inject(&card.bdf, &SimFault::Advance { ms: delta })
            .unwrap();
        let live = hw.vf_read(&card, GRAPHICS, VfTable::Current, 0).unwrap();
        assert!(!live.cached);
        assert_eq!(live.cache_age_ms, 0);
        assert_eq!(
            live.sampled_at_ns,
            expired.sampled_at_ns + delta * 1_000_000
        );
    }
}

#[test]
fn scalar_and_external_writes_refresh_another_client_even_if_the_setting_matches() {
    let (dir, mut reader, [card, _]) = equipment();
    let mut writer = open(dir.path());
    let setting = Setting::ClockOffset {
        domain: ClockDomain::Graphics,
        pstate: 0,
        mhz: 35,
    };
    current(&mut reader, &card);
    assert!(current(&mut reader, &card).cached);
    writer.write(&card.bdf, &setting).unwrap();
    let changed = current(&mut reader, &card);
    assert!(!changed.cached);
    assert!(changed.curve.points.iter().all(|p| p.offset_mhz == 35.0));

    assert!(current(&mut reader, &card).cached);
    writer.write(&card.bdf, &setting).unwrap();
    let repeated = current(&mut reader, &card);
    assert!(!repeated.cached);
    assert_eq!(repeated.curve, changed.curve);

    assert!(current(&mut reader, &card).cached);
    writer
        .inject(&card.bdf, &SimFault::ExternalWrite { setting })
        .unwrap();
    let external = current(&mut reader, &card);
    assert!(!external.cached);
    assert_eq!(external.curve, changed.curve);
    assert!(current(&mut reader, &card).cached);
    writer
        .vf_write(&card, GRAPHICS, &[adjustment(37, 35)])
        .unwrap();
    let repeated_vf = current(&mut reader, &card);
    assert!(!repeated_vf.cached);
    assert_eq!(repeated_vf.curve, changed.curve);

    writer
        .write(
            &card.bdf,
            &Setting::LockedClocks {
                range: Some(ClockRange {
                    min_mhz: 1_500,
                    max_mhz: 1_800,
                }),
            },
        )
        .unwrap();
    let locked = current(&mut reader, &card);
    assert!(!locked.cached);
    assert_eq!(locked.curve.lock, VfLock::Frequency { mhz: 1_800 });
    assert_eq!(locked.curve.points, changed.curve.points);
    assert_eq!(
        reader.scanner(&card).baseline().unwrap().curve,
        locked.curve
    );
}

#[test]
fn scanner_offset_zero_full_curve_and_restore_invalidate_a_live_reader() {
    let (dir, mut reader, [card, _]) = equipment();
    let mut owner = open(dir.path());
    let mut scanner = owner.scanner(&card);
    let saved = scanner.baseline().unwrap();
    assert_eq!(current(&mut reader, &card).curve, saved.curve);
    assert!(current(&mut reader, &card).cached);
    assert_eq!(scanner.request_offset(11, 57).unwrap(), 50);
    let probed = current(&mut reader, &card);
    assert!(!probed.cached);
    assert_eq!(probed.curve.lock, VfLock::Node { index: 11 });
    assert_eq!(probed.curve.points[11].offset_mhz, 50.0);

    scanner.zero_offsets().unwrap();
    let zero = current(&mut reader, &card);
    assert!(!zero.cached);
    assert_eq!(zero.curve.lock, VfLock::None);
    assert!(zero.curve.points.iter().all(|p| p.offset_mhz == 0.0));
    let mut full = zero.curve;
    full.points[7].offset_mhz = -17.0;
    scanner.set_curve(&full).unwrap();
    let changed = current(&mut reader, &card);
    assert!(!changed.cached);
    assert_eq!(changed.curve, full);

    scanner.restore(&saved).unwrap();
    let restored = current(&mut reader, &card);
    assert!(!restored.cached);
    assert_eq!(restored.curve, saved.curve);
    assert_eq!(scanner.baseline().unwrap(), saved);
}

#[test]
fn reset_fences_a_cached_identity_for_reads_and_writes() {
    let (dir, mut reader, [old, _]) = equipment();
    let mut operator = open(dir.path());
    current(&mut reader, &old);
    assert!(current(&mut reader, &old).cached);
    operator.program(&old.bdf, &Program::GpuReset).unwrap();
    assert_eq!(
        reader
            .vf_read(&old, GRAPHICS, VfTable::Current, DEFAULT_VF_CACHE_MS)
            .unwrap_err()
            .kind,
        ErrorKind::Conflict
    );
    assert_eq!(
        reader
            .vf_write(&old, GRAPHICS, &[adjustment(4, 35)])
            .unwrap_err()
            .kind,
        ErrorKind::Conflict
    );

    let new = reader
        .devices()
        .unwrap()
        .into_iter()
        .find(|d| d.identity.bdf == old.bdf)
        .unwrap()
        .identity;
    assert_eq!(new.uuid, old.uuid);
    assert_ne!(new.generation, old.generation);
    let fresh = current(&mut reader, &new);
    assert!(!fresh.cached);
    assert_eq!(fresh.curve.points[4].offset_mhz, 0.0);
}

#[test]
fn stuck_readback_rejects_a_write_matching_an_older_cached_value() {
    let (dir, mut writer, [card, _]) = equipment();
    let mut peer = open(dir.path());
    let requested = adjustment(42, 60);
    writer.vf_write(&card, GRAPHICS, &[requested]).unwrap();
    current(&mut writer, &card);
    assert!(current(&mut writer, &card).cached);

    peer.vf_write(&card, GRAPHICS, &[adjustment(42, -15)])
        .unwrap();
    let actual = current(&mut peer, &card).curve;
    assert_eq!(actual.points[42].offset_mhz, -15.0);
    peer.program(
        &card.bdf,
        &Program::ScannerConfig {
            model: ScanModel {
                stuck_readback: true,
                ..ScanModel::default()
            },
        },
    )
    .unwrap();
    let error = writer.vf_write(&card, GRAPHICS, &[requested]).unwrap_err();
    assert_eq!(error.kind, ErrorKind::Readback);
    let after = current(&mut peer, &card);
    assert!(!after.cached);
    assert_eq!(after.curve, actual);
    assert_eq!(
        writer
            .vf_read(&card, GRAPHICS, VfTable::Current, 0)
            .unwrap()
            .curve,
        actual
    );
    assert_eq!(peer.scanner(&card).baseline().unwrap().curve, actual);
}
