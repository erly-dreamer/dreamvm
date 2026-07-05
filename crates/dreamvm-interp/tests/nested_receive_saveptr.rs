//! Nested selective-receive save-pointer fidelity (serving-flip HOP 9).
//!
//! # The candidate this guards
//!
//! The serving core-scale flip (`serving_steal_enabled()`) has been blocked for
//! eight hops by a ~1/36k `{timeout,{gen_server,call,...}}` orphan under `+S N`
//! work-stealing. Hops 1-8 exhausted the scheduler / inbox-primitive / cross-
//! scheduler-delivery space (alias routing #161/#172/#173, receive-scan/wakeup
//! loom G/H, the save_ptr-after-fold tail theorem, the producer stale-home-wake
//! path, and a 320k-migration real-thread rig). The last concrete modeled
//! candidate is a DIFFERENT layer: the interpreter's NESTED selective-receive
//! save-pointer save/restore.
//!
//! # The nested gen:call shape
//!
//! A gen_server handles an OUTER receive (its main loop) by making a NESTED
//! gen:call, which parks in an INNER selective receive. A message that matches
//! the OUTER pattern but arrives -- and is SKIPPED -- while the process is in the
//! inner receive must be matched by the OUTER receive when it resumes, never
//! orphaned to a later receive. That is the exact live symptom: a gen:call reply
//! delivered correctly, then skipped by the resumed outer scan and mis-routed to
//! `handle_info` ~27ms late.
//!
//! # OTP semantics being matched (erl_message.c)
//!
//! The per-process save pointer is SINGLE and shared by every nested receive.
//! `remove_message` (a match) and `timeout` (an after clause) both call
//! `erts_msgq_set_save_first(c_p)` -- reset it to the head. So when the inner
//! receive matches its own message it resets the save pointer, and the resumed
//! outer receive re-scans the whole queue from the head, finding the message the
//! inner scan skipped. DREAM mirrors this: `op_remove_message` ->
//! `Inbox::consume_current_message` sets `save_ptr = 0`; `op_timeout` ->
//! `Inbox::reset_save` sets `save_ptr = 0`. This test drives the real interp
//! Dispatcher through a real `.beam` fixture to prove the sequencing matches.
//!
//! # Determinism
//!
//! No timing race is needed. The driver hands the server `outer_start`, waits
//! for the `inner_ready` handshake (proving `outer_start` was consumed and the
//! mailbox drained), then sends the OUTER-matching `{outer_late, _}` message
//! FIRST and the INNER `{inner, _}` message SECOND. FIFO message ordering
//! between the single driver and the server guarantees `{outer_late, _}` sits
//! BEHIND `{inner, _}` in the mailbox, so the inner scan is forced to skip it
//! (advancing the save pointer) before matching `{inner, _}`. Whether the server
//! is already parked in the inner receive or still executing toward it is
//! irrelevant -- the save-pointer sequence is identical either way.
//!
//! # OTP 29.0.1 oracle (verified live, `erlc` + `mise exec -- escript`)
//!
//!   nested_receive_saveptr:probe/0       -> late_payload
//!   nested_receive_saveptr:probe_multi/0 -> [a,b]
//!
//! A stale save pointer that survived the inner match would leave the outer
//! resume scanning past the skipped message: the fixture's `after 2000 ->
//! orphaned` clause fires and the probe returns `orphaned` (the RED symptom).

use dreamvm_term::Term;
use dreamvm_test_harness::Harness;

const FIXTURE: &str = "nested_receive_saveptr";

fn run(function: &str) -> Term {
    let mut harness = Harness::new();
    harness
        .load_fixture(FIXTURE)
        .expect("nested_receive_saveptr fixture must load");
    harness
        .run_scheduled(FIXTURE, function, &[])
        .result
        .unwrap_or_else(|e| panic!("{function}() raised: {e}"))
}

fn atom(name: &str) -> Term {
    Term::atom(erly_symbols::Atom::from_utf8(name.as_bytes()).expect("valid atom"))
}

/// A message matching the OUTER pattern, skipped while the process is parked in
/// a NESTED inner receive, must be matched by the resumed OUTER receive -- not
/// orphaned. Correct save-pointer reset on the inner match returns
/// `late_payload`; a stale save pointer returns `orphaned`.
#[test]
fn outer_message_skipped_during_inner_receive_is_matched_on_resume() {
    assert_eq!(
        run("probe"),
        atom("late_payload"),
        "the OUTER-matching message skipped during the nested inner receive was \
         orphaned by the resumed outer scan -- the single save pointer was not \
         reset to the head on the inner match (OTP erts_msgq_set_save_first)"
    );
}

/// Several OUTER-matching messages interleaved with non-matching noise, all
/// skipped by the inner receive, must survive in mailbox order for the resumed
/// OUTER receives. Exercises `advance_save` over multiple entries and the FIFO
/// ordering guarantee across the save-pointer reset.
#[test]
fn multiple_outer_messages_skipped_during_inner_receive_survive_in_order() {
    let expected = Term::cons(atom("a"), Term::cons(atom("b"), Term::nil()));
    assert_eq!(
        run("probe_multi"),
        expected,
        "the OUTER-matching messages skipped during the nested inner receive \
         were lost or reordered by the resumed outer scan"
    );
}
