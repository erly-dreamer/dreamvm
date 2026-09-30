//! A process self-introspecting via the exact `proc_lib:my_info_1/3` LIST-key
//! call -- `process_info(self(), [registered_name, dictionary,
//! message_queue_len, links, trap_exit, status, messages])` -- WHILE running
//! its OWN termination code must read its LIVE state, never `undefined`.
//!
//! A process is alive to ITSELF while running its own termination sequence;
//! the transition to the not-alive `undefined` view is for OTHER observers /
//! once the exit is committed (`erts/emulator/beam/erl_process.c` sets
//! `ERTS_PSFLG_EXITING` at the exit commit, AFTER the proc_lib crash report
//! runs; `erl_bif_info.c::process_info_aux` serves the self/running process).
//!
//! `proc_lib:my_info_1/3` (the crash-report builder) reads exactly this key
//! list and then `lists:keyfind(dictionary, 1, PInfo)` / `keyfind(messages,
//! 1, PInfo)`. If the self-info came back `undefined`, the keyfind would raise
//! and the crash report would crash -- cascading child crash reports and
//! breaking supervisor restart-intensity accounting (the supervisor-
//! correctness bug this guards).
//!
//! OTP 29.0.5 oracle (verified live, `erlc` + `escript`):
//!   probe/0 -> {[{dk, dv}], [m1, m2]}

#[path = "support/portable_terms.rs"]
mod portable_terms;
use portable_terms::*;

use dreamvm_test_harness::Harness;
use erly_etf::Term;

const FIXTURE: &str = "proc_info_self_my_info";

fn atom(name: &str) -> Term {
    Term::Atom(erly_symbols::Atom::from_utf8(name.as_bytes()).unwrap())
}

/// `proc_info_self_my_info:probe/0` returns `{Dict, Msgs}` observed from inside
/// the worker's own termination handler -- the live dictionary `[{dk, dv}]` and
/// the live mailbox `[m1, m2]`, NOT `undefined`.
#[test]
fn self_info_during_own_termination_reads_live_state() {
    let mut harness = Harness::new();
    harness
        .load_fixture(FIXTURE)
        .expect("proc_info_self_my_info fixture must load");
    let result = harness
        .run_scheduled_etf(FIXTURE, "probe", &[])
        .result
        .map(portable)
        .expect("probe/0 must complete without error");

    // Expected: {[{dk, dv}], [m1, m2]}.
    let dict = cons(Term::Tuple(vec![atom("dk"), atom("dv")]), Term::Nil);
    let msgs = cons(atom("m1"), cons(atom("m2"), Term::Nil));
    let expected = Term::Tuple(vec![dict, msgs]);

    assert_eq!(
        result, expected,
        "process_info(self(), [dictionary, messages, ...]) read during the \
         process's OWN termination code must return the live dictionary + \
         mailbox (a dying process is alive to ITSELF); got {result:?}. A \
         `{{undefined, ...}}`-shaped result means the process was marked \
         not-alive to itself too early."
    );

    // Belt-and-braces: assert the result is the 2-tuple shape, so a future
    // regression that returns the atom `timeout` (worker crashed building the
    // report) is caught loudly rather than slipping past the structural eq.
    match &result {
        Term::Tuple(elems) if elems.len() == 2 => {}
        other => panic!("probe/0 must return a 2-tuple, got {other:?}"),
    }
}
