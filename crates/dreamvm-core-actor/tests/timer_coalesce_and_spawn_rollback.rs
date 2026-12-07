#![forbid(unsafe_code)]
#![allow(missing_docs, clippy::missing_errors_doc, clippy::missing_panics_doc)]

//! `LocalTimerWheel` deadline hints and expiry, `PidSlotDirectory` slot reuse and
//! guarded reservation release, and `ActorTable` lookup cleanup.
//!
//! 1. The wheel's maintained hint stays at the earliest deadline as later timers are
//!    added, moves to an earlier one, and advances across firing and cancellation.
//! 2. Released directory slots are reused, a reservation guarded by `DropGuard` is
//!    released on both the panic and commit paths, and an `ActorTable` entry removed by
//!    hand is no longer found by its PID.
//! 3. `SpawnCustody` rolls back everything it holds until the child is queued, and
//!    nothing afterwards.

use std::mem::DropGuard;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc;

use dreamvm_core_actor::{
    Actor, ActorTable, AsyncActorBody, AsyncPoll, AsyncTurnCtx, BirthWatcher, LocalTimerWheel,
    PendingSpawn, PidReservationGuard, PidSlotDirectory, SpawnCustody, SpawnMemOpts, SpawnTarget,
    ThreadStartGate, TimerToken,
};
use dreamvm_core_heap::OriginAlloc;
use dreamvm_core_word::RawWord;

struct NoopBody;
impl AsyncActorBody for NoopBody {
    fn poll_turn(&mut self, _ctx: &mut AsyncTurnCtx<'_>) -> AsyncPoll {
        AsyncPoll::Ready(RawWord::nil())
    }
}

#[test]
fn local_timer_wheel_hint_tracks_earliest_deadline_across_fire_and_cancel() {
    let mut wheel = LocalTimerWheel::new(0);
    assert_eq!(wheel.next_deadline_hint_ms, u64::MAX);
    assert_eq!(wheel.earliest_active_deadline(), None);

    let p10 = RawWord::local_pid(0, 1, 10).0;
    let p20 = RawWord::local_pid(0, 1, 20).0;
    let p30 = RawWord::local_pid(0, 1, 30).0;
    let p1 = RawWord::local_pid(0, 1, 1).0;

    // Schedule 10_000ms, 20_000ms, 30_000ms -> hint coalesces to 10_000ms.
    let tok10 = wheel.schedule(10_000, p10);
    assert_eq!(wheel.next_deadline_hint_ms, 10_000);

    let tok20 = wheel.schedule(20_000, p20);
    assert_eq!(
        wheel.next_deadline_hint_ms, 10_000,
        "later 20_000ms deadline must coalesce to existing 10_000ms hint"
    );

    let tok30 = wheel.schedule(30_000, p30);
    assert_eq!(
        wheel.next_deadline_hint_ms, 10_000,
        "later 30_000ms deadline must coalesce to existing 10_000ms hint"
    );
    assert_eq!(wheel.earliest_active_deadline(), Some(10_000));

    // Scheduling 1ms preempts the earliest deadline hint to 1ms.
    let tok1 = wheel.schedule(1, p1);
    assert_eq!(wheel.next_deadline_hint_ms, 1);
    assert_eq!(wheel.earliest_active_deadline(), Some(1));

    // Fire at 1ms -> wakes p1 and advances hint cleanly to 10_000ms.
    let mut expired = Vec::new();
    wheel.advance_to(1, &mut expired);
    assert_eq!(expired, vec![RawWord(p1)]);
    assert_eq!(wheel.next_deadline_hint_ms, 10_000);
    assert_eq!(wheel.earliest_active_deadline(), Some(10_000));
    assert_eq!(wheel.cancel(tok1), None, "fired token cannot double-cancel");

    // Cancel 20_000ms before firing 10_000ms; double-cancel returns None.
    assert_eq!(wheel.cancel(tok20), Some(19_999));
    assert_eq!(wheel.cancel(tok20), None);
    assert_eq!(wheel.earliest_active_deadline(), Some(10_000));

    // Advance to 10_000ms -> fires p10 and advances hint cleanly to 30_000ms.
    expired.clear();
    wheel.advance_to(10_000, &mut expired);
    assert_eq!(expired, vec![RawWord(p10)]);
    assert_eq!(wheel.next_deadline_hint_ms, 30_000);
    assert_eq!(wheel.earliest_active_deadline(), Some(30_000));

    // Advance to 30_000ms -> fires p30 and clears wheel completely.
    expired.clear();
    wheel.advance_to(30_000, &mut expired);
    assert_eq!(expired, vec![RawWord(p30)]);
    assert_eq!(wheel.next_deadline_hint_ms, u64::MAX);
    assert_eq!(wheel.earliest_active_deadline(), None);
    assert_eq!(wheel.cancel(tok10), None);
    assert_eq!(wheel.cancel(tok30), None);

    // Cancelling the earliest timer before it fires moves both the maintained hint and
    // the active-bucket scan back to the remaining timer, which then fires.
    let mut wheel2 = LocalTimerWheel::new(500);
    let _t10 = wheel2.schedule(10_000, p10);
    let t1_cancel = wheel2.schedule(1, p1);
    assert_ne!(TimerToken::NONE, t1_cancel);
    assert_eq!(wheel2.next_deadline_hint_ms, 501);
    assert_eq!(wheel2.cancel(t1_cancel), Some(1));
    assert_eq!(wheel2.next_deadline_hint_ms, 10_500);
    assert_eq!(wheel2.earliest_active_deadline(), Some(10_500));
    expired.clear();
    wheel2.advance_to(10_500, &mut expired);
    assert_eq!(expired, vec![RawWord(p10)]);
}

#[test]
fn directory_reuses_released_slots_and_guarded_reservations_release() {
    let dir = PidSlotDirectory::new(2, 10, 11, 12);
    assert_eq!(dir.live_actors.load(Ordering::Acquire), 0);

    // 1. Eight rounds of 64 reservations then 64 releases on one shard reuse slot
    //    indices 0..=63 rather than growing the shard's slot range.
    let mut seen_slot_indices = Vec::new();
    for _round in 0..8 {
        let mut batch = Vec::with_capacity(64);
        for _ in 0..64 {
            let (_, pid, slot_idx) = dir.reserve_pid_on(0);
            seen_slot_indices.push(slot_idx);
            batch.push(pid);
        }
        assert_eq!(dir.live_actors.load(Ordering::Acquire), 64);
        for pid in batch {
            dir.release_pid(pid);
        }
        assert_eq!(dir.live_actors.load(Ordering::Acquire), 0);
    }
    let max_idx = seen_slot_indices.into_iter().max().unwrap();
    assert_eq!(
        max_idx, 63,
        "released slots are reused, so indices stay within 0..=63"
    );

    // 2. A reservation guarded by this test's own `DropGuard` is released whether the
    //    closure panics or commits, and the closure's resource is dropped each time.
    //    This models a caller's rollback; the runtime's spawn admission has its own path.
    let resource_drops = Arc::new(AtomicUsize::new(0));
    struct TrackedResource(Arc<AtomicUsize>);
    impl Drop for TrackedResource {
        fn drop(&mut self) {
            self.0.fetch_add(1, Ordering::AcqRel);
        }
    }

    for iter in 0..32u32 {
        let (_, pid, _) = dir.reserve_pid_on(1);
        assert_eq!(dir.live_actors.load(Ordering::Acquire), 1);

        let guard = DropGuard::new(pid, |reserved_pid| {
            dir.release_pid(reserved_pid);
        });
        let res = TrackedResource(Arc::clone(&resource_drops));

        let panicked = catch_unwind(AssertUnwindSafe(|| {
            let _owned_res = res;
            if iter % 2 == 0 {
                panic!("simulated spawn admission failure at iter {iter}");
            }
            // Success path disarms guard only upon commit, then explicitly releases below.
            let committed_pid = DropGuard::dismiss(guard);
            dir.release_pid(committed_pid);
        }));

        if iter % 2 == 0 {
            assert!(panicked.is_err());
        } else {
            assert!(panicked.is_ok());
        }
        assert_eq!(
            dir.live_actors.load(Ordering::Acquire),
            0,
            "live_actors must return to 0 after rollback/commit at iter {iter}"
        );
        assert!(!dir.is_alive(pid));
    }
    assert_eq!(resource_drops.load(Ordering::Acquire), 32);

    // 3. An `ActorTable` entry removed by hand is no longer found by its PID. Removal
    //    leaves the table's slot extent in place, so this checks lookup cleanup only.
    let mut table = ActorTable::new();
    for _ in 0..256 {
        let pid = table.alloc_pid();
        table.insert(Actor::new_rust_async(pid, Box::new(NoopBody), 16, 16));
        assert!(table.get(pid).is_some());
        let slot = table.pid_to_slot.remove(&pid.0).unwrap();
        let removed = table.slots[slot].take();
        assert!(removed.is_some());
        assert!(table.get(pid).is_none());
    }
}

#[test]
fn late_advance_past_a_full_rotation_fires_every_due_timer() {
    let mut wheel = LocalTimerWheel::new(0);
    let early = RawWord::local_pid(0, 1, 1).0;
    let later = RawWord::local_pid(0, 1, 2).0;
    let future = RawWord::local_pid(0, 1, 3).0;
    let rotation = dreamvm_core_actor::WHEEL_SLOTS as u64;
    // The first deadline shares a bucket with the wheel's current tick; the
    // scheduler wakes after both deadlines, more than a rotation later.
    wheel.schedule_at(rotation, early);
    wheel.schedule_at(rotation + 4, later);
    wheel.schedule_at(rotation + 500, future);

    let mut expired = Vec::new();
    wheel.advance_to(rotation + 104, &mut expired);
    expired.sort_by_key(|w| w.0);
    assert_eq!(expired, vec![RawWord(early), RawWord(later)]);
    assert_eq!(wheel.earliest_active_deadline(), Some(rotation + 500));
    assert_eq!(wheel.next_deadline_hint_ms, rotation + 500);
}

#[test]
fn a_timer_at_the_largest_deadline_is_still_reported() {
    let mut wheel = LocalTimerWheel::new(0);
    wheel.schedule_at(u64::MAX, RawWord::local_pid(0, 1, 1).0);
    assert_eq!(wheel.earliest_active_deadline(), Some(u64::MAX));
}

struct CancelFlag(Arc<AtomicBool>);
impl BirthWatcher for CancelFlag {
    fn cancel(self) {
        self.0.store(true, Ordering::Release);
    }
}

fn pending_spawn(pid: RawWord, slot_idx: u32) -> PendingSpawn {
    PendingSpawn {
        pid,
        slot_idx,
        target: SpawnTarget::RustHome(Box::new(NoopBody)),
        initial_link: None,
        initial_remote_link: None,
        initial_monitor: None,
        young_cap: 16,
        old_cap: 16,
        mem_opts: SpawnMemOpts::default(),
        group_leader: None,
        dictionary: Vec::new(),
        trace: Vec::new(),
        seq_token: None,
        spawn_reply: None,
    }
}

#[test]
fn uncommitted_spawn_custody_rolls_back_thread_watcher_name_and_pid() {
    const NAME: u32 = 40;
    let dir = PidSlotDirectory::new(1, 10, 11, 12);
    let (_, pid, _) = dir.reserve_pid_on(0);
    assert!(dir.register_name(NAME, pid));
    let cancelled = Arc::new(AtomicBool::new(false));
    let body_runs = Arc::new(AtomicUsize::new(0));
    let finished = Arc::new(AtomicBool::new(false));

    let gate = ThreadStartGate::new();
    let join = std::thread::spawn({
        let (gate, body_runs, finished) = (gate.clone(), body_runs.clone(), finished.clone());
        move || {
            if gate.wait_to_start() {
                body_runs.fetch_add(1, Ordering::AcqRel);
            }
            finished.store(true, Ordering::Release);
        }
    });
    let mut custody = SpawnCustody::with_birth_watcher(
        PidReservationGuard::new(&dir, pid),
        Some(CancelFlag(Arc::clone(&cancelled))),
    );
    custody.hold_thread(gate, join, |_| {
        panic!("an uncommitted thread is not retained")
    });
    drop(custody);

    assert!(finished.load(Ordering::Acquire), "the thread was joined");
    assert_eq!(body_runs.load(Ordering::Acquire), 0);
    assert!(cancelled.load(Ordering::Acquire));
    assert_eq!(dir.whereis_name(NAME), None);
    assert!(!dir.is_alive(pid));
    assert_eq!(dir.live_actors.load(Ordering::Acquire), 0);
}

#[test]
fn unwind_after_the_child_is_queued_leaves_it_to_the_scheduler() {
    let dir = PidSlotDirectory::new(1, 10, 11, 12);
    dir.shards[0].set_lazy_spawner(Arc::new(|_| panic!("the worker did not start")));
    let (_, pid, slot_idx) = dir.reserve_pid_on(0);
    let cancelled = Arc::new(AtomicBool::new(false));

    let gate = ThreadStartGate::new();
    let join = std::thread::spawn({
        let gate = gate.clone();
        move || assert!(gate.wait_to_start(), "a committed thread runs")
    });
    let (retained_tx, retained) = mpsc::channel();
    let mut custody = SpawnCustody::with_birth_watcher(
        PidReservationGuard::new(&dir, pid),
        Some(CancelFlag(Arc::clone(&cancelled))),
    );
    custody.hold_thread(gate, join, move |join| retained_tx.send(join).unwrap());
    let unwound = catch_unwind(AssertUnwindSafe(|| {
        dir.shards[0].enqueue_spawn_with_custody(pending_spawn(pid, slot_idx), custody);
    }));

    assert!(unwound.is_err());
    assert!(dir.is_alive(pid));
    assert!(!cancelled.load(Ordering::Acquire));
    retained
        .try_recv()
        .expect("handle retained")
        .join()
        .unwrap();
    let mut queued = Vec::new_in(OriginAlloc::new());
    dir.shards[0].drain_spawns(&mut queued);
    assert_eq!(queued.len(), 1);
    assert_eq!(queued[0].pid, pid);
}

#[test]
fn committed_spawn_custody_returns_the_watcher() {
    let dir = PidSlotDirectory::new(1, 10, 11, 12);
    let (_, pid, slot_idx) = dir.reserve_pid_on(0);
    let cancelled = Arc::new(AtomicBool::new(false));
    let custody = SpawnCustody::with_birth_watcher(
        PidReservationGuard::new(&dir, pid),
        Some(CancelFlag(Arc::clone(&cancelled))),
    );
    let watcher = dir.shards[0].enqueue_spawn_with_custody(pending_spawn(pid, slot_idx), custody);
    assert!(watcher.is_some());
    assert!(!cancelled.load(Ordering::Acquire));
    assert!(dir.is_alive(pid));
}
