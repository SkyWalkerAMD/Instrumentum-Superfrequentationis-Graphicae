use isg_nvml_hal::{VfCurrentCache, VfSample, DEFAULT_VF_CACHE_MS};
use isg_protocol::v04::VfDomain;
use isg_protocol::{DeviceIdentity, ErrorKind, IsgError, VfCurve, VfLock, VfPoint};
use std::sync::{
    atomic::{AtomicI32, AtomicUsize, Ordering::SeqCst},
    mpsc, Barrier,
};
use std::{thread, time::Duration};

fn device(bdf: &str, uuid: &str) -> DeviceIdentity {
    DeviceIdentity {
        bdf: bdf.parse().unwrap(),
        uuid: uuid.into(),
        name: "test GPU".into(),
        generation: 1,
    }
}

fn sample(offset_mhz: i32, at_ns: u64) -> VfSample {
    VfSample::fresh(
        VfCurve {
            points: vec![VfPoint {
                mv: 800.0,
                base_mhz: 1_500.0,
                offset_mhz: f64::from(offset_mhz),
            }],
            lock: VfLock::None,
        },
        at_ns,
        "test equipment",
    )
}

fn read(
    cache: &VfCurrentCache,
    id: &DeviceIdentity,
    domain: VfDomain,
    revision: u64,
    offset: i32,
) -> VfSample {
    cache
        .read(id, domain, revision, 0, DEFAULT_VF_CACHE_MS, || {
            Ok(sample(offset, 0))
        })
        .unwrap()
}

#[test]
fn simultaneous_cold_readers_issue_one_equipment_fetch() {
    const READERS: usize = 8;
    let cache = VfCurrentCache::default();
    let id = device("0000:21:00.0", "GPU-A");
    let fetches = AtomicUsize::new(0);
    let start = Barrier::new(READERS);
    let finish_fetch = Barrier::new(2);
    let (attempt, attempts) = mpsc::channel();

    thread::scope(|scope| {
        let mut workers = Vec::new();
        for _ in 0..READERS {
            let attempt = attempt.clone();
            let (start, finish, cache, id, fetches) =
                (&start, &finish_fetch, &cache, &id, &fetches);
            workers.push(scope.spawn(move || {
                start.wait();
                attempt.send(()).unwrap();
                cache
                    .read(id, VfDomain::Graphics, 1, 10, DEFAULT_VF_CACHE_MS, || {
                        if fetches.fetch_add(1, SeqCst) == 0 {
                            finish.wait();
                        }
                        Ok(sample(32, 10))
                    })
                    .unwrap()
            }));
        }
        for _ in 0..READERS {
            attempts.recv().unwrap();
        }
        finish_fetch.wait();
        let mut fresh_reads = 0;
        for worker in workers {
            let observed = worker.join().unwrap();
            fresh_reads += usize::from(!observed.cached);
            assert_eq!(observed.curve.points[0].offset_mhz, 32.0);
            assert_eq!(observed.sampled_at_ns, 10);
        }
        assert_eq!(fresh_reads, 1);
    });
    assert_eq!(fetches.load(SeqCst), 1);
}

#[test]
fn a_reader_observes_the_completed_write_while_another_card_can_still_read() {
    let primary = VfCurrentCache::default();
    let independent = VfCurrentCache::default();
    let id = device("0000:21:00.0", "GPU-A");
    let other = device("0000:42:00.0", "GPU-B");
    let equipment = AtomicI32::new(15);
    assert!(!read(&primary, &id, VfDomain::Graphics, 1, 15).cached);
    assert!(!read(&independent, &other, VfDomain::Graphics, 1, -5).cached);

    thread::scope(|scope| {
        let (entered, inside_write) = mpsc::channel();
        let (allow_commit, proceed) = mpsc::channel();
        let (cache, value) = (&primary, &equipment);
        let writer = scope.spawn(move || {
            cache
                .write(|| {
                    entered.send(()).unwrap();
                    proceed.recv().unwrap();
                    value.store(73, SeqCst);
                    Ok(())
                })
                .unwrap();
        });
        inside_write.recv().unwrap();
        let (attempted, inside_reader) = mpsc::channel();
        let id = &id;
        let reader = scope.spawn(move || {
            attempted.send(()).unwrap();
            cache
                .read(id, VfDomain::Graphics, 1, 0, DEFAULT_VF_CACHE_MS, || {
                    Ok(sample(value.load(SeqCst), 0))
                })
                .unwrap()
        });
        inside_reader.recv().unwrap();
        let (completed, outcome) = mpsc::channel();
        let (independent, other) = (&independent, &other);
        scope.spawn(move || {
            let sample = read(independent, other, VfDomain::Graphics, 1, 8);
            completed.send(sample).unwrap();
        });

        // A global lock regression must fail the test without stranding the writer.
        let independent_result = outcome.recv_timeout(Duration::from_secs(10));
        allow_commit.send(()).unwrap();
        writer.join().unwrap();
        let other = independent_result.expect("another GPU must remain readable during this write");
        assert!(other.cached);
        assert_eq!(other.curve.points[0].offset_mhz, -5.0);
        let after = reader.join().unwrap();
        assert!(!after.cached);
        assert_eq!(after.curve.points[0].offset_mhz, 73.0);
    });
    let next = read(&primary, &id, VfDomain::Graphics, 1, 0);
    assert!(next.cached);
    assert_eq!(next.curve.points[0].offset_mhz, 73.0);
}

#[test]
fn domains_use_distinct_tables_and_mutations_or_rebindings_force_a_fetch() {
    let cache = VfCurrentCache::default();
    let mut id = device("0000:21:00.0", "GPU-A");
    assert!(!read(&cache, &id, VfDomain::Graphics, 1, 40).cached);
    assert!(!read(&cache, &id, VfDomain::Memory, 1, -60).cached);
    for (domain, offset) in [(VfDomain::Graphics, 40.0), (VfDomain::Memory, -60.0)] {
        let stored = read(&cache, &id, domain, 1, 0);
        assert!(stored.cached);
        assert_eq!(stored.curve.points[0].offset_mhz, offset);
    }

    let changed = read(&cache, &id, VfDomain::Graphics, 2, 70);
    assert!(!changed.cached);
    assert_eq!(changed.curve.points[0].offset_mhz, 70.0);
    id.generation += 1;
    let rebound = read(&cache, &id, VfDomain::Graphics, 2, 12);
    assert!(!rebound.cached);
    assert_eq!(rebound.curve.points[0].offset_mhz, 12.0);
    id.uuid = "GPU-replacement".into();
    let replaced = read(&cache, &id, VfDomain::Graphics, 2, 0);
    assert!(!replaced.cached);
    assert_eq!(replaced.curve.points[0].offset_mhz, 0.0);
}

#[test]
fn a_failed_refresh_at_expiry_cannot_resurface_the_old_table_under_a_longer_ttl() {
    let cache = VfCurrentCache::default();
    let id = device("0000:21:00.0", "GPU-A");
    let domain = VfDomain::Graphics;
    read(&cache, &id, domain, 1, 25);
    let just_before = cache
        .read(&id, domain, 1, 1_999_999_999, 2_000, || {
            panic!("an unexpired reading should be reusable")
        })
        .unwrap();
    assert!(just_before.cached);
    assert_eq!(just_before.cache_age_ms, 1_999);
    let failed = cache
        .read(&id, domain, 1, 2_000_000_000, 2_000, || {
            Err(IsgError::new(
                ErrorKind::Unavailable,
                "observer unavailable",
            ))
        })
        .unwrap_err();
    assert_eq!(failed.kind, ErrorKind::Unavailable);
    let recovered = cache
        .read(&id, domain, 1, 2_000_000_000, 5_000, || {
            Ok(sample(-7, 2_000_000_000))
        })
        .unwrap();
    assert!(!recovered.cached);
    assert_eq!(recovered.curve.points[0].offset_mhz, -7.0);
    assert_eq!(recovered.sampled_at_ns, 2_000_000_000);
}
