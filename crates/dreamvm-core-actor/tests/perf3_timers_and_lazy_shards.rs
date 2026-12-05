//! `LocalTimerWheel` earliest-deadline tracking across cancel, advance, and clear,
//! BIF timer stripe heap rebuilds under cancel churn, and the messages-only drain.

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

    // Cancelling the earliest while another entry remains in the same bucket.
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

/// Cancelling many timers that are not the stripe's earliest leaves stale heap
/// entries until the stripe rebuilds its heap from the live timers. The rebuilt
/// heap must still hold every live timer: here the later survivor becomes the
/// earliest once the anchor is cancelled, and it still fires.
#[test]
fn bif_timer_stripe_rebuild_keeps_live_timers_under_cancel_churn() {
    let dir = PidSlotDirectory::new(2, 1, 2, 3);
    let (_, dest_pid, _) = dir.reserve_pid_on(0);
    let schedule = |ref_id: u64, deadline: u64| {
        dir.schedule_bif_timer(
            ref_id,
            deadline,
            false,
            dest_pid,
            DetachedTerm::immediate(RawWord::small(ref_id as i64)),
        );
    };

    // Timer references select one of 16 stripes by their low bits; every reference
    // here is a multiple of 16, so all of them share one stripe.
    let anchor = 16u64;
    let survivor = 32u64;
    schedule(anchor, 10_000);
    schedule(survivor, 40_000);
    for k in 3..=1_026u64 {
        let r = 16 * k;
        schedule(r, 30_000 + k);
        assert!(dir.cancel_bif_timer(r).is_some());
    }

    assert_eq!(dir.earliest_bif_timer_deadline(), Some(10_000));
    assert!(dir.cancel_bif_timer(anchor).is_some());
    assert_eq!(dir.earliest_bif_timer_deadline(), Some(40_000));
    assert_eq!(dir.advance_bif_timers_to(40_000), 1);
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
