//! Tests for `rizer_fprof::FprofAnalysis::compute`.
//!
//! Failing-test-first: these tests were written before the
//! aggregation was wired into `lib.rs`; they must all fail
//! until the public surface is exposed.
//!
//! ## Hand-computed expected values
//!
//! For the "two-call chain" fixture:
//!
//! ```
//! Events (in order):
//!   T=0  Call  pid=P1  callee=foo/0  caller=None
//!   T=10 Call  pid=P1  callee=bar/0  caller=foo/0
//!   T=20 ReturnTo pid=P1  target=foo/0
//!   T=30 ReturnTo pid=P1  target=None
//! ```
//!
//! Expected:
//!   - foo/0: cnt=1, own=(10+10)=20µs, acc=30µs
//!   - bar/0: cnt=1, own=10µs, acc=10µs
//!
//! For the "single no-callee" fixture:
//!   T=0  Call  pid=P1  callee=foo/0  caller=None
//!   T=50 ReturnTo pid=P1  target=None
//!
//!   - foo/0: cnt=1, own=50µs, acc=50µs
//!
//! For the "two sequential calls" fixture (no nesting):
//!   T=0   Call  pid=P1  callee=foo/0  caller=None
//!   T=30  ReturnTo pid=P1  target=None
//!   T=30  Call  pid=P1  callee=bar/0  caller=None
//!   T=80  ReturnTo pid=P1  target=None
//!
//!   - foo/0: cnt=1, own=30µs, acc=30µs
//!   - bar/0: cnt=1, own=50µs, acc=50µs

use rizer_fprof::{FprofAnalysis, FprofEvent, FprofMfa, FprofMfaArgs};
use rizer_symbols::{Atom, Pid};
use rizer_trace_events::Timestamp;

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

fn atom(s: &str) -> Atom {
    Atom::from_utf8(s.as_bytes()).expect("valid atom")
}

fn pid() -> Pid {
    Pid::new(atom("nonode@nohost"), 1, 0, 1)
}

fn pid2() -> Pid {
    Pid::new(atom("nonode@nohost"), 2, 0, 1)
}

fn mfa(m: &str, f: &str, a: u32) -> FprofMfa {
    FprofMfa {
        module: atom(m),
        function: atom(f),
        arity: a,
    }
}

fn ts(micro_seconds: u32) -> Timestamp {
    Timestamp::NowStyle {
        mega_seconds: 0,
        seconds: 0,
        micro_seconds,
    }
}

fn call(callee: FprofMfa, caller: Option<FprofMfa>, t: u32) -> FprofEvent {
    FprofEvent::Call {
        pid: pid(),
        callee,
        caller,
        timestamp: ts(t),
    }
}

fn return_to(target: Option<FprofMfa>, t: u32) -> FprofEvent {
    FprofEvent::ReturnTo {
        pid: pid(),
        target,
        timestamp: ts(t),
    }
}

fn call_pid(pid: Pid, callee: FprofMfa, caller: Option<FprofMfa>, t: u32) -> FprofEvent {
    FprofEvent::Call {
        pid,
        callee,
        caller,
        timestamp: ts(t),
    }
}

fn return_to_pid(pid: Pid, target: Option<FprofMfa>, t: u32) -> FprofEvent {
    FprofEvent::ReturnTo {
        pid,
        target,
        timestamp: ts(t),
    }
}

fn in_event(pid: Pid, mfa: Option<FprofMfa>, t: u32) -> FprofEvent {
    FprofEvent::In {
        pid,
        mfa,
        timestamp: ts(t),
    }
}

// ---------------------------------------------------------------------------
// Unit tests -- hand-computed expected values
// ---------------------------------------------------------------------------

#[test]
fn single_function_own_equals_acc() {
    // foo/0 called at T=0, returned at T=50.
    // cnt=1, own=50, acc=50.
    let events = vec![call(mfa("m", "foo", 0), None, 0), return_to(None, 50)];

    let analysis = FprofAnalysis::compute(&events);
    let timing = analysis
        .mfa(&mfa("m", "foo", 0))
        .expect("foo/0 must appear in analysis");

    assert_eq!(timing.cnt, 1, "cnt");
    assert_eq!(timing.own, 50, "own");
    assert_eq!(timing.acc, 50, "acc");
}

#[test]
fn two_call_chain_own_and_acc() {
    // foo calls bar. Hand-computed above.
    let foo = mfa("m", "foo", 0);
    let bar = mfa("m", "bar", 0);
    let events = vec![
        call(foo.clone(), None, 0),
        call(bar.clone(), Some(foo.clone()), 10),
        return_to(Some(foo.clone()), 20),
        return_to(None, 30),
    ];

    let analysis = FprofAnalysis::compute(&events);

    let foo_t = analysis.mfa(&foo).expect("foo/0 must appear");
    assert_eq!(foo_t.cnt, 1, "foo cnt");
    assert_eq!(
        foo_t.own, 20,
        "foo own (10µs before bar + 10µs after bar returned)"
    );
    assert_eq!(foo_t.acc, 30, "foo acc");

    let bar_t = analysis.mfa(&bar).expect("bar/0 must appear");
    assert_eq!(bar_t.cnt, 1, "bar cnt");
    assert_eq!(bar_t.own, 10, "bar own");
    assert_eq!(bar_t.acc, 10, "bar acc");
}

#[test]
fn two_sequential_calls_no_nesting() {
    let foo = mfa("m", "foo", 0);
    let bar = mfa("m", "bar", 0);
    let events = vec![
        call(foo.clone(), None, 0),
        return_to(None, 30),
        call(bar.clone(), None, 30),
        return_to(None, 80),
    ];

    let analysis = FprofAnalysis::compute(&events);

    let foo_t = analysis.mfa(&foo).expect("foo must appear");
    assert_eq!(foo_t.cnt, 1, "foo cnt");
    assert_eq!(foo_t.own, 30, "foo own");
    assert_eq!(foo_t.acc, 30, "foo acc");

    let bar_t = analysis.mfa(&bar).expect("bar must appear");
    assert_eq!(bar_t.cnt, 1, "bar cnt");
    assert_eq!(bar_t.own, 50, "bar own");
    assert_eq!(bar_t.acc, 50, "bar acc");
}

#[test]
fn call_count_increments_per_call() {
    // foo called 3 times sequentially.
    let foo = mfa("m", "foo", 0);
    let mut events = Vec::new();
    let mut t = 0u32;
    for _ in 0..3 {
        events.push(call(foo.clone(), None, t));
        t += 10;
        events.push(return_to(None, t));
    }

    let analysis = FprofAnalysis::compute(&events);
    let timing = analysis.mfa(&foo).expect("foo must appear");
    assert_eq!(timing.cnt, 3, "cnt must be 3");
    assert_eq!(timing.own, 30, "own = 3*10");
    assert_eq!(timing.acc, 30, "acc = 3*10");
}

#[test]
fn unknown_and_drop_events_do_not_contribute() {
    use rizer_etf::Term;
    let foo = mfa("m", "foo", 0);
    let events = vec![
        FprofEvent::Unknown {
            term: Term::SmallInteger(0),
        },
        call(foo.clone(), None, 0),
        FprofEvent::Drop { dropped: 5 },
        return_to(None, 25),
    ];
    let analysis = FprofAnalysis::compute(&events);
    let timing = analysis.mfa(&foo).expect("foo must appear");
    assert_eq!(timing.cnt, 1);
    assert_eq!(timing.own, 25);
    assert_eq!(timing.acc, 25);
}

#[test]
fn function_absent_from_empty_trace() {
    let foo = mfa("m", "foo", 0);
    let analysis = FprofAnalysis::compute(&[]);
    assert!(
        analysis.mfa(&foo).is_none(),
        "foo should not appear in an empty trace"
    );
}

#[test]
fn three_deep_nesting_acc_attribution() {
    // a calls b calls c.
    // a: T=0..60 (acc=60), b: T=10..50 (acc=40), c: T=20..40 (acc=20).
    // own: a = (10 + 10) = 20, b = (10 + 10) = 20, c = 20.
    let a = mfa("m", "a", 0);
    let b = mfa("m", "b", 0);
    let c = mfa("m", "c", 0);
    let events = vec![
        call(a.clone(), None, 0),
        call(b.clone(), Some(a.clone()), 10),
        call(c.clone(), Some(b.clone()), 20),
        return_to(Some(b.clone()), 40),
        return_to(Some(a.clone()), 50),
        return_to(None, 60),
    ];

    let analysis = FprofAnalysis::compute(&events);

    let a_t = analysis.mfa(&a).expect("a");
    assert_eq!(a_t.cnt, 1, "a cnt");
    assert_eq!(a_t.acc, 60, "a acc");
    assert_eq!(a_t.own, 20, "a own = 10 (before b) + 10 (after b returned)");

    let b_t = analysis.mfa(&b).expect("b");
    assert_eq!(b_t.cnt, 1, "b cnt");
    assert_eq!(b_t.acc, 40, "b acc");
    assert_eq!(b_t.own, 20, "b own = 10 (before c) + 10 (after c returned)");

    let c_t = analysis.mfa(&c).expect("c");
    assert_eq!(c_t.cnt, 1, "c cnt");
    assert_eq!(c_t.acc, 20, "c acc");
    assert_eq!(c_t.own, 20, "c own");
}

// ---------------------------------------------------------------------------
// Integration: real fixtures
// ---------------------------------------------------------------------------

#[test]
fn prime_fold_fixture_yields_expected_call_counts() {
    // Open the committed prime-fold-typical fixture and verify that
    // the aggregation produces call counts matching the oracle's
    // top_mfa_calls (which equals CNT per fprof semantics).
    //
    // The oracle records call counts matching `fprof:analyse`; our
    // FprofAnalysis::compute must match them.
    let path = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/prime-fold-typical/fprof.trace");

    let profile = rizer_fprof::open(&path)
        .unwrap_or_else(|e| panic!("opening prime-fold-typical fixture: {e}"));

    let analysis = FprofAnalysis::compute(profile.events());

    // From the oracle: fprof_worker:is_prime/2 was called 2207 times.
    let is_prime2 = FprofMfa {
        module: Atom::from_utf8(b"fprof_worker").unwrap(),
        function: Atom::from_utf8(b"is_prime").unwrap(),
        arity: 2,
    };
    let t = analysis
        .mfa(&is_prime2)
        .expect("fprof_worker:is_prime/2 must appear");
    assert_eq!(t.cnt, 2207, "fprof_worker:is_prime/2 cnt");

    // fprof_worker:count_if_prime/2 was called 500 times.
    let count_if_prime = FprofMfa {
        module: Atom::from_utf8(b"fprof_worker").unwrap(),
        function: Atom::from_utf8(b"count_if_prime").unwrap(),
        arity: 2,
    };
    let t2 = analysis
        .mfa(&count_if_prime)
        .expect("fprof_worker:count_if_prime/2 must appear");
    assert_eq!(t2.cnt, 500, "fprof_worker:count_if_prime/2 cnt");
}

// ---------------------------------------------------------------------------
// F-0002: init_cnt=2 first-call uses FirstInTS, not TS
// (fprof.erl:1427, 2596-2602, 2617-2627, 2864-2874, 3004-3005)
// ---------------------------------------------------------------------------

#[test]
fn spawned_process_first_call_uses_first_in_ts() {
    // Scenario mirrors fprof.erl:2617-2627 (init_cnt=2 arm).
    //
    // After trace_spawn and trace_in, OTP leaves the spawned process with
    // stack [[{w:r, FirstInTS=10}]] and init_cnt=2.  When the first call
    // event arrives (callee=w:r, CP=undefined), the init_cnt=2 arm fires:
    //   OldStack=[], call_push(w:r, FirstInTS=10, []) -> stack [[{w:r,10}]].
    //
    // Pre-fix: the arm is absent.  The single-level catch-all fires instead:
    //   call_shove(w:r, T=20) -> level0 becomes [(w:r,20),(w:r,10)].
    //   Stack = [[(w:r,20),(w:r,10)]].
    //
    // The two stack shapes diverge when a subsequent call arrives with a CP
    // that is neither w:r nor anything already in the stack (CP=ext below).
    // The catch-all single-level arm inserts CP as a second level using TS0
    // from the FRONT of the existing level.
    //   Post-fix front ts = 10  -> ext inserted with ts=10.
    //   Pre-fix  front ts = 20  -> ext inserted with ts=20.
    //
    // On ReturnTo ext at T=40, ext's ACC = 40 - ext_ts:
    //   Post-fix: 40-10=30µs.
    //   Pre-fix:  40-20=20µs.
    //
    // That 10µs difference is the observable signal for this test.
    let worker_run = mfa("worker", "run", 0);
    let baz = mfa("worker", "baz", 0);
    let ext = mfa("worker", "ext", 0);
    let p2 = pid2();

    let events = vec![
        // Spawned: sets init_cnt=2 for p2.
        FprofEvent::Spawned {
            pid: p2.clone(),
            parent: pid(),
            init: FprofMfaArgs::Arity(worker_run.clone()),
            timestamp: ts(0),
        },
        // First scheduling at T=10 (FirstInTS).
        in_event(p2.clone(), Some(worker_run.clone()), 10),
        // init_cnt=2 arm: callee==stack head==w:r, CP=undefined.
        call_pid(p2.clone(), worker_run.clone(), None, 20),
        // Call baz with CP=ext (unknown to stack).  Single-level catch-all
        // inserts ext as a second level using TS0 from the stack front.
        call_pid(p2.clone(), baz.clone(), Some(ext.clone()), 30),
        // ReturnTo ext: ext ACC = 40 - ext_ts.
        return_to_pid(p2.clone(), Some(ext.clone()), 40),
        return_to_pid(p2.clone(), None, 50),
    ];

    let analysis = FprofAnalysis::compute(&events);

    let et = analysis.mfa(&ext).expect("ext must appear");

    // The discriminating observable: ext is inserted as a second level
    // when baz is called (single-level catch-all, fprof.erl:2665-2675).
    // The ts given to ext is TS0 = front timestamp of the existing stack.
    //
    // Post-fix (init_cnt=2 arm fires at T=20):
    //   Stack after arm = [[{w:r, FirstInTS=10}]]. Front ts = 10.
    //   ext inserted with ts=10.
    //   ReturnTo ext at T=40: ext ACC = 40-10 = 30.
    //   ReturnTo None at T=50: ext ACC += 50-40 = 10.
    //   Total ext ACC = 40µs.
    //
    // Pre-fix (call_shove at T=20 instead):
    //   Stack after shove = [[(w:r,20),(w:r,10)]]. Front ts = 20.
    //   ext inserted with ts=20.
    //   ReturnTo ext at T=40: ext ACC = 40-20 = 20.
    //   ReturnTo None at T=50: ext ACC += 10.
    //   Total ext ACC = 30µs.
    //
    // Post-fix gives 40µs; pre-fix gives 30µs.
    assert_eq!(
        et.acc, 40,
        "ext acc must be 40µs (ext inserted using FirstInTS=10, not T_call=20)"
    );
}

// ---------------------------------------------------------------------------
// F-0003: Three-level Func0/Func0/CP pattern for tail-recursive collapse
// (fprof.erl:2654-2664)
// ---------------------------------------------------------------------------

#[test]
fn trace_call_three_level_collapse_pattern_charges_acc() {
    // Mirrors fprof.erl:2654-2664:
    // "Artificial case that only should happen when stack recursive
    //  short cycle collapsing has been done, otherwise CP should not
    //  occur so far from the stack front."
    //
    // Stack construction:
    //   T=0  Call cp/0 (caller=None)           -> [[{cp,0}]]
    //   T=1  Call foo/0 (caller=cp)            -> [[{foo,1}],[{cp,0}]]
    //   T=2  Call foo/0 (caller=foo)           -> [[{foo,2}],[{foo,1}],[{cp,0}]]
    //     (level 0 front=foo, level 1 front=foo, level 2 front=cp)
    //   T=10 Call baz/0 (caller=cp)
    //     Three-level arm: Func0=foo, CP=cp at level 2.
    //     trace_return_to_int(foo, T=10, stack) then call_shove(baz, T=10, ...).
    //   T=15 ReturnTo cp.
    //   T=20 ReturnTo None.
    //
    // Hand-computed expected values (same for pre- and post-fix totals;
    // the fix corrects intermediate stack state, not per-MFA totals in
    // this scenario -- tight oracle coverage deferred to rizer-fprof oracle):
    //   cp:  cnt=1, own=1+5=6, acc=15+5=20
    //   foo: cnt=2, own=1+8=9, acc=14
    //   baz: cnt=1, own=5, acc=5
    let cp = mfa("m", "cp", 0);
    let foo = mfa("m", "foo", 0);
    let baz = mfa("m", "baz", 0);

    let events = vec![
        call(cp.clone(), None, 0),
        call(foo.clone(), Some(cp.clone()), 1),
        // Second call to foo with caller=foo pushes a new level:
        // stack becomes [[{foo,2}],[{foo,1}],[{cp,0}]].
        call(foo.clone(), Some(foo.clone()), 2),
        // F-0003 arm: Func0=foo at levels 0&1, CP=cp at level 2.
        call(baz.clone(), Some(cp.clone()), 10),
        return_to(Some(cp.clone()), 15),
        return_to(None, 20),
    ];

    let analysis = FprofAnalysis::compute(&events);

    let cp_t = analysis.mfa(&cp).expect("cp must appear");
    let foo_t = analysis.mfa(&foo).expect("foo must appear");
    let baz_t = analysis.mfa(&baz).expect("baz must appear");

    assert_eq!(cp_t.cnt, 1, "cp cnt");
    assert_eq!(cp_t.own, 6, "cp own");
    assert_eq!(cp_t.acc, 20, "cp acc");

    assert_eq!(foo_t.cnt, 2, "foo cnt");
    assert_eq!(foo_t.own, 9, "foo own");
    assert_eq!(foo_t.acc, 14, "foo acc");

    assert_eq!(baz_t.cnt, 1, "baz cnt");
    assert_eq!(baz_t.own, 5, "baz own");
    assert_eq!(baz_t.acc, 5, "baz acc");
}

#[test]
fn exception_throw_fixture_analysis_runs_without_panic() {
    let path = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/exception-throw/fprof.trace");

    let profile =
        rizer_fprof::open(&path).unwrap_or_else(|e| panic!("opening exception-throw fixture: {e}"));

    // Must not panic; we just verify the aggregation produces something.
    let analysis = FprofAnalysis::compute(profile.events());
    // Some functions must have been called.
    assert!(
        analysis.iter_mfa().count() > 0,
        "at least one MFA should appear in analysis"
    );
}
