//! Perf-3 regression tests for `LocalTimerWheel` O(1) bitset active-bucket tracking
//! and `BifTimerShard` tombstone compaction under heavy cancel churn.

#![forbid(unsafe_code)]

use dreamvm_core_actor::{DetachedTerm, LocalTimerWheel, PidSlotDirectory, WHEEL_SLOTS};
use dreamvm_core_word::RawWord;

#[test]
fn bitset_timer_wheel_tracks_earliest_deadline_across_cancel_advance_and_wrap() {
    let mut wheel = LocalTimerWheel::new(1_000);
    assert_eq!(wheel.earliest_active_deadline(), None);

    let t_early = wheel.schedule_at(1_005, 11);
    let t_same_slot = wheel.schedule_at(1_005 + WHEEL_SLOTS as u64, 12);
    let t_mid = wheel.schedule_at(2_500, 13);
    let t_late = wheel.schedule_at(6_200, 14);

    assert_eq!(wheel.next_deadline_hint_ms, 1_005);
    assert_eq!(wheel.earliest_active_deadline(), Some(1_005));

    // Cancelling earliest while another entry remains in the SAME bucket keeps bit set!
    assert_eq!(wheel.cancel(t_early), Some(5));
    assert_eq!(wheel.next_deadline_hint_ms, 2_500);
    assert_eq!(wheel.earliest_active_deadline(), Some(2_500));

    // Cancelling the remaining entry in that bucket clears its bit cleanly.
    assert!(wheel.cancel(t_same_slot).is_some());
    assert_eq!(wheel.earliest_active_deadline(), Some(2_500));

    let mut expired = Vec::new();
    wheel.advance_to(2_500, &mut expired);
    assert_eq!(expired, vec![RawWord(13)]);
    assert_eq!(wheel.next_deadline_hint_ms, 6_200);
    assert_eq!(wheel.earliest_active_deadline(), Some(6_200));

    assert_eq!(wheel.clear_timers(Some(RawWord(14))), 1);
    assert_eq!(wheel.earliest_active_deadline(), None);
    assert_eq!(wheel.next_deadline_hint_ms, u64::MAX);
    assert_eq!(wheel.cancel(t_mid), None);
    assert_eq!(wheel.cancel(t_late), None);
}

#[test]
fn bif_timer_shard_compacts_tombstones_under_heavy_cancel_churn() {
    let dir = PidSlotDirectory::new(2, 1, 2, 3);
    let (_, dest_pid, _) = dir.reserve_pid_on(0);

    // Keep one long-lived anchor timer while churning 1,024 non-earliest timers.
    let anchor_ref = 1u64;
    dir.schedule_bif_timer(
        anchor_ref,
        60_000,
        false,
        dest_pid,
        DetachedTerm::immediate(RawWord::small(99)),
    );
    for r in 2..=1_025u64 {
        dir.schedule_bif_timer(
            r,
            30_000 + (r % 500),
            false,
            dest_pid,
            DetachedTerm::immediate(RawWord::small(r as i64)),
        );
        assert!(dir.cancel_bif_timer(r).is_some());
    }

    assert_eq!(dir.earliest_bif_timer_deadline(), Some(60_000));
    assert!(dir.cancel_bif_timer(anchor_ref).is_some());
    assert_eq!(dir.earliest_bif_timer_deadline(), None);
}

#[test]
fn try_drain_messages_only_returns_sender_and_respects_isolate_quota_and_traced_signals() {
    use dreamvm_core_actor::{DetachedSeqTraceToken, SignalEnvelope};
    use dreamvm_core_heap::quota::{IsolateMemoryQuota, IsolateQuotaAccount, with_isolate_quota};

    let dir = PidSlotDirectory::new(2, 1, 2, 3);
    let (_, dest_pid, _) = dir.reserve_pid_on(0);
    let (_, generation, _) = dest_pid.as_pid().expect("pid");
    let port_w = RawWord::port(7, 0);
    let slot = dir.slot_for_pid(dest_pid).expect("slot");

    assert!(slot.push_signal(
        generation,
        SignalEnvelope::Message {
            from: port_w,
            payload: DetachedTerm::immediate(RawWord::small(10)),
        },
    ));

    // When an isolate quota is active, the fast path must bail out so normal
    // signal folding enforces `check_mailbox_enqueue`.
    let acct = IsolateQuotaAccount::new(IsolateMemoryQuota::default());
    let bypassed = with_isolate_quota(Some(&acct), || slot.try_drain_messages_only());
    assert!(bypassed.is_none());

    // Outside isolate quota, `(from, payload)` is returned cleanly.
    let drained = slot.try_drain_messages_only().expect("drained");
    assert_eq!(drained.len(), 1);
    assert_eq!(drained[0].0, port_w);

    // Non-ordinary signals (`TracedMessage`) refuse `try_drain_messages_only`.
    assert!(slot.push_signal(
        generation,
        SignalEnvelope::TracedMessage {
            from: dest_pid,
            payload: DetachedTerm::immediate(RawWord::small(11)),
            seq_token: DetachedSeqTraceToken {
                flags: 1,
                label: DetachedTerm::immediate(RawWord::small(42)),
                serial: 1,
                sender: DetachedTerm::immediate(dest_pid),
                lastcnt: 0,
                reset_epoch: 0,
            },
        },
    ));
    assert!(slot.try_drain_messages_only().is_none());
}
