//! Tests for `erly_trace::fprof::FprofAnalysis::compute`.
//!
//! Hand-built event timelines and committed fixtures exercise the
//! per-MFA CNT / ACC / OWN aggregation and its typed
//! `FprofAnalysisError` paths.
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

use erly_etf::Term;
use erly_symbols::{Atom, Mfa, Pid};
use erly_trace::events::Timestamp;
use erly_trace::fprof::{FprofAnalysis, FprofEvent, FprofMfaArgs};
use proptest::prelude::*;

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

fn pid() -> Pid {
    Pid::new(Atom::known("nonode@nohost"), 1, 0, 1)
}

fn pid2() -> Pid {
    Pid::new(Atom::known("nonode@nohost"), 2, 0, 1)
}

fn mfa(m: &str, f: &str, a: u32) -> Mfa {
    Mfa {
        module: Atom::known(m),
        function: Atom::known(f),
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

fn call(callee: Mfa, caller: Option<Mfa>, t: u32) -> FprofEvent {
    FprofEvent::Call {
        pid: pid(),
        callee,
        caller,
        timestamp: ts(t),
    }
}

fn return_to(target: Option<Mfa>, t: u32) -> FprofEvent {
    FprofEvent::ReturnTo {
        pid: pid(),
        target,
        timestamp: ts(t),
    }
}

fn call_pid(pid: Pid, callee: Mfa, caller: Option<Mfa>, t: u32) -> FprofEvent {
    FprofEvent::Call {
        pid,
        callee,
        caller,
        timestamp: ts(t),
    }
}

fn return_to_pid(pid: Pid, target: Option<Mfa>, t: u32) -> FprofEvent {
    FprofEvent::ReturnTo {
        pid,
        target,
        timestamp: ts(t),
    }
}

fn in_event(pid: Pid, mfa: Option<Mfa>, t: u32) -> FprofEvent {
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

    let analysis = FprofAnalysis::compute(&events)
        .expect("well-formed trace events must not produce inconsistent state");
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

    let analysis = FprofAnalysis::compute(&events)
        .expect("well-formed trace events must not produce inconsistent state");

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

    let analysis = FprofAnalysis::compute(&events)
        .expect("well-formed trace events must not produce inconsistent state");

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

    let analysis = FprofAnalysis::compute(&events)
        .expect("well-formed trace events must not produce inconsistent state");
    let timing = analysis.mfa(&foo).expect("foo must appear");
    assert_eq!(timing.cnt, 3, "cnt must be 3");
    assert_eq!(timing.own, 30, "own = 3*10");
    assert_eq!(timing.acc, 30, "acc = 3*10");
}

/// Compute a single `foo/0` call spanning T=0..25 with `before` events
/// inserted before the call and `inside` events inserted while it is
/// active, and assert the extra events leave its timing unchanged.
fn assert_foo_timing_unaffected(before: Vec<FprofEvent>, inside: Vec<FprofEvent>) {
    let callee = mfa("m", "foo", 0);
    let mut events = before;
    events.push(call(callee.clone(), None, 0));
    events.extend(inside);
    events.push(return_to(None, 25));
    let analysis = FprofAnalysis::compute(&events)
        .expect("well-formed trace events must not produce inconsistent state");
    let timing = analysis.mfa(&callee).expect("foo must appear");
    assert_eq!(timing.cnt, 1);
    assert_eq!(timing.own, 25);
    assert_eq!(timing.acc, 25);
    assert_eq!(analysis.iter_mfa().count(), 1, "only foo/0 has a row");
}

#[test]
fn unknown_events_do_not_contribute() {
    use erly_etf::Term;
    let unknown = || FprofEvent::Unknown {
        term: Term::SmallInteger(0),
    };
    assert_foo_timing_unaffected(vec![unknown()], Vec::new());
    assert_foo_timing_unaffected(Vec::new(), vec![unknown()]);
}

#[test]
fn drop_events_do_not_contribute() {
    let drop = || FprofEvent::Drop { dropped: 5 };
    assert_foo_timing_unaffected(vec![drop()], Vec::new());
    assert_foo_timing_unaffected(Vec::new(), vec![drop()]);
}

#[test]
fn empty_trace_yields_empty_analysis() {
    let analysis = FprofAnalysis::compute(&[])
        .expect("well-formed trace events must not produce inconsistent state");
    assert_eq!(
        analysis.iter_mfa().count(),
        0,
        "an empty trace has no MFA rows"
    );
    assert_eq!(
        analysis.iter_pseudo().count(),
        0,
        "an empty trace has no pseudo-function rows"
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

    let analysis = FprofAnalysis::compute(&events)
        .expect("well-formed trace events must not produce inconsistent state");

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
    // Spot-check two CNT values on the committed prime-fold-typical
    // fixture. The constants are copied from the fixture's `analysis`
    // row in `fprof_oracle.toml` (`fprof:analyse` output); the full
    // row is compared in the oracle suite.
    let path = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/fprof/prime-fold-typical/fprof.trace");

    let profile = erly_trace::fprof::open(&path)
        .unwrap_or_else(|e| panic!("opening prime-fold-typical fixture: {e}"));

    let analysis = FprofAnalysis::compute(profile.events())
        .expect("well-formed trace events must not produce inconsistent state");

    // fprof_worker:is_prime/2 was called 2207 times.
    let is_prime2 = Mfa {
        module: Atom::from_utf8(b"fprof_worker").unwrap(),
        function: Atom::from_utf8(b"is_prime").unwrap(),
        arity: 2,
    };
    let t = analysis
        .mfa(&is_prime2)
        .expect("fprof_worker:is_prime/2 must appear");
    assert_eq!(t.cnt, 2207, "fprof_worker:is_prime/2 cnt");

    // fprof_worker:count_if_prime/2 was called 500 times.
    let count_if_prime = Mfa {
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
// The init_cnt=2 first-call uses FirstInTS, not TS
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

    let analysis = FprofAnalysis::compute(&events)
        .expect("well-formed trace events must not produce inconsistent state");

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
// Three-level Func0/Func0/CP pattern for tail-recursive collapse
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
    // Hand-computed final per-MFA totals. They pin this arm's
    // attribution only: the intermediate stack after the three-level
    // collapse is not observable through these totals.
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
        // Tail-recursive arm: Func0=foo at levels 0&1, CP=cp at level 2.
        call(baz.clone(), Some(cp.clone()), 10),
        return_to(Some(cp.clone()), 15),
        return_to(None, 20),
    ];

    let analysis = FprofAnalysis::compute(&events)
        .expect("well-formed trace events must not produce inconsistent state");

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
    // The exception-throw fixture mixes fprof-normal call records (6-element,
    // with {cp, _}) and plain call records (5-element, without {cp, _}) from
    // the erlang:trace_pattern({F, 0}, [{exception_trace}]) match spec.
    //
    // OTP's fprof.erl:2345-2350 throws {incorrect_trace_data} on the plain
    // call records: they are structural errors. Our crate rejects them
    // with FrameShape. We use iter_events() (streaming) to collect the
    // records we can decode, skip exactly those two errors, and fail on
    // any other error or corruption.
    let path = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/fprof/exception-throw/fprof.trace");

    let bytes =
        std::fs::read(&path).unwrap_or_else(|e| panic!("reading exception-throw fixture: {e}"));

    let mut plain_call_errors = Vec::new();
    let events: Vec<erly_trace::fprof::FprofEvent> = erly_trace::fprof::iter_events(&bytes)
        .filter_map(|item| match item {
            erly_trace::fprof::StreamItem::Event(ev) => Some(ev),
            erly_trace::fprof::StreamItem::Error(erly_trace::fprof::FprofError::FrameShape {
                frame_index,
                detail,
            }) if detail.contains("missing {cp, _}") => {
                plain_call_errors.push(frame_index);
                None
            }
            other => panic!("unexpected stream item in exception-throw fixture: {other:?}"),
        })
        .collect();
    assert_eq!(
        plain_call_errors,
        [38, 42],
        "expected one FrameShape error per plain call record (zero-based frames 38 and 42)"
    );

    // Must not panic; we just verify the aggregation produces something.
    let analysis = FprofAnalysis::compute(&events)
        .expect("well-formed trace events must not produce inconsistent state");
    // Some functions must have been called.
    assert!(
        analysis.iter_mfa().count() > 0,
        "at least one MFA should appear in analysis"
    );

    // Both exception_from events must be present (they are the reason this
    // fixture exists).
    let exception_from_count = events
        .iter()
        .filter(|ev| matches!(ev, erly_trace::fprof::FprofEvent::ExceptionFrom { .. }))
        .count();
    assert_eq!(
        exception_from_count, 2,
        "expected both ExceptionFrom events in the exception-throw fixture"
    );
}

// ---------------------------------------------------------------------------
// Multi-level catch-all with defined CP after the init budget is spent
// (fprof.erl:2688-2696).
// ---------------------------------------------------------------------------

#[test]
fn trace_call_multilevel_catchall_with_unknown_cp_pins_catchall_outcome() {
    // Reproduce the [_ | _] multi-level catch-all (fprof.erl:2676-2696)
    // branch with CP defined and CP not in the stack at all: OTP calls
    // init_log twice in this branch (once for CP at line 2689, once for
    // Func at line 2691), so trace_call decrements init_cnt a second
    // time inline (analysis.rs, the `proc_init_cnt` arm inside the
    // catch-all).
    //
    // That second decrement is counter-neutral in every reachable
    // sequence: init_log runs once per call (fprof.erl:3004-3005), a
    // spawned process starts with init_cnt=2, and building a multi-level
    // stack takes at least two calls, so by the time the catch-all
    // arm can run, the budget is already at 0 and the guard `*n > 0`
    // makes the second decrement (and any hypothetical omission of it)
    // unobservable. This test therefore pins the arm's observable stack
    // outcome instead: the unknown CP is introduced via a shove on the
    // current level, the callee is pushed as a new top level, and the
    // spawned-first-call arm (init_cnt==1, single level matching the
    // callee) must NOT fire.
    //
    // Setup:
    //   Spawned(p2) -> init_cnt=2 for p2.
    //   In(p2, w, T=5) -> stack=[[{w,5}]], init_cnt still 2.
    //   Call(p2, w, None, T=10) -> general decrement 2->1; spawned
    //     first-call arm fires, stack=[[{w,5}]].
    //   Call(p2, foo, cp=ext, T=20) -> general decrement 1->0;
    //     single-level catch-all (fprof.erl:2665-2675) inserts ext as
    //     the second level, then shoves foo.
    //   Call(p2, w, cp=baz, T=30) -> general decrement no-op;
    //     multi-level catch-all with unknown CP: shove baz onto level 0,
    //     push w as a new top level (this branch carries the inert
    //     second decrement).

    let w = mfa("worker", "w", 0);
    let foo = mfa("m", "foo", 0);
    let ext = mfa("m", "ext", 0);
    let baz = mfa("m", "baz", 0);
    let p2 = pid2();

    let events = vec![
        // Spawned -> init_cnt=2 for p2.
        FprofEvent::Spawned {
            pid: p2.clone(),
            parent: pid(),
            init: FprofMfaArgs::Arity(w.clone()),
            timestamp: ts(0),
        },
        // First In: stack=[[{w,5}]], init_cnt still 2.
        in_event(p2.clone(), Some(w.clone()), 5),
        // First Call(w, None): init_cnt=2 arm fires, decrements to 1.
        // Stack=[[{w,5}]].
        call_pid(p2.clone(), w.clone(), None, 10),
        // Call(foo, cp=ext): single-level catch-all (ext not at front,
        // insert ext as second level, shove foo). Decrements init_cnt 1->0.
        call_pid(p2.clone(), foo.clone(), Some(ext.clone()), 20),
        // Now: stack=[[{foo,20},{w,5}],[{ext,5}]], init_cnt=0.
        // Call(w, cp=baz) where baz is not in the stack: multi-level
        // catch-all, CP not in stack -> shove baz, push w. The inline
        // second decrement fires here with init_cnt=0 (no change).
        call_pid(p2.clone(), w.clone(), Some(baz.clone()), 30),
        return_to_pid(p2.clone(), Some(foo.clone()), 40),
        return_to_pid(p2.clone(), None, 50),
    ];

    let analysis = FprofAnalysis::compute(&events)
        .expect("well-formed trace events must not produce inconsistent state");

    // Exact call counts pin the branch routing: w was pushed twice
    // (spawned arm + catch-all push), foo once (catch-all shove), baz
    // once (the unknown-CP introduction). Had the spawned arm wrongly
    // fired again on the last call, the stack would have been rebuilt
    // from the FirstInTS entry and the subsequent unwind attribution
    // below would drift from these pinned values.
    assert_eq!(analysis.mfa(&w).expect("w in analysis").cnt, 2);
    assert_eq!(analysis.mfa(&foo).expect("foo in analysis").cnt, 1);
    assert_eq!(analysis.mfa(&baz).expect("baz in analysis").cnt, 1);
    // ext is introduced without a call event, so it never earns a cnt.
    if let Some(ext_t) = analysis.mfa(&ext) {
        assert_eq!(ext_t.cnt, 0, "introduced CP carries no call count");
    }
}

// ---------------------------------------------------------------------------
// Double-suspend stack pattern pops only the outer suspend.
// (fprof.erl:2932-2934)
// ---------------------------------------------------------------------------

#[test]
fn trace_in_double_suspend_pops_only_outer_level() {
    // Reproduce fprof.erl:2932-2934:
    //   [[{suspend,_}] | [[{suspend,_}] | _]=NewStack] -> put(Pid, NewStack)
    //
    // When Out is called twice in a row (nested suspends), the stack has:
    //   [[Suspend,T2],[Suspend,T1],[w:r,T0]]  (two suspend levels)
    // A subsequent In should pop ONLY the outer suspend, leaving:
    //   [[Suspend,T1],[w:r,T0]]  (inner suspend remains)
    //
    // trace_in must pop only the outer suspend level; popping both
    // suspend levels (trace_return_to on the whole stack) would leave
    // the inner suspend unaccounted for.
    //
    // The timeline is Out, Out, In, In, then a return: the first In
    // leaves the inner suspend in place and the second In pops it. The
    // timing assertions below check that the acc/own split matches that
    // single-level pop rather than a double pop at the first In.

    let w = mfa("m", "w", 0);

    let events = vec![
        // Call w/0 (entry).
        call(w.clone(), None, 0),
        // Out: push suspend. Stack=[[Suspend,T=10],[w,0]].
        FprofEvent::Out {
            pid: pid(),
            mfa: Some(w.clone()),
            timestamp: ts(10),
        },
        // Out again: push another suspend. Stack=[[Suspend,T=20],[Suspend,T=10],[w,0]].
        FprofEvent::Out {
            pid: pid(),
            mfa: Some(w.clone()),
            timestamp: ts(20),
        },
        // In: double-suspend case. OTP pops only outer; stack=[[Suspend,T=10],[w,0]].
        FprofEvent::In {
            pid: pid(),
            mfa: Some(w.clone()),
            timestamp: ts(30),
        },
        // In again: single-suspend case. Pop it; stack=[[w,0]].
        FprofEvent::In {
            pid: pid(),
            mfa: Some(w.clone()),
            timestamp: ts(40),
        },
        // Return to nothing.
        return_to(None, 50),
    ];

    let analysis = FprofAnalysis::compute(&events)
        .expect("well-formed trace events must not produce inconsistent state");

    let w_t = analysis.mfa(&w).expect("m:w/0 must appear in analysis");
    // cnt=1 (one Call event).
    assert_eq!(w_t.cnt, 1, "m:w/0 cnt");
    // acc: w/0 is on stack from T=0 to T=50, ACC=50.
    assert_eq!(w_t.acc, 50, "m:w/0 acc (T=0 to T=50)");
    // own: w/0 is active from T=0 to T=10 (before first Out) and from
    // T=40 to T=50 (after second In pops the last suspend) = 10+10 = 20.
    // OWN for suspend = 0.
    assert_eq!(w_t.own, 20, "m:w/0 own (0..10 + 40..50)");
}

// ---------------------------------------------------------------------------
// Regression: process already running at trace-start (first event is `Out`)
// ---------------------------------------------------------------------------

#[test]
fn out_first_seeds_running_function_from_mfa() {
    // A process already executing `foo/0` when fprof tracing started. Its first
    // traced event is `Out` (scheduled out) carrying the running function, then
    // it is scheduled back `In`, then it returns.
    //
    // OTP's `trace_out` seeds the empty stack with `[[{Func,TS}]]` below the
    // suspend marker (fprof.erl:2903-2910), so `foo/0` is tracked. The pre-fix
    // code discarded the `mfa`, pushing suspend onto an empty stack -- `foo/0`
    // never appeared in the analysis at all (the `.expect` below panicked).
    let foo = mfa("m", "foo", 0);
    let events = vec![
        FprofEvent::Out {
            pid: pid(),
            mfa: Some(foo.clone()),
            timestamp: ts(0),
        },
        in_event(pid(), Some(foo.clone()), 10),
        return_to(None, 20),
    ];

    let analysis = FprofAnalysis::compute(&events)
        .expect("well-formed trace events must not produce inconsistent state");
    let foo_t = analysis
        .mfa(&foo)
        .expect("foo/0 was running at trace-start; it must appear in the analysis");

    // No `Call` event for foo/0 (it was already running), so cnt stays 0.
    assert_eq!(foo_t.cnt, 0, "foo/0 cnt (never explicitly called)");
    // foo/0 is on the stack the whole window T=0..T=20 -> acc=20.
    assert_eq!(foo_t.acc, 20, "foo/0 acc (on stack 0..20)");
    // foo/0 is suspended 0..10 (own 0) and active 10..20 (own 10).
    assert_eq!(foo_t.own, 10, "foo/0 own (active 10..20 only)");
}

// ---------------------------------------------------------------------------
// Regression: return_to a target absent from the stack preserves deeper levels
// ---------------------------------------------------------------------------

#[test]
fn return_to_absent_target_preserves_original_stack() {
    // foo/0 calls bar/0, then a `return_to qux/0` arrives whose target is NOT
    // anywhere on the stack (trace started mid-execution / exception unwind).
    //
    // OTP's `trace_return_to_int` prepends the target ON TOP of the original
    // stack (`{undefined,_} -> [[{Func,TS}] | Stack]`, fprof.erl:2795-2796),
    // leaving foo/0 and bar/0 underneath. The pre-fix code replaced the whole
    // stack with `[[qux]]`, so foo/0 and bar/0 were dropped and never received
    // ACC time on the final unwind -- their acc came out 0.
    let foo = mfa("m", "foo", 0);
    let bar = mfa("m", "bar", 0);
    let qux = mfa("m", "qux", 0);
    let events = vec![
        call(foo.clone(), None, 0),
        call(bar.clone(), Some(foo.clone()), 10),
        return_to(Some(qux.clone()), 20), // qux is not on the stack
        return_to(None, 30),
    ];

    let analysis = FprofAnalysis::compute(&events)
        .expect("well-formed trace events must not produce inconsistent state");

    let foo_t = analysis.mfa(&foo).expect("foo/0 must appear");
    let bar_t = analysis.mfa(&bar).expect("bar/0 must appear");

    // foo/0 on stack 0..30, bar/0 on stack 10..30. Both must retain full ACC
    // because the absent-target return_to no longer truncates them.
    assert_eq!(foo_t.acc, 30, "foo/0 acc (on stack 0..30)");
    assert_eq!(bar_t.acc, 20, "bar/0 acc (on stack 10..30)");

    // The introduced target sits on top from 20..30 with no call event,
    // so it earns that time but no call count.
    let qux_t = analysis.mfa(&qux).expect("qux/0 must appear");
    assert_eq!(qux_t.cnt, 0, "qux/0 cnt (introduced, never called)");
    assert_eq!(qux_t.acc, 10, "qux/0 acc (on stack 20..30)");
    assert_eq!(qux_t.own, 10, "qux/0 own (on top 20..30)");
}

// ---------------------------------------------------------------------------
// inconsistent_trace_data guards (OTP fprof.erl throw sites)
// ---------------------------------------------------------------------------

/// Call arrives while pid stack top is `suspend`.
///
/// OTP's `trace_call` at fprof.erl:2628-2630 throws
/// `{inconsistent_trace_data,...}` when
/// `[[{suspend,_}|_]|_]` is the stack on a Call event.
/// We must surface `FprofAnalysisError::InconsistentTrace` instead of
/// silently processing the event through the catch-all arms.
#[test]
fn call_with_suspend_at_stack_top_returns_inconsistent_trace_error() {
    use erly_trace::fprof::FprofAnalysisError;

    let foo = mfa("m", "foo", 0);
    let bar = mfa("m", "bar", 0);

    // Build a suspend-topped stack via an Out event on foo, then send a
    // Call event -- OTP would throw {inconsistent_trace_data} at this point.
    let events = vec![
        call(foo.clone(), None, 0),
        // Out: stack top becomes Suspend.
        FprofEvent::Out {
            pid: pid(),
            mfa: Some(foo.clone()),
            timestamp: ts(10),
        },
        // Call while suspend is at top: OTP throws; we return Err.
        call(bar.clone(), Some(foo.clone()), 20),
    ];

    let result = FprofAnalysis::compute(&events);
    assert!(
        matches!(
            &result,
            Err(FprofAnalysisError::InconsistentTrace {
                pid: p,
                context: "trace_call: stack top is suspend",
                stack_top,
            }) if p == &pid() && stack_top == "suspend"
        ),
        "expected InconsistentTrace(suspend) for Call with suspend at stack top, got: {result:?}"
    );
}

/// GC variant: Call arrives while pid stack top is `garbage_collect`.
///
/// OTP's `trace_call` at fprof.erl:2631-2633 throws
/// `{inconsistent_trace_data,...}` for `[[{garbage_collect,_}|_]|_]`.
#[test]
fn call_with_gc_at_stack_top_returns_inconsistent_trace_error() {
    use erly_trace::fprof::FprofAnalysisError;

    let foo = mfa("m", "foo", 0);
    let bar = mfa("m", "bar", 0);

    // GcStart pushes GarbageCollect onto the stack, then a Call arrives.
    let events = vec![
        call(foo.clone(), None, 0),
        FprofEvent::GcStart {
            pid: pid(),
            kind: erly_trace::fprof::GcKind::Minor,
            info: erly_etf::Term::SmallInteger(0),
            timestamp: ts(10),
        },
        // Call while gc is at top: OTP throws; we return Err.
        call(bar.clone(), Some(foo.clone()), 20),
    ];

    let result = FprofAnalysis::compute(&events);
    assert!(
        matches!(
            &result,
            Err(FprofAnalysisError::InconsistentTrace {
                pid: p,
                context: "trace_call: stack top is garbage_collect",
                stack_top,
            }) if p == &pid() && stack_top == "garbage_collect"
        ),
        "expected InconsistentTrace(garbage_collect) for Call with gc at stack top, \
         got: {result:?}"
    );
}

/// ReturnTo arrives while pid stack top is `suspend`.
///
/// OTP's `trace_return_to` at fprof.erl:2776-2779 throws
/// `{inconsistent_trace_data,...}` for `[[{suspend,_}|_]|_]`.
#[test]
fn return_to_with_suspend_at_stack_top_returns_inconsistent_trace_error() {
    use erly_trace::fprof::FprofAnalysisError;

    let foo = mfa("m", "foo", 0);

    let events = vec![
        call(foo.clone(), None, 0),
        // Out: stack top becomes Suspend.
        FprofEvent::Out {
            pid: pid(),
            mfa: Some(foo.clone()),
            timestamp: ts(10),
        },
        // ReturnTo while suspend is at top: OTP throws; we return Err.
        return_to(None, 20),
    ];

    let result = FprofAnalysis::compute(&events);
    assert!(
        matches!(
            &result,
            Err(FprofAnalysisError::InconsistentTrace {
                pid: p,
                context: "trace_return_to: stack top is suspend",
                stack_top,
            }) if p == &pid() && stack_top == "suspend"
        ),
        "expected InconsistentTrace(suspend) for ReturnTo with suspend at stack top, \
         got: {result:?}"
    );
}

/// GC variant: ReturnTo arrives while pid stack top is `garbage_collect`.
///
/// OTP's `trace_return_to` at fprof.erl:2780-2782 throws for
/// `[[{garbage_collect,_}|_]|_]`.
#[test]
fn return_to_with_gc_at_stack_top_returns_inconsistent_trace_error() {
    use erly_trace::fprof::FprofAnalysisError;

    let foo = mfa("m", "foo", 0);

    let events = vec![
        call(foo.clone(), None, 0),
        FprofEvent::GcStart {
            pid: pid(),
            kind: erly_trace::fprof::GcKind::Minor,
            info: erly_etf::Term::SmallInteger(0),
            timestamp: ts(10),
        },
        // ReturnTo while gc is at top: OTP throws; we return Err.
        return_to(Some(foo.clone()), 20),
    ];

    let result = FprofAnalysis::compute(&events);
    assert!(
        matches!(
            &result,
            Err(FprofAnalysisError::InconsistentTrace {
                pid: p,
                context: "trace_return_to: stack top is garbage_collect",
                stack_top,
            }) if p == &pid() && stack_top == "garbage_collect"
        ),
        "expected InconsistentTrace(garbage_collect) for ReturnTo with gc at stack top, \
         got: {result:?}"
    );
}

/// `In` event arrives while pid stack top is NOT `suspend`.
///
/// OTP's `trace_in` at fprof.erl:2940-2942 throws
/// `{inconsistent_trace_data,...}` for any stack state not matching the
/// `undefined`, `[]`, or suspend-pattern clauses.  A non-empty, non-suspend
/// top means an `In` event arrived without a prior matching `Out`.
#[test]
fn in_event_with_non_suspend_stack_top_returns_inconsistent_trace_error() {
    use erly_trace::fprof::FprofAnalysisError;

    let foo = mfa("m", "foo", 0);

    // foo is on the stack (top is Mfa, not Suspend). An In event arrives
    // without a prior Out -- OTP would throw {inconsistent_trace_data}.
    let events = vec![
        call(foo.clone(), None, 0),
        // In without a preceding Out: top is foo/0 (Mfa), not Suspend.
        FprofEvent::In {
            pid: pid(),
            mfa: Some(foo.clone()),
            timestamp: ts(10),
        },
    ];

    let result = FprofAnalysis::compute(&events);
    assert!(
        matches!(
            &result,
            Err(FprofAnalysisError::InconsistentTrace {
                pid: p,
                context: "trace_in: stack top is not suspend",
                stack_top,
            }) if p == &pid() && stack_top == "mfa"
        ),
        "expected InconsistentTrace(not suspend) for In with non-suspend stack top, \
         got: {result:?}"
    );
}

/// `GcEnd` event arrives while pid stack top is NOT `garbage_collect`.
///
/// OTP's `trace_gc_end` at fprof.erl:2966-2968 throws
/// `{inconsistent_trace_data,...}` for any non-empty stack whose top is not
/// `garbage_collect`.  A GcEnd without a prior GcStart (on a non-empty stack)
/// is the canonical trigger.
#[test]
fn gc_end_with_non_gc_stack_top_returns_inconsistent_trace_error() {
    use erly_trace::fprof::FprofAnalysisError;

    let foo = mfa("m", "foo", 0);

    // foo is on the stack (top is Mfa, not GarbageCollect). A GcEnd event
    // arrives without a prior GcStart -- OTP would throw {inconsistent_trace_data}.
    let events = vec![
        call(foo.clone(), None, 0),
        // GcEnd without a prior GcStart: stack top is foo/0, not gc.
        FprofEvent::GcEnd {
            pid: pid(),
            kind: erly_trace::fprof::GcKind::Minor,
            info: erly_etf::Term::SmallInteger(0),
            timestamp: ts(10),
        },
    ];

    let result = FprofAnalysis::compute(&events);
    assert!(
        matches!(
            &result,
            Err(FprofAnalysisError::InconsistentTrace {
                pid: p,
                context: "trace_gc_end: stack top is not garbage_collect",
                stack_top,
            }) if p == &pid() && stack_top == "mfa"
        ),
        "expected InconsistentTrace(not garbage_collect) for GcEnd with non-gc stack top, \
         got: {result:?}"
    );
}

// ---------------------------------------------------------------------------
// trace_call multi-level catch-all with CP=undefined unwinds ACC rear-to-front.
// (fprof.erl:2676-2696, CP=undefined branch at 2680-2685)
// ---------------------------------------------------------------------------

#[test]
fn trace_call_multilevel_catchall_with_cp_undefined_unwinds_acc() {
    // OTP's catch-all for a multi-level stack with CP=undefined runs
    //   OldStack = trace_return_to_int(Table, Pid, undefined, TS, Stack)
    //   put(Pid, trace_call_push(Table, Pid, Func, TS, OldStack))
    // trace_return_to_int with target=undefined:
    //   1. OWN-charges the current stack top (fprof.erl:2794).
    //   2. Walks the stack rear-to-front via trace_return_to_2, charging
    //      ACC for every frame once (Charged set, fprof.erl:2822-2828).
    //   3. Returns `[]` -- the {[], []} base case in trace_return_to_1 at
    //      fprof.erl:2815 hands back an EMPTY new stack; the entire prior
    //      call stack is discarded.
    // Func is then pushed on the empty stack.
    //
    // The pre-fix path called `call_push` directly, skipping the
    // rear-to-front ACC sweep AND leaving the original frames on the stack.
    // The frames then accumulated ACC at the next ReturnTo / Exit instead,
    // off by exactly (next_unwind_ts - catchall_ts) per frame.
    //
    // Setup: build foo -> bar -> baz as a 3-level stack, then fire
    // Call(qux, cp=None) which hits the multi-level catch-all (cp_in_stack
    // is false, cp is None).  Verify each frame's ACC matches the OTP
    // sweep (delta from frame_ts to catchall_ts), not the larger drift
    // value from waiting until the final unwind at T=40.
    let foo = mfa("m", "foo", 0);
    let bar = mfa("m", "bar", 0);
    let baz = mfa("m", "baz", 0);
    let qux = mfa("m", "qux", 0);
    let events = vec![
        // T=0: empty stack, push foo.
        call(foo.clone(), None, 0),
        // T=10: push bar atop foo.  bar's CP=foo matches stack top: normal push.
        call(bar.clone(), Some(foo.clone()), 10),
        // T=20: push baz atop bar.  baz's CP=bar matches stack top: normal push.
        call(baz.clone(), Some(bar.clone()), 20),
        // T=30: call qux with CP=undefined on the 3-level stack.
        //   Multi-level (>1), CP is None, CP not in stack: catch-all
        //   CP=undefined branch fires.  OTP unwinds ACC for foo/bar/baz
        //   (rear-to-front), discards the stack, then pushes qux.
        call(qux.clone(), None, 30),
        // T=40: return to nowhere.  Unwinds qux only -- foo/bar/baz have
        //   already been charged at T=30 in the OTP-faithful path.
        return_to(None, 40),
    ];

    let analysis = FprofAnalysis::compute(&events)
        .expect("well-formed trace events must not produce inconsistent state");

    let foo_t = analysis.mfa(&foo).expect("foo");
    let bar_t = analysis.mfa(&bar).expect("bar");
    let baz_t = analysis.mfa(&baz).expect("baz");
    let qux_t = analysis.mfa(&qux).expect("qux");

    // CNT: each function called exactly once.
    assert_eq!(foo_t.cnt, 1, "foo cnt");
    assert_eq!(bar_t.cnt, 1, "bar cnt");
    assert_eq!(baz_t.cnt, 1, "baz cnt");
    assert_eq!(qux_t.cnt, 1, "qux cnt");

    // OWN: each frame ran for 10us before the next event displaced it.
    // foo: T=0..10 (10us before bar pushed).
    // bar: T=10..20 (10us before baz pushed).
    // baz: T=20..30 (10us before qux catch-all OWN-charged it).
    // qux: T=30..40 (10us before final return).
    assert_eq!(foo_t.own, 10, "foo own");
    assert_eq!(bar_t.own, 10, "bar own");
    assert_eq!(baz_t.own, 10, "baz own");
    assert_eq!(qux_t.own, 10, "qux own");

    // ACC: per the OTP rear-to-front sweep at T=30, each frame is charged
    // (T=30 - frame_ts) ONCE.  Critically, ACC must NOT pick up the extra
    // 10us between T=30 and T=40 -- that delta is the drift this test pins.
    //   foo: 30 - 0  = 30  (pre-fix: 40 -- off by +10)
    //   bar: 30 - 10 = 20  (pre-fix: 30 -- off by +10)
    //   baz: 30 - 20 = 10  (pre-fix: 20 -- off by +10)
    //   qux: 40 - 30 = 10  (qux is charged at the final ReturnTo, unaffected)
    assert_eq!(foo_t.acc, 30, "foo acc (catch-all unwind at T=30)");
    assert_eq!(bar_t.acc, 20, "bar acc (catch-all unwind at T=30)");
    assert_eq!(baz_t.acc, 10, "baz acc (catch-all unwind at T=30)");
    assert_eq!(qux_t.acc, 10, "qux acc (final ReturnTo unwind at T=40)");
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(512))]

    #[test]
    fn generated_nested_chains_match_independent_timing(
        depth in 1usize..24,
        deltas in prop::collection::vec(1u32..100, 48),
    ) {
        let functions: Vec<Mfa> = (0..depth)
            .map(|index| mfa("generated", &format!("f{index}"), 0))
            .collect();
        let mut events = Vec::with_capacity(depth * 2);
        let mut call_times = Vec::with_capacity(depth);
        let mut return_times = vec![0u32; depth];
        let mut now = 0u32;
        let mut delta_index = 0;

        events.push(call(functions[0].clone(), None, now));
        call_times.push(now);
        for index in 1..depth {
            now += deltas[delta_index];
            delta_index += 1;
            events.push(call(
                functions[index].clone(),
                Some(functions[index - 1].clone()),
                now,
            ));
            call_times.push(now);
        }
        for index in (0..depth).rev() {
            now += deltas[delta_index];
            delta_index += 1;
            return_times[index] = now;
            let target = index.checked_sub(1).map(|parent| functions[parent].clone());
            events.push(return_to(target, now));
        }

        let analysis = FprofAnalysis::compute(&events)
            .expect("generated nested calls and returns are well formed");
        let keys: std::collections::BTreeSet<&Mfa> =
            analysis.iter_mfa().map(|(key, _)| key).collect();
        prop_assert_eq!(keys, functions.iter().collect());
        for index in 0..depth {
            let timing = analysis
                .mfa(&functions[index])
                .expect("every generated function was called");
            let expected_acc = i64::from(return_times[index] - call_times[index]);
            let expected_own = if index + 1 == depth {
                expected_acc
            } else {
                i64::from(call_times[index + 1] - call_times[index])
                    + i64::from(return_times[index] - return_times[index + 1])
            };

            prop_assert_eq!(timing.cnt, 1);
            prop_assert_eq!(timing.acc, expected_acc);
            prop_assert_eq!(timing.own, expected_own);
        }
    }
}

// ---------------------------------------------------------------------------
// Timestamp unit policy: monotonic events advance state but contribute no
// OWN/ACC time (module doc; native monotonic units are not microseconds)
// ---------------------------------------------------------------------------

fn mono(t: i64) -> Timestamp {
    Timestamp::Monotonic(t)
}

#[test]
fn monotonic_timestamps_contribute_no_own_or_acc() {
    let foo = mfa("m", "foo", 0);
    let events = vec![
        FprofEvent::Call {
            pid: pid(),
            callee: foo.clone(),
            caller: None,
            timestamp: mono(0),
        },
        FprofEvent::Call {
            pid: pid(),
            callee: mfa("m", "bar", 0),
            caller: Some(foo.clone()),
            timestamp: mono(1_000_000),
        },
        FprofEvent::ReturnTo {
            pid: pid(),
            target: None,
            timestamp: mono(2_000_000),
        },
    ];
    let analysis = FprofAnalysis::compute(&events)
        .expect("well-formed trace events must not produce inconsistent state");
    let foo_t = analysis.mfa(&foo).expect("foo must appear");
    assert_eq!(foo_t.cnt, 1, "cnt must still advance");
    assert_eq!(foo_t.own, 0, "no OWN from native-unit deltas");
    assert_eq!(foo_t.acc, 0, "no ACC from native-unit deltas");
    let bar = mfa("m", "bar", 0);
    let bar_t = analysis.mfa(&bar).expect("bar must appear");
    assert_eq!(bar_t.own, 0);
    assert_eq!(bar_t.acc, 0);
}

// ---------------------------------------------------------------------------
// Cumulative clock overflow policy: saturate at i64 bounds
// ---------------------------------------------------------------------------

fn now(mega: u32, micro: u32) -> Timestamp {
    Timestamp::NowStyle {
        mega_seconds: mega,
        seconds: 0,
        micro_seconds: micro,
    }
}

#[test]
fn cumulative_own_saturates_instead_of_overflowing() {
    // One interval whose delta saturates delta_to at i64::MAX (the full
    // u32 component range exceeds i64 microseconds), then a further
    // positive charge on the same clock: the aggregate must saturate,
    // not panic (overflow checks are on in the test profile) or wrap.
    let foo = mfa("m", "foo", 0);
    let bar = mfa("m", "bar", 0);
    let far = Timestamp::NowStyle {
        mega_seconds: u32::MAX,
        seconds: u32::MAX,
        micro_seconds: 999_999,
    };
    let events = vec![
        FprofEvent::Call {
            pid: pid(),
            callee: foo.clone(),
            caller: None,
            timestamp: now(0, 0),
        },
        // own(foo) = i64::MAX after the saturating delta.
        FprofEvent::ReturnTo {
            pid: pid(),
            target: None,
            timestamp: far,
        },
        // Re-enter foo and displace it again: one more positive charge
        // lands on the already-maximal clock.
        FprofEvent::Call {
            pid: pid(),
            callee: foo.clone(),
            caller: None,
            timestamp: now(1, 0),
        },
        FprofEvent::Call {
            pid: pid(),
            callee: bar.clone(),
            caller: Some(foo.clone()),
            timestamp: now(1, 1),
        },
    ];
    let analysis = FprofAnalysis::compute(&events)
        .expect("well-formed trace events must not produce inconsistent state");
    assert_eq!(analysis.mfa(&foo).expect("foo").own, i64::MAX);
    assert_eq!(
        analysis.mfa(&bar).expect("bar").own,
        0,
        "running at trace end"
    );
}

// ---------------------------------------------------------------------------
// Spawned: seed the child's initial MFA stack and counted suspend level
// (fprof.erl trace_spawn/5 at lib/tools/src/fprof.erl:2864-2879)
// ---------------------------------------------------------------------------

fn spawned(pid: Pid, init: Mfa, t: u32) -> FprofEvent {
    FprofEvent::Spawned {
        pid,
        parent: pid2(),
        init: FprofMfaArgs::Arity(init),
        timestamp: ts(t),
    }
}

fn in_ev(pid: Pid, mfa: Option<Mfa>, t: u32) -> FprofEvent {
    FprofEvent::In {
        pid,
        mfa,
        timestamp: ts(t),
    }
}

#[test]
fn spawned_seeds_initial_stack_and_first_in_charges_the_interval() {
    // OTP trace_spawn puts [[{init, TS}]] and pushes a counted suspend
    // level; the child's first scheduling-in then unwinds from suspension
    // and charges the elapsed interval as ACC to the init function.
    let child = Pid::new(Atom::known("nonode@nohost"), 9, 0, 1);
    let init = mfa("m", "worker", 0);
    let events = vec![
        spawned(child.clone(), init.clone(), 100),
        in_ev(child.clone(), Some(init.clone()), 150),
        FprofEvent::Call {
            pid: child.clone(),
            callee: init.clone(),
            caller: None,
            timestamp: ts(200),
        },
        FprofEvent::Exit {
            pid: child,
            reason: Term::Atom(Atom::known("normal")),
            timestamp: ts(300),
        },
    ];
    let analysis = FprofAnalysis::compute(&events)
        .expect("well-formed trace events must not produce inconsistent state");
    let init_t = analysis.mfa(&init).expect("init must appear");
    assert_eq!(init_t.cnt, 1, "the first call counts the callee once");
    // The first call re-pushes with FirstInTS (150), so the entry keeps
    // its scheduling-in timestamp and own runs 150 -> 300.
    assert_eq!(init_t.own, 150);
    assert_eq!(init_t.acc, 200, "(0->150) + (150->300)");
    let suspend = analysis.pseudo("suspend").expect("suspend must appear");
    assert_eq!(suspend.cnt, 1, "trace_spawn pushes a counted suspend level");
}

#[test]
fn second_spawn_notification_for_tracked_pid_is_ignored() {
    // fprof.erl trace_spawn: "we do not know the order so we just ignore
    // the second event that comes". A duplicate notification must not
    // double-count the suspend level.
    let child = Pid::new(Atom::known("nonode@nohost"), 9, 0, 1);
    let init = mfa("m", "worker", 0);
    let events = vec![
        spawned(child.clone(), init.clone(), 100),
        spawned(child.clone(), init.clone(), 101),
        in_ev(child.clone(), Some(init.clone()), 150),
        FprofEvent::Call {
            pid: child.clone(),
            callee: init.clone(),
            caller: None,
            timestamp: ts(200),
        },
        FprofEvent::Exit {
            pid: child,
            reason: Term::Atom(Atom::known("normal")),
            timestamp: ts(300),
        },
    ];
    let analysis = FprofAnalysis::compute(&events)
        .expect("well-formed trace events must not produce inconsistent state");
    let suspend = analysis.pseudo("suspend").expect("suspend must appear");
    assert_eq!(suspend.cnt, 1, "the second notification is ignored");
    let init_t = analysis.mfa(&init).expect("init must appear");
    assert_eq!(
        init_t.acc, 200,
        "interval charged once, from the first spawn"
    );
}

// ---------------------------------------------------------------------------
// trace_call multi-level residual: a defined CP is introduced into the
// current level and the callee is always pushed
// (fprof.erl:2676-2696, `[_ | _]` arm)
// ---------------------------------------------------------------------------

#[test]
fn residual_multilevel_call_introduces_cp_and_pushes_callee() {
    // Setup: a three-level stack whose front is `b`, second `a`, and CP =
    // `deep` present only on the third level. None of the specific
    // patterns match (CP is not at the front or second level, and the
    // Func0/Func0/CP triple does not apply), so the `[_ | _]` residual
    // arm fires: OTP shoves CP into the current level and THEN pushes
    // the callee as a new top level.
    let b = mfa("m", "b", 0);
    let a = mfa("m", "a", 0);
    let deep = mfa("m", "deep", 0);
    let callee = mfa("m", "callee", 0);
    let events = vec![
        FprofEvent::Call {
            pid: pid(),
            callee: deep.clone(),
            caller: None,
            timestamp: ts(0),
        },
        FprofEvent::Call {
            pid: pid(),
            callee: a.clone(),
            caller: Some(deep.clone()),
            timestamp: ts(10),
        },
        FprofEvent::Call {
            pid: pid(),
            callee: b.clone(),
            caller: Some(a.clone()),
            timestamp: ts(20),
        },
        // CP = deep sits on the third level only: residual arm.
        FprofEvent::Call {
            pid: pid(),
            callee: callee.clone(),
            caller: Some(deep.clone()),
            timestamp: ts(30),
        },
    ];
    let analysis = FprofAnalysis::compute(&events)
        .expect("well-formed trace events must not produce inconsistent state");
    // OTP introduces CP into the current level (trace_call_shove charges
    // CNT for it) and then pushes the callee as a new top level
    // (trace_call_push charges CNT for it).
    let callee_t = analysis.mfa(&callee).expect("callee must appear");
    assert_eq!(callee_t.cnt, 1, "callee pushed with CNT");
    let deep_t = analysis.mfa(&deep).expect("deep must appear");
    assert_eq!(
        deep_t.cnt, 2,
        "CP introduced into the current level with CNT"
    );
    // `b` was displaced by the callee level, so it charged OWN up to T=30.
    let b_t = analysis.mfa(&b).expect("b must appear");
    assert_eq!(b_t.own, 10, "b own from ts(20) to ts(30)");
}

// ---------------------------------------------------------------------------
// exception_from heuristic: an exception naming a function that is not on
// the stack must not clear the stack
// ---------------------------------------------------------------------------

#[test]
fn exception_from_unknown_frame_leaves_stack_intact() {
    let foo = mfa("m", "foo", 0);
    let ghost = mfa("m", "ghost", 0);
    let events = vec![
        FprofEvent::Call {
            pid: pid(),
            callee: foo.clone(),
            caller: None,
            timestamp: ts(0),
        },
        FprofEvent::ExceptionFrom {
            pid: pid(),
            mfa: ghost,
            class: erly_trace::events::ExceptionClass::Throw,
            value: Term::Atom(Atom::known("stop")),
            timestamp: ts(10),
        },
        // foo keeps running: the next event must charge the full interval.
        FprofEvent::ReturnTo {
            pid: pid(),
            target: None,
            timestamp: ts(50),
        },
    ];
    let analysis = FprofAnalysis::compute(&events)
        .expect("well-formed trace events must not produce inconsistent state");
    let foo_t = analysis.mfa(&foo).expect("foo must appear");
    assert_eq!(foo_t.cnt, 1);
    assert_eq!(
        foo_t.own, 50,
        "the stack was not cleared by the ghost exception"
    );
    assert_eq!(foo_t.acc, 50);
}

// ---------------------------------------------------------------------------
// Re-spawn after exit re-seeds spawn initialization
// ---------------------------------------------------------------------------

#[test]
fn respawn_after_exit_reseeds_spawn_initialization() {
    // After an exit retires the pid's stack and spawn-initialization
    // counter, a NEW spawn notification for the same pid re-seeds both
    // (init_cnt back to 2 and a fresh counted suspend level), so the
    // spawned-first-call arm fires again for the second lifetime exactly
    // as it did for the first.
    let child = Pid::new(Atom::known("nonode@nohost"), 9, 0, 1);
    let init = mfa("m", "worker", 0);
    let events = vec![
        spawned(child.clone(), init.clone(), 0),
        in_ev(child.clone(), Some(init.clone()), 10),
        FprofEvent::Call {
            pid: child.clone(),
            callee: init.clone(),
            caller: None,
            timestamp: ts(20),
        },
        FprofEvent::Exit {
            pid: child.clone(),
            reason: Term::Atom(Atom::known("normal")),
            timestamp: ts(30),
        },
        spawned(child.clone(), init.clone(), 40),
        in_ev(child.clone(), Some(init.clone()), 50),
        FprofEvent::Call {
            pid: child.clone(),
            callee: init.clone(),
            caller: None,
            timestamp: ts(60),
        },
        FprofEvent::Exit {
            pid: child,
            reason: Term::Atom(Atom::known("normal")),
            timestamp: ts(70),
        },
    ];
    let analysis = FprofAnalysis::compute(&events)
        .expect("well-formed trace events must not produce inconsistent state");
    let init_t = analysis.mfa(&init).expect("init must appear");
    assert_eq!(init_t.cnt, 2);
    // Per lifetime: ACC (0->10)=10 + (10->30)=20 + (40->50)=10 + (50->70)=20.
    assert_eq!(init_t.acc, 60);
    assert_eq!(init_t.own, 40);
    let suspend = analysis.pseudo("suspend").expect("suspend must appear");
    assert_eq!(suspend.cnt, 2, "one counted suspend push per spawn");
}

// ---------------------------------------------------------------------------
// Differential oracle: the spawn fixture aggregate must match what OTP's
// own fprof analyzer reports for the same bytes
// ---------------------------------------------------------------------------

#[test]
fn spawn_fixture_aggregate_matches_otp_fprof_analyse() {
    // Oracle produced with pinned OTP 29.1.2:
    //   ok = fprof:profile([{file, "spawn-events/fprof.trace"}]),
    //   ok = fprof:analyse([{dest, Out}, {totals, true}, {callers, true},
    //                       no_details]).
    // Its totals row is `[{totals, 109, 0.244, 0.201}]` (CNT, trace span
    // in ms, OWN in ms; the docs define totals ACC as the span from first
    // to last timestamp), and the suspend row is
    // `{ suspend, 8, 0.475, 0.000}`. Before the spawn seeding fix the
    // suspend count missed one counted push per spawned child.
    let path = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/fprof/spawn-events/fprof.trace");
    let bytes = std::fs::read(&path).expect("reading spawn fixture");
    let events = erly_trace::fprof::parse(&bytes).expect("decoding spawn fixture");

    // Trace span (totals ACC): first to last event timestamp.
    let span_us = span_microseconds(&events);
    assert_eq!(span_us, 244, "totals ACC: 0.244 ms");

    let analysis = FprofAnalysis::compute(&events)
        .expect("well-formed trace events must not produce inconsistent state");

    let suspend = analysis.pseudo("suspend").expect("suspend must appear");
    assert_eq!(
        suspend.cnt, 8,
        "suspend CNT: one counted push per spawn and out"
    );
    assert_eq!(suspend.acc, 475, "suspend ACC: 0.475 ms");
    assert_eq!(suspend.own, 0, "suspend OWN: 0.000 ms");

    let mut mfa_cnt = 0u64;
    let mut own_us = 0i64;
    for (_, timing) in analysis.iter_mfa() {
        mfa_cnt += timing.cnt;
        own_us += timing.own;
    }
    assert_eq!(
        mfa_cnt, 101,
        "totals CNT 109 = 101 function calls + 8 suspend"
    );
    assert_eq!(own_us, 201, "totals OWN: 0.201 ms");
}

fn span_microseconds(events: &[FprofEvent]) -> i64 {
    fn ts_of(e: &FprofEvent) -> Option<&Timestamp> {
        match e {
            FprofEvent::Call { timestamp, .. }
            | FprofEvent::ReturnTo { timestamp, .. }
            | FprofEvent::In { timestamp, .. }
            | FprofEvent::Out { timestamp, .. }
            | FprofEvent::GcStart { timestamp, .. }
            | FprofEvent::GcEnd { timestamp, .. }
            | FprofEvent::ExceptionFrom { timestamp, .. }
            | FprofEvent::Exit { timestamp, .. }
            | FprofEvent::Spawned { timestamp, .. } => Some(timestamp),
            FprofEvent::Drop { .. } | FprofEvent::Unknown { .. } => None,
        }
    }
    let first = events.iter().find_map(ts_of);
    let last = events.iter().rev().find_map(ts_of);
    match (first, last) {
        (Some(a), Some(b)) => a.delta_to(b).unwrap_or(0).max(0),
        _ => 0,
    }
}

#[test]
fn unknown_first_in_charges_the_scheduling_interval() {
    // A process first seen as an `In` with an unknown running function
    // (zero payload) seeds the undefined frame at the event timestamp
    // (fprof.erl trace_handler maps `0` to `undefined`; trace_in seeds
    // `[{undefined, TS}]`). The exit then charges the elapsed interval
    // as that frame's OWN; without the seed the interval is lost.
    let events = vec![
        in_ev(pid(), None, 0),
        FprofEvent::Exit {
            pid: pid(),
            reason: Term::Atom(Atom::known("normal")),
            timestamp: ts(10),
        },
    ];
    let analysis = FprofAnalysis::compute(&events)
        .expect("well-formed trace events must not produce inconsistent state");
    let undefined = analysis
        .pseudo("undefined")
        .expect("the undefined frame must appear");
    assert_eq!(undefined.own, 10, "0 -> 10 charged to the seeded frame");
}

#[test]
fn open_stack_finalizes_at_trailing_spawned_timestamp() {
    // Process P1 enters foo/0 at T=10 and never returns; a later Spawned event
    // at T=60 advances the global trace-end timestamp so P1's open stack closes
    // at T=60 (50us), matching fprof:trace_handler/4 returning TS on spawn/spawned.
    // Stock fprof's trace_spawn destructures the spawned MFArgs as
    // `{M, F, Args}` and calls `length(Args)` (fprof.erl:2872), so the probe
    // carries a real argument list rather than an integer arity.
    let foo = mfa("m", "foo", 0);
    let events = vec![
        call_pid(pid(), foo.clone(), None, 10),
        FprofEvent::Spawned {
            pid: pid2(),
            parent: pid(),
            init: FprofMfaArgs::Args {
                module: Atom::known("m"),
                function: Atom::known("worker"),
                args: vec![Term::Atom(Atom::known("arg"))],
            },
            timestamp: ts(60),
        },
    ];
    let analysis = FprofAnalysis::compute(&events).expect("compute must succeed");
    let timing = analysis.mfa(&foo).expect("foo/0 must appear");
    assert_eq!(timing.own, 50, "open foo/0 must close at T=60");
    assert_eq!(timing.acc, 50, "open foo/0 acc must close at T=60");
}

/// A `trace_ts` timestamp payload in OTP's now-style tuple shape.
fn now_ts(us: i32) -> Term {
    Term::Tuple(vec![
        Term::SmallInteger(0),
        Term::SmallInteger(0),
        Term::Integer(us),
    ])
}

#[test]
fn open_stack_finalizes_at_trailing_link_timestamp() {
    // `link` is one of the recognized trace_ts metadata tags whose
    // timestamp fprof:trace_handler/4 returns, advancing the global
    // trace-end time; the open foo/0 stack closes at the link event.
    let foo = mfa("m", "foo", 0);
    let link_term = Term::Tuple(vec![
        Term::Atom(Atom::known("trace_ts")),
        Term::Pid(pid()),
        Term::Atom(Atom::known("link")),
        Term::Pid(pid2()),
        now_ts(75),
    ]);
    let events = vec![
        call_pid(pid(), foo.clone(), None, 20),
        FprofEvent::Unknown { term: link_term },
    ];
    let analysis = FprofAnalysis::compute(&events).expect("compute must succeed");
    let timing = analysis.mfa(&foo).expect("foo/0 must appear");
    assert_eq!(timing.own, 55, "open foo/0 must close at T=75 (75-20=55us)");
    assert_eq!(timing.acc, 55, "open foo/0 acc must close at T=75");
}

#[test]
fn monotonic_metadata_does_not_collapse_nowstyle_trace_end() {
    // A trailing recognized metadata event under a different timestamp
    // flag must not overwrite the global NowStyle trace-end clock: with
    // a `Monotonic` last_ts, `timed_delta_us` pairs no interval and
    // every open stack's OWN charge collapses to 0. The open foo/0
    // interval must close at the last NowStyle timestamp instead.
    let foo = mfa("m", "foo", 0);
    let link_term = Term::Tuple(vec![
        Term::Atom(Atom::known("trace_ts")),
        Term::Pid(pid2()),
        Term::Atom(Atom::known("link")),
        Term::Pid(pid()),
        // A bare integer parses as `Timestamp::Monotonic` (the
        // `monotonic_timestamp` trace flag shape).
        Term::Integer(999_999),
    ]);
    let events = vec![
        call_pid(pid(), foo.clone(), None, 10),
        call_pid(pid2(), mfa("m", "bar", 0), None, 30),
        FprofEvent::Unknown { term: link_term },
    ];
    let analysis = FprofAnalysis::compute(&events).expect("compute must succeed");
    let timing = analysis.mfa(&foo).expect("foo/0 must appear");
    assert_eq!(
        timing.own, 20,
        "open foo/0 must close at the last NowStyle T=30 (30-10=20us)"
    );
}

#[test]
fn open_stack_finalizes_at_trailing_send_timestamp() {
    // `send` is one of the recognized trace_ts metadata tags whose
    // timestamp fprof:trace_handler/4 returns, advancing the global
    // trace-end time; the open foo/0 stack closes at the send event.
    // Witnessed on its own trace so a regression in either tag's match
    // fails its own test.
    let foo = mfa("m", "foo", 0);
    let send_term = Term::Tuple(vec![
        Term::Atom(Atom::known("trace_ts")),
        Term::Pid(pid()),
        Term::Atom(Atom::known("send")),
        Term::Pid(pid2()),
        Term::Atom(Atom::known("ping")),
        now_ts(95),
    ]);
    let events = vec![
        call_pid(pid(), foo.clone(), None, 20),
        FprofEvent::Unknown { term: send_term },
    ];
    let analysis = FprofAnalysis::compute(&events).expect("compute must succeed");
    let timing = analysis.mfa(&foo).expect("foo/0 must appear");
    assert_eq!(timing.own, 75, "open foo/0 must close at T=95 (95-20=75us)");
    assert_eq!(timing.acc, 75, "open foo/0 acc must close at T=95");
}

#[test]
fn unrecognized_metadata_tag_does_not_finalize_open_stacks() {
    let foo = mfa("m", "foo", 0);
    let bar = mfa("m", "bar", 0);
    // Unrecognized trace_ts tags do not advance the end timestamp.
    let unknown_tag = Term::Tuple(vec![
        Term::Atom(Atom::known("trace_ts")),
        Term::Pid(pid()),
        Term::Atom(Atom::known("future_unknown_tag")),
        Term::SmallInteger(1),
        now_ts(500),
    ]);
    let events = vec![
        call_pid(pid(), foo.clone(), None, 20),
        call_pid(pid(), bar.clone(), Some(foo.clone()), 40),
        FprofEvent::Unknown { term: unknown_tag },
    ];
    let analysis = FprofAnalysis::compute(&events).expect("compute must succeed");
    let bar_t = analysis.mfa(&bar).expect("bar/0 must appear");
    assert_eq!(
        bar_t.own, 0,
        "unrecognized trace_ts tag must not advance global end timestamp"
    );
}
