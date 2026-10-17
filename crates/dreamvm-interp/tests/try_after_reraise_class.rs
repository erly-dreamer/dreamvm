//! The 2-arg `raise` instruction OTP emits at a `try ... after ... end`
//! handler (`{bif,raise,...,[Trace,Value],_}`, opcode `i_raise`) must
//! RE-RAISE THE IN-FLIGHT EXCEPTION'S CLASS, not whatever sits in X[0].
//!
//! When the `after` block does real work (a `send`, not a trivial `ok`), the
//! compiler reuses X[0] as a scratch register for the `after` body, clobbering
//! the class atom `try_case` parked there. OTP's `i_raise` recovers the class
//! from the in-flight exception via `erts_sanitize_freason`
//! (`beam_common.c:1089`), NOT from X[0]. A VM that reads the clobbered X[0]
//! mis-classifies an `exit`/`throw` re-raise as `error` -- which is exactly the
//! corruption that turned `gen_server`'s `{stop, normal, Reply, State}` exit
//! into a spurious `{normal, Stacktrace}` crash report + linked-caller kill.
//!
//! This test fails against the pre-fix interpreter: `exit_normal/0` would
//! return `{error, {normal, _}}` (or similar) instead of `{exit, normal}`.
//!
//! OTP 29.0.5 oracle (verified live, `erlc` + `escript`):
//!   exit_normal/0  -> {exit, normal}
//!   exit_reason/0  -> {exit, my_reason}
//!   throw_reason/0 -> {throw, my_thrown}
//!   error_reason/0 -> {error, my_error}

#[path = "support/portable_terms.rs"]
mod portable_terms;
use portable_terms::*;

use dreamvm_test_harness::Harness;
use erly_etf::Term;

const FIXTURE: &str = "try_after_reraise_class";

fn run(function: &str) -> Term {
    run_with_args(function, &[])
}

fn run_with_args(function: &str, args: &[Term]) -> Term {
    let mut harness = Harness::new();
    harness
        .load_fixture(FIXTURE)
        .expect("try_after_reraise_class fixture must load");
    harness
        .run_scheduled_etf(FIXTURE, function, args)
        .result
        .map(portable)
        .unwrap_or_else(|e| panic!("{function}() raised: {e}"))
}

fn atom(name: &str) -> Term {
    Term::Atom(erly_symbols::Atom::from_utf8(name.as_bytes()).unwrap())
}

fn class_reason(class: &str, reason: Term) -> Term {
    Term::Tuple(vec![atom(class), reason])
}

/// `exit:normal` re-raised through a `try ... after Side end` keeps class
/// `exit` -- the regression that broke `gen_server` `{stop, normal, ...}`.
#[test]
fn exit_normal_keeps_exit_class_through_after_block() {
    assert_eq!(
        run("exit_normal"),
        class_reason("exit", atom("normal")),
        "exit:normal re-raised after a side-effecting `after` block must stay \
         class `exit` (OTP i_raise recovers class from the in-flight \
         exception, not the clobbered X[0])"
    );
}

/// A non-normal `exit` reason is likewise preserved as class `exit`.
#[test]
fn exit_reason_keeps_exit_class_through_after_block() {
    assert_eq!(
        run("exit_reason"),
        class_reason("exit", atom("my_reason")),
        "exit:my_reason must re-raise as class exit, not error"
    );
}

/// `throw` re-raised through the same handler keeps class `throw`.
#[test]
fn throw_keeps_throw_class_through_after_block() {
    assert_eq!(
        run("throw_reason"),
        class_reason("throw", atom("my_thrown")),
        "throw:my_thrown must re-raise as class throw, not error"
    );
}

/// `error` is the control: it must stay class `error` (the pre-fix code
/// already got this right, since the fallback was always `error`).
#[test]
fn error_keeps_error_class_through_after_block() {
    assert_eq!(
        run("error_reason"),
        class_reason("error", atom("my_error")),
        "error:my_error must re-raise as class error"
    );
}

/// The real compiled try around each recursive child retains every outer catch
/// while the child runs, then returns normally through the nested continuations.
/// The one-frame call is the small control; the repeat wrapper is tail recursive.
#[test]
fn nested_try_normal_returns_cover_deep_and_shallow_controls() {
    assert_eq!(
        run_with_args("nested_try", &[integer(256)]),
        integer(256),
        "deep nested try calls return through all retained catch continuations"
    );
    assert_eq!(
        run("nested_try_shallow_control"),
        integer(1),
        "one nested catch is the shallow control"
    );
    assert_eq!(
        run_with_args("repeat_nested_try", &[integer(2), integer(128)]),
        Term::Tuple(vec![atom("done"), integer(128), integer(2)]),
        "the tail-recursive consumer repeats real nested-try calls"
    );
}

/// Run one fixed real-BEAM stacktrace-capture row through the owning Harness.
///
/// Select exactly one row with `DREAM_F19_ROW`; the fixture performs all
/// repeated calls inside BEAM and returns the complete first captured trace as
/// ETF bytes so the pinned-OTP entry can compare the same result.
#[cfg(feature = "resident-stacktrace-capture-bench")]
#[test]
fn resident_stacktrace_capture_fixed_work() {
    use std::fmt::Write as _;

    const REPEATS: i64 = 1_024;
    let row = std::env::var("DREAM_F19_ROW")
        .expect("DREAM_F19_ROW selects one fixed resident stacktrace row");
    let (chain_depth, backtrace_depth) = match row.as_str() {
        "deep-default" => (256, 8),
        "deep-cap-one" => (256, 1),
        "full-depth" => (64, 128),
        "shallow-default" => (1, 8),
        _ => panic!("unknown DREAM_F19_ROW: {row}"),
    };

    let result = run_with_args(
        "stacktrace_capture_fixed_work",
        &[atom(&row), atom("f19_invalid_abs")],
    );
    let Term::Tuple(fields) = result else {
        panic!("expected stacktrace fixed-work result tuple, got {result:?}");
    };
    assert_eq!(fields.len(), 8, "fixture result has its complete contract");
    assert_eq!(fields[0], atom("f19_stacktrace_capture"));
    assert_eq!(fields[1], atom(&row));

    let field_integer = |index| {
        small_integer(&fields[index])
            .unwrap_or_else(|| panic!("result field {index} must be an integer"))
    };
    assert_eq!(field_integer(2), chain_depth);
    assert_eq!(field_integer(3), backtrace_depth);
    assert_eq!(field_integer(4), REPEATS);
    assert_eq!(field_integer(5), REPEATS);
    let sample_frames = field_integer(6);
    assert!(sample_frames > 0 && sample_frames <= backtrace_depth);
    match row.as_str() {
        "deep-default" => assert_eq!(sample_frames, backtrace_depth),
        "deep-cap-one" => assert_eq!(sample_frames, 1),
        "full-depth" => assert!(sample_frames > chain_depth),
        "shallow-default" => assert!(sample_frames < backtrace_depth),
        _ => unreachable!("row was validated above"),
    }
    let Term::Binary(sample_etf) = &fields[7] else {
        panic!("result field 7 must carry the complete captured trace ETF");
    };
    let mut sample_hex = String::with_capacity(sample_etf.len() * 2);
    for byte in sample_etf {
        write!(&mut sample_hex, "{byte:02x}").expect("writing to String cannot fail");
    }

    println!(
        "schema=dreamvm-perf-v1 workload=resident-stacktrace-cap row={row} \
         chain_depth={chain_depth} backtrace_depth={backtrace_depth} \
         requested={REPEATS} completed={REPEATS} sample_frames={sample_frames} \
         trace_control=complete-etf"
    );
    println!("stacktrace_sample_etf={sample_hex}");
    println!(
        "work_digest=resident-stacktrace-cap:{row}:{chain_depth}:\
         {backtrace_depth}:{REPEATS}:{REPEATS}:{sample_frames}"
    );
}
