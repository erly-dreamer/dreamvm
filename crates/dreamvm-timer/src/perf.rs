//! Private owning-wheel compaction qualification.
use super::*;

fn historical_fixture(peak: usize, survivors: usize) -> (TimerWheel, Vec<Ref>) {
    assert!(peak >= survivors);
    let mut wheel = TimerWheel::new_in_domain(VmIdentityDomain::new());
    let resident = wheel.identity_domain.mint_pid(1, 0).unwrap();
    for _ in survivors..peak {
        wheel.start_selected_resident_deadline(10, resident.clone(), DeliveryKind::FiberWake);
    }
    let live = (0..survivors)
        .map(|_| {
            wheel.start_selected_resident_deadline(
                1000,
                resident.clone(),
                DeliveryKind::AwaitTimeout,
            )
        })
        .collect::<Vec<_>>();
    while wheel.take_next_expired(10).is_some() {}
    assert_eq!(wheel.entries.len(), survivors);
    (wheel, live)
}

fn fixture(peak: usize, survivors: usize) -> (TimerWheel, Vec<Ref>, Vec<Reverse<HeapSlot>>) {
    let (mut wheel, live) = historical_fixture(peak, survivors);
    let resident = wheel.identity_domain.mint_pid(1, 0).unwrap();
    let stale = (0..survivors.max(COMPACTION_FLOOR))
        .map(|_| {
            let seq = wheel.seq;
            let timer_ref = wheel.start_selected_resident_deadline(
                2000,
                resident.clone(),
                DeliveryKind::FiberWake,
            );
            assert_eq!(wheel.cancel(&timer_ref, 0), Some(2000));
            Reverse(HeapSlot {
                deadline: 2000,
                seq,
                timer_ref,
            })
        })
        .collect::<Vec<_>>();
    // Preserve only the actual live slots before replaying the same already
    // cancelled cohort. Each iteration retires it completely before reuse.
    wheel.heap.retain(|slot| {
        wheel
            .entries
            .get(&slot.0.timer_ref)
            .is_some_and(|entry| entry.seq == slot.0.seq)
    });
    (wheel, live, stale)
}

fn check_survivors(mut wheel: TimerWheel, live: &[Ref]) {
    assert_eq!(wheel.len(), live.len());
    assert_eq!(wheel.heap.len(), live.len());
    for reference in live {
        assert_eq!(wheel.read(reference, 0), Some(1000));
        let (destination, payload, fired, kind) =
            wheel.take_next_expired(1000).unwrap().into_parts();
        assert_eq!(fired, *reference);
        assert_eq!(arming_home_of_ref(&fired), arming_home_of_ref(reference));
        assert_eq!(
            destination,
            SelectedTimerDestination::Pid(wheel.identity_domain.mint_pid(1, 0).unwrap())
        );
        assert!(payload.is_none());
        assert_eq!(kind, DeliveryKind::AwaitTimeout);
    }
    assert!(wheel.take_next_expired(2000).is_none());
}

#[test]
fn compaction_keeps_live_order_after_historical_peak_and_scratch_refusal() {
    for (peak, survivors) in [(64, 1), (4096, 32), (64, 64)] {
        let (mut wheel, live, stale) = fixture(peak, survivors);
        wheel.heap.extend(stale);
        let before = wheel.heap.clone();
        let seq = wheel.seq;
        wheel.compact_stale_slots_with(
            |entries, count| entries.try_reserve(count),
            |heap, count| {
                assert_eq!(count, survivors);
                heap.try_reserve(usize::MAX)
            },
        );
        assert_eq!(wheel.heap.as_slice(), before.as_slice());
        assert_eq!(wheel.seq, seq);
        assert_eq!(wheel.len(), survivors);
        wheel.compact_stale_slots();
        check_survivors(wheel, &live);
    }
}

#[test]
#[ignore = "fixed-work current owning timer compaction"]
fn compaction_fixed_work() {
    let peak = std::env::var("DREAM_TIMER_PEAK").map_or(4096, |v| v.parse::<usize>().unwrap());
    let survivors = std::env::var("DREAM_TIMER_LIVE").map_or(1, |v| v.parse::<usize>().unwrap());
    let iterations =
        std::env::var("DREAM_TIMER_ITERS").map_or(1000, |v| v.parse::<usize>().unwrap());
    assert!(iterations > 0);
    let (mut wheel, live, stale) = fixture(peak, survivors);
    println!(
        "historical_capacity={} heap_slot_bytes={} initial_heap_capacity={} live={survivors}",
        wheel.entries.capacity(),
        core::mem::size_of::<HeapSlot>(),
        wheel.heap.capacity()
    );
    let mut digest = 0;
    for _ in 0..iterations {
        wheel.heap.extend(stale.iter().cloned());
        wheel.compact_stale_slots();
        assert_eq!(wheel.heap.len(), survivors);
        digest += wheel.heap.len();
        std::hint::black_box(&wheel);
    }
    println!(
        "peak={peak} live={survivors} iterations={iterations} work_digest={digest} final_heap_capacity={}",
        wheel.heap.capacity()
    );
    check_survivors(wheel, &live);
}

#[test]
fn compaction_replacement_keeps_current_sequence_and_zero_survivors() {
    let (mut wheel, live, stale) = fixture(4096, 1);
    let old_seq = wheel.entries.get(&live[0]).unwrap().seq;
    wheel.reserve_selected_insertion().unwrap();
    wheel
        .commit_selected_resident_deadline(
            live[0].clone(),
            1000,
            wheel.identity_domain.mint_pid(1, 0).unwrap(),
            DeliveryKind::AwaitTimeout,
        )
        .unwrap();
    assert_ne!(old_seq, wheel.entries.get(&live[0]).unwrap().seq);
    wheel.heap.extend(stale);
    wheel.compact_stale_slots();
    assert_eq!(wheel.heap.len(), 1);
    assert_eq!(
        wheel.heap.peek().unwrap().0.seq,
        wheel.entries.get(&live[0]).unwrap().seq
    );
    check_survivors(wheel, &live);

    let (mut wheel, live, stale) = fixture(4096, 0);
    wheel.heap.extend(stale);
    wheel.compact_stale_slots();
    check_survivors(wheel, &live);
}

#[test]
#[ignore = "fixed-work complete owning timer arm/cancel churn"]
fn churn_fixed_work() {
    let peak = std::env::var("DREAM_TIMER_PEAK").map_or(4096, |v| v.parse::<usize>().unwrap());
    let survivors = std::env::var("DREAM_TIMER_LIVE").map_or(1, |v| v.parse::<usize>().unwrap());
    let iterations =
        std::env::var("DREAM_TIMER_ITERS").map_or(20000, |v| v.parse::<usize>().unwrap());
    assert!(iterations > 0);
    let (mut wheel, live) = historical_fixture(peak, survivors);
    let resident = wheel.identity_domain.mint_pid(1, 0).unwrap();
    println!(
        "initial_map_capacity={} initial_heap_capacity={} map_entry_bytes={} heap_slot_bytes={}",
        wheel.entries.capacity(),
        wheel.heap.capacity(),
        core::mem::size_of::<(Ref, LiveTimer)>(),
        core::mem::size_of::<HeapSlot>()
    );
    let mut digest = 0;
    for _ in 0..iterations {
        let reference =
            wheel.start_selected_resident_deadline(2000, resident.clone(), DeliveryKind::FiberWake);
        assert_eq!(wheel.read(&reference, 0), Some(2000));
        assert_eq!(wheel.cancel(&reference, 0), Some(2000));
        digest += 1;
        std::hint::black_box(&wheel);
    }
    assert_eq!(wheel.entries.len(), survivors);
    assert!(wheel.heap.len() < COMPACTION_FLOOR.max(2 * survivors));
    println!(
        "peak={peak} live={survivors} iterations={iterations} work_digest={digest} final_map_capacity={} final_heap_capacity={} final_heap_len={}",
        wheel.entries.capacity(),
        wheel.heap.capacity(),
        wheel.heap.len()
    );
    wheel.heap.retain(|slot| {
        wheel
            .entries
            .get(&slot.0.timer_ref)
            .is_some_and(|entry| entry.seq == slot.0.seq)
    });
    check_survivors(wheel, &live);
}

#[test]
fn sparse_rebuild_admits_both_stores_before_moving_live_payloads() {
    fn eager_payload(message: &SelectedTimerMessage) -> &OwnedTerm {
        let SelectedTimerMessage::Term(payload) = message else {
            panic!("the compaction fixture retains its eager message");
        };
        payload
    }

    for fail_map in [true, false] {
        let (mut wheel, live, stale) = fixture(4096, 1);
        // Restore a historically sparse map even if fixture cancellation
        // already compacted it in this experimental test configuration.
        wheel.entries.try_reserve(4096).unwrap();
        let message = wheel.reserve_selected_ref();
        wheel.reserve_selected_insertion().unwrap();
        wheel
            .commit_selected(
                message.clone(),
                1000,
                SelectedTimerDestination::Pid(wheel.identity_domain.mint_pid(1, 0).unwrap()),
                OwnedTerm::portable_small(43).unwrap(),
                DeliveryKind::Bare,
            )
            .unwrap();
        wheel.heap.extend(stale);
        let before_heap = wheel.heap.clone();
        let before_seq = wheel.seq;
        let before_capacity = wheel.entries.capacity();
        let payload_before = wheel
            .entries
            .get(&message)
            .unwrap()
            .payload
            .as_ref()
            .unwrap()
            .0
            .as_ref()
            .map(eager_payload)
            .unwrap() as *const OwnedTerm;
        let mut heap_admitted = false;
        wheel.compact_stale_slots_with(
            |entries, count| entries.try_reserve(if fail_map { usize::MAX } else { count }),
            |heap, _count| {
                heap_admitted = true;
                heap.try_reserve(usize::MAX)
            },
        );
        assert_eq!(heap_admitted, !fail_map);
        assert_eq!(wheel.entries.capacity(), before_capacity);
        assert_eq!(wheel.seq, before_seq);
        assert_eq!(wheel.heap.as_slice(), before_heap.as_slice());
        assert_eq!(wheel.read(&live[0], 0), Some(1000));
        assert_eq!(wheel.read(&message, 0), Some(1000));
        assert_eq!(
            wheel
                .entries
                .get(&message)
                .unwrap()
                .payload
                .as_ref()
                .unwrap()
                .0
                .as_ref()
                .map(eager_payload)
                .unwrap() as *const OwnedTerm,
            payload_before
        );
        wheel.compact_stale_slots();
        assert!(wheel.entries.capacity() < before_capacity);
        assert_eq!(wheel.take_next_expired(1000).unwrap().timer_ref, live[0]);
        let fired = wheel.take_next_expired(1000).unwrap();
        assert_eq!(fired.timer_ref, message);
        let payload = fired.payload.unwrap().into_inner();
        assert_eq!(eager_payload(&payload).as_portable_small(), Some(43));
        assert!(wheel.take_next_expired(2000).is_none());
    }
}

#[test]
fn sparse_rebuild_moves_resource_payload_without_retirement() {
    use dreamvm_term::{
        ErasedResource, PreparedTermBuildPlan, RegionSetOwner, ResourceRef, TermBuildRootMap,
        VmIdentityRuntimeOwner,
    };
    use std::sync::atomic::{AtomicUsize, Ordering};
    struct Counted(Arc<AtomicUsize>);
    impl ErasedResource for Counted {
        fn is_closed(&self) -> bool {
            false
        }
        fn force_close(&self) {}
        fn as_any(&self) -> &dyn std::any::Any {
            self
        }
    }
    impl Drop for Counted {
        fn drop(&mut self) {
            self.0.fetch_add(1, Ordering::SeqCst);
        }
    }
    let (mut wheel, _live, stale) = fixture(4096, 1);
    let runtime = VmIdentityRuntimeOwner::new(wheel.identity_domain.clone());
    let (_domain_owner, lease) = runtime.claim_term_domain_owner().unwrap();
    let drops = Arc::new(AtomicUsize::new(0));
    let resource =
        ResourceRef::from_erased(Arc::new(Counted(Arc::clone(&drops))), "timer_rebuild_test");
    let plan = PreparedTermBuildPlan::build(0, |builder, _roots| {
        let resource = builder.resource(resource)?;
        builder.select_result(resource)
    })
    .unwrap()
    .prepare_same_vm_process_term_build(
        |_| -> Result<dreamvm_term::AtomIndex, std::convert::Infallible> { unreachable!() },
        TermBuildRootMap::from_complete_inventory_ordinals(0, Box::new([])).unwrap(),
    )
    .unwrap();
    let mut owner = RegionSetOwner::new_empty(&lease).unwrap();
    let installed = owner
        .install_prepared_term_build(&lease, Box::new([]), Default::default(), plan)
        .unwrap();
    let mut detach_retirement = None;
    let detached = owner.detach_term(&lease, installed.exported_root, &mut detach_retirement);
    drop(owner);
    if let Some(cancellation) = detach_retirement {
        cancellation
            .retire()
            .expect("timer payload detach cancellation retires after owner use");
    }
    let payload = detached
        .result
        .expect("timer payload detaches")
        .into_owned()
        .expect("timer payload has selected owned publication");
    assert_eq!(drops.load(Ordering::SeqCst), 0);
    wheel.entries.try_reserve(4096).unwrap();
    wheel.reserve_selected_insertion().unwrap();
    let reference = wheel.reserve_selected_ref();
    wheel
        .commit_selected(
            reference.clone(),
            1000,
            SelectedTimerDestination::Pid(wheel.identity_domain.mint_pid(1, 0).unwrap()),
            payload,
            DeliveryKind::Bare,
        )
        .unwrap();
    wheel.heap.extend(stale);
    for fail_map in [true, false] {
        wheel.compact_stale_slots_with(
            |entries, count| entries.try_reserve(if fail_map { usize::MAX } else { count }),
            |heap, _count| heap.try_reserve(usize::MAX),
        );
        assert_eq!(drops.load(Ordering::SeqCst), 0);
    }
    wheel.compact_stale_slots();
    assert_eq!(drops.load(Ordering::SeqCst), 0);
    let mut carried = None;
    while let Some(fired) = wheel.take_next_expired(1000) {
        if fired.timer_ref == reference {
            carried = fired.payload;
        }
    }
    drop(wheel);
    assert_eq!(drops.load(Ordering::SeqCst), 0);
    drop(carried.unwrap());
    assert_eq!(drops.load(Ordering::SeqCst), 1);
}

#[test]
#[ignore = "fixed-work current whole timer expiry lifecycle"]
fn expiry_fixed_work() {
    let count = std::env::var("DREAM_TIMER_COUNT").map_or(32, |v| v.parse::<usize>().unwrap());
    let iterations =
        std::env::var("DREAM_TIMER_ITERS").map_or(1000, |v| v.parse::<usize>().unwrap());
    let case = std::env::var("DREAM_TIMER_CASE").unwrap_or_else(|_| "live".into());
    assert!(count > 0 && iterations > 0);
    let mut wheel = TimerWheel::new_in_domain(VmIdentityDomain::new());
    let resident = wheel.identity_domain.mint_pid(1, 0).unwrap();
    let mut references = Vec::with_capacity(count);
    let changed = count / 4;
    let mut digest = 0;
    for _ in 0..iterations {
        references.clear();
        for _ in 0..count {
            references.push(wheel.start_selected_resident_deadline(
                1000,
                resident.clone(),
                DeliveryKind::FiberWake,
            ));
        }
        match case.as_str() {
            "live" => {}
            "cancelled" => {
                for reference in &references[..changed] {
                    assert_eq!(wheel.read(reference, 0), Some(1000));
                    assert_eq!(wheel.cancel(reference, 0), Some(1000));
                }
            }
            "replaced" => {
                for reference in &references[..changed] {
                    wheel.reserve_selected_insertion().unwrap();
                    wheel
                        .commit_selected_resident_deadline(
                            reference.clone(),
                            1000,
                            resident.clone(),
                            DeliveryKind::AwaitTimeout,
                        )
                        .unwrap();
                }
            }
            _ => panic!("unknown expiry workload {case}"),
        }
        assert!(wheel.take_next_expired(999).is_none());
        let mut check = |reference: &Ref, kind| {
            let fired = wheel.take_next_expired(1000).unwrap();
            assert_eq!(&fired.timer_ref, reference);
            assert_eq!(
                fired.destination,
                SelectedTimerDestination::Pid(resident.clone())
            );
            assert_eq!(fired.kind, kind);
            assert!(fired.payload.is_none());
            drop(std::hint::black_box(fired));
            digest += 1;
        };
        let start = if case == "live" { 0 } else { changed };
        for reference in &references[start..] {
            check(reference, DeliveryKind::FiberWake);
        }
        if case == "replaced" {
            for reference in &references[..changed] {
                check(reference, DeliveryKind::AwaitTimeout);
            }
        }
        assert!(wheel.take_next_expired(1000).is_none());
        assert!(wheel.entries.is_empty());
    }
    assert_eq!(
        digest,
        iterations
            * if case == "cancelled" {
                count - changed
            } else {
                count
            }
    );
    println!(
        "case={case} count={count} iterations={iterations} work_digest={digest} final_map_capacity={} final_heap_capacity={}",
        wheel.entries.capacity(),
        wheel.heap.capacity()
    );
}

#[test]
fn borrowed_expiry_entry_hashes_once_without_removing_stale_membership() {
    use std::hash::{BuildHasher, RandomState};
    use std::sync::atomic::{AtomicUsize, Ordering};
    struct CountedState {
        state: RandomState,
        hashes: Arc<AtomicUsize>,
    }
    impl BuildHasher for CountedState {
        type Hasher = <RandomState as BuildHasher>::Hasher;
        fn build_hasher(&self) -> Self::Hasher {
            self.hashes.fetch_add(1, Ordering::SeqCst);
            self.state.build_hasher()
        }
    }
    let hashes = Arc::new(AtomicUsize::new(0));
    #[allow(
        clippy::mutable_key_type,
        reason = "canonical Ref hashes immutable normalized IDs"
    )]
    let mut entries = hashbrown::HashMap::with_hasher(CountedState {
        state: RandomState::new(),
        hashes: Arc::clone(&hashes),
    });
    let wheel = TimerWheel::new_in_domain(VmIdentityDomain::new());
    let reference = wheel.reserve_selected_ref();
    entries.insert(reference.clone(), 7u64);
    hashes.store(0, Ordering::SeqCst);
    assert_eq!(entries.get(&reference), Some(&7));
    assert_eq!(entries.remove(&reference), Some(7));
    assert_eq!(hashes.load(Ordering::SeqCst), 2);
    entries.insert(reference.clone(), 7);
    hashes.store(0, Ordering::SeqCst);
    match entries.entry_ref(&reference) {
        hashbrown::hash_map::EntryRef::Occupied(entry) if *entry.get() == 7 => {
            assert_eq!(entry.remove(), 7);
        }
        _ => panic!("matching sequence must remove its occupied entry"),
    }
    assert_eq!(hashes.load(Ordering::SeqCst), 1);
    entries.insert(reference.clone(), 8);
    hashes.store(0, Ordering::SeqCst);
    assert!(
        matches!(entries.entry_ref(&reference), hashbrown::hash_map::EntryRef::Occupied(entry) if *entry.get() != 7)
    );
    assert_eq!(hashes.load(Ordering::SeqCst), 1);
    assert_eq!(entries.get(&reference), Some(&8));
    let absent = wheel.reserve_selected_ref();
    hashes.store(0, Ordering::SeqCst);
    assert!(matches!(
        entries.entry_ref(&absent),
        hashbrown::hash_map::EntryRef::Vacant(_)
    ));
    assert_eq!(hashes.load(Ordering::SeqCst), 1);
}
