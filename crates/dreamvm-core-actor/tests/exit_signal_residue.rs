//! Signals that reach a process after its last drain are answered when its slot is
//! released, as OTP's `erts_proc_sig_handle_exit` (`erl_proc_sig_queue.c`) answers
//! them for an exiting process: a monitor request gets `DOWN` and a link request an
//! exit signal, both with reason `noproc`. Dropping them used to leave a
//! `gen:call`er waiting forever on a monitor whose target had just died.

use dreamvm_core_actor::{DetachedTerm, PidSlotDirectory, SignalEnvelope};
use dreamvm_core_heap::{OriginAlloc, Processes};
use dreamvm_core_word::RawWord;

const NOPROC: u32 = 12;

fn drain(dir: &PidSlotDirectory, pid: RawWord) -> Vec<SignalEnvelope, OriginAlloc<Processes>> {
    let mut out = Vec::new_in(OriginAlloc::new());
    dir.slot_for_pid(pid)
        .expect("live observer")
        .drain_into(&mut out);
    out
}

fn is_noproc(reason: &DetachedTerm) -> bool {
    matches!(reason, DetachedTerm::Immediate(w) if *w == RawWord::atom(NOPROC))
}

#[test]
fn monitor_and_link_requests_left_in_a_dead_slot_are_answered_with_noproc() {
    let dir = PidSlotDirectory::new(2, 10, 11, NOPROC);
    let (_, target, _) = dir.reserve_pid_on(1);
    let (_, observer, _) = dir.reserve_pid_on(0);

    assert!(dir.send_signal(
        target,
        SignalEnvelope::Monitor {
            observer,
            monitor_ref: 77,
            named_target_atom: 0,
        },
    ));
    assert!(dir.send_signal(target, SignalEnvelope::Link { from: observer }));
    assert!(dir.send_signal(
        target,
        SignalEnvelope::Message {
            from: observer,
            payload: DetachedTerm::immediate(RawWord::small(1)),
        },
    ));
    dir.release_pid(target);

    let answers = drain(&dir, observer);
    assert_eq!(answers.len(), 2, "messages are discarded: {answers:?}");
    assert!(matches!(
        &answers[0],
        SignalEnvelope::Down { monitor_ref: 77, dead_pid, named_target_atom: 0, reason }
            if *dead_pid == target && is_noproc(reason)
    ));
    assert!(matches!(
        &answers[1],
        SignalEnvelope::Exit { from, reason, linked: true, direct_kill: false, .. }
            if *from == target && is_noproc(reason)
    ));

    // Once released, the slot refuses new signals, so senders answer them themselves.
    assert!(!dir.send_signal(target, SignalEnvelope::Link { from: observer }));
}
