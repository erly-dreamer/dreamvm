//! Private owning-wheel compaction qualification.
use super::*;

fn fixture(peak: usize, survivors: usize) -> (TimerWheel, Vec<Ref>, Vec<Reverse<HeapSlot>>) {
    assert!(survivors > 0 && peak >= survivors);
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
        wheel.compact_stale_slots_with(|heap, count| {
            assert_eq!(count, survivors);
            heap.try_reserve(usize::MAX)
        });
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
