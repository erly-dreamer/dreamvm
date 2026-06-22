//! Cross-process `process_info/2` over OFF-SLOT parked states differential
//! oracle (observability O4 / ADR 0016).
//!
//! # What this covers
//!
//! `erlang:hibernate/3` collapses the call stack and points the process at its
//! resume MFA's entry, then DREAM parks it `Waiting`. From the saved state alone
//! that is indistinguishable from a process running the resume function, so a
//! `process_info(HibernatedPid, current_function)` reported the resume MFA
//! instead of OTP's `{erlang, hibernate, 3}`, and `status` reported `suspended`
//! instead of OTP's `waiting`. The `process.hibernating` marker (set by
//! `do_hibernate3`, cleared at slot entry the instant before the resumed MFA
//! runs) drives the introspection serve to report the OTP hibernate contract.
//!
//! # Differential discipline (ADR 0008)
//!
//! `process_info_blocked_states.beam` is compiled against the `mise.toml`-pinned
//! OTP 29.0.1. Run live, OTP 29.0.1 returns (verified with a standalone probe):
//!
//! ```text
//! HIBERNATE: [{current_function, {erlang, hibernate, 3}},
//!             {current_stacktrace, []},
//!             {status, waiting},
//!             {message_queue_len, 0}]
//! WAIT:      [{current_function, {process_info_blocked_states, looper, 0}},
//!             {current_stacktrace, [{..., looper, 0, [_]}]},
//!             {status, waiting},
//!             {message_queue_len, 0}]
//! ```
//!
//! The load-bearing divergence this pins: HIBERNATE `current_function` is
//! `{erlang, hibernate, 3}` (the BIF), NOT the resume MFA the collapsed saved
//! frame would otherwise report; `status` is `waiting` (NOT `suspended`); and
//! `current_stacktrace` is `[]`. The receive-infinity (plain WAITING) case is
//! the always-correct baseline.
//!
//! The per-frame location slot is normalised per the O4 doc's section-7 rule
//! (DREAM emits `[]`, OTP emits `[{file,_},{line,_}]`); the MFA is the pinned,
//! BEAM-semantic part.

use std::sync::Arc;

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::BifTable;
use dreamvm_ir::{AtomLowerer, DreamModule, lower};
use dreamvm_process::SpawnOpts;
use dreamvm_sched::{EntryPoint, RunResult, Scheduler};
use dreamvm_term::{ReprView, Term};

struct TableLowerer<'a>(&'a AtomTable);
impl AtomLowerer for TableLowerer<'_> {
    fn lower_atom(&self, atom: &erly_symbols::Atom) -> dreamvm_term::AtomIndex {
        self.0.intern(atom.as_str()).expect("atom table cap")
    }
}

/// Load a fixture, spawn `Module:run/0`, drive to completion, return the exit
/// value. Mirrors `process_info_cross_oracle::run_fixture`. A wedge surfaces as
/// the "drained 50 times" panic (the failing-first signal for the hibernate /
/// suspend hang).
fn run_fixture(fixture_name: &str) -> Term {
    let bytes = dreamvm_test_fixtures::fixture_bytes(fixture_name);
    let repr = dreamvm_loader::parse_beam(bytes).expect("parse beam");

    let atom_table = AtomTable::default();
    let bif_table = BifTable::new();
    let module: DreamModule =
        lower(&repr, &TableLowerer(&atom_table), &bif_table).expect("lower module");

    let mut sched = Scheduler::new(atom_table, bif_table);
    let arc_mod = Arc::new(module.clone());
    sched.register_module(Arc::clone(&arc_mod));

    let run_fn = sched.atom_table().intern("run").expect("intern run");
    let entry_pid = sched.spawn(
        module,
        EntryPoint {
            function: run_fn,
            args: vec![],
        },
        SpawnOpts::default(),
    );

    let mut consecutive_drains = 0;
    for _ in 0..20_000 {
        match sched.run_one() {
            RunResult::Exited(pid, _, value) if pid == entry_pid => return value,
            RunResult::Exception(pid, err) if pid == entry_pid => {
                panic!("fixture {fixture_name}: entry pid raised: {err:?}")
            }
            RunResult::Drained => {
                consecutive_drains += 1;
                if consecutive_drains >= 50 {
                    panic!("fixture {fixture_name}: scheduler drained 50 times without progress")
                }
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
            RunResult::NodeTerminated(r) => panic!("node terminated: {r:?}"),
            _ => consecutive_drains = 0,
        }
    }
    panic!("fixture {fixture_name}: entry pid did not exit within 20_000 slots")
}

fn list_elems(mut term: &Term) -> Vec<Term> {
    let mut out = Vec::new();
    loop {
        match term.view() {
            ReprView::Nil => return out,
            ReprView::Cons(head, tail) => {
                out.push(head.clone());
                term = tail;
            }
            other => panic!("expected proper list, found {other:?}"),
        }
    }
}

fn atom_str(term: &Term, what: &str) -> String {
    match term.view() {
        ReprView::Atom(a) => a.atom().as_str().to_owned(),
        other => panic!("{what} must be an atom, got {other:?}"),
    }
}

/// `{Key, Value}` -> `(key_string, value)`.
fn key_value(term: &Term, what: &str) -> (String, Term) {
    match term.view() {
        ReprView::Tuple(elems) if elems.len() == 2 => (
            atom_str(&elems[0], &format!("{what} key")),
            elems[1].clone(),
        ),
        other => panic!("{what} must be a {{Key, Value}} 2-tuple, got {other:?}"),
    }
}

/// Look up `key` in a `[{Key, Value}]` proplist, panicking if absent.
fn proplist_get(list: &Term, key: &str) -> Term {
    for entry in list_elems(list) {
        let (k, v) = key_value(&entry, "proplist entry");
        if k == key {
            return v;
        }
    }
    panic!("proplist missing key `{key}`");
}

/// `{M, F, A}` -> `(module, function, arity)`.
fn mfa_3tuple(term: &Term, what: &str) -> (String, String, i64) {
    match term.view() {
        ReprView::Tuple(elems) if elems.len() == 3 => (
            atom_str(&elems[0], &format!("{what} module")),
            atom_str(&elems[1], &format!("{what} function")),
            match elems[2].view() {
                ReprView::Int(n) => n,
                other => panic!("{what} arity must be an integer, got {other:?}"),
            },
        ),
        other => panic!("{what} must be a {{M, F, A}} 3-tuple, got {other:?}"),
    }
}

#[test]
fn process_info_blocked_states_match_otp() {
    // run/0 returns `{ok, HibInfo, WaitInfo}` -- each a 4-key proplist of
    // [current_function, current_stacktrace, status, message_queue_len]. A
    // hibernate wedge surfaces as the run_fixture "drained" panic.
    let result = run_fixture("process_info_blocked_states");

    let top = match result.view() {
        ReprView::Tuple(elems) if elems.len() == 3 => elems,
        other => panic!("run/0 must return {{ok, HibInfo, WaitInfo}}, got {other:?}"),
    };
    assert_eq!(atom_str(&top[0], "leading tag"), "ok");
    let hib = &top[1];
    let wait = &top[2];

    // --- HIBERNATE: the load-bearing divergence ---------------------------
    // current_function = {erlang, hibernate, 3} (the BIF, NOT the resume MFA).
    assert_eq!(
        mfa_3tuple(
            &proplist_get(hib, "current_function"),
            "hib current_function"
        ),
        ("erlang".to_owned(), "hibernate".to_owned(), 3),
        "a hibernated process reports current_function {{erlang, hibernate, 3}} (OTP 29.0.1)"
    );
    // current_stacktrace = [] (the stack was discarded on hibernate).
    assert!(
        matches!(
            proplist_get(hib, "current_stacktrace").view(),
            ReprView::Nil
        ),
        "a hibernated process reports an EMPTY current_stacktrace (OTP 29.0.1)"
    );
    // status = waiting (NOT suspended -- the prior DREAM mapping was wrong).
    assert_eq!(
        atom_str(&proplist_get(hib, "status"), "hib status"),
        "waiting",
        "a hibernated process reports {{status, waiting}} (OTP 29.0.1), NOT suspended"
    );
    // message_queue_len = 0.
    assert!(
        matches!(
            proplist_get(hib, "message_queue_len").view(),
            ReprView::Int(0)
        ),
        "a hibernated process has an empty mailbox -> {{message_queue_len, 0}}"
    );

    // --- RECEIVE-INFINITY (plain WAITING) baseline ------------------------
    // Already-correct path: status waiting, real frame.
    assert_eq!(
        mfa_3tuple(
            &proplist_get(wait, "current_function"),
            "wait current_function"
        ),
        (
            "process_info_blocked_states".to_owned(),
            "looper".to_owned(),
            0
        ),
        "a receive-parked process reports its real frame (the always-correct baseline)"
    );
    assert_eq!(
        atom_str(&proplist_get(wait, "status"), "wait status"),
        "waiting",
        "a receive-parked process reports {{status, waiting}}"
    );
}
