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

use rizer_fprof::{FprofAnalysis, FprofEvent, FprofMfa};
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
