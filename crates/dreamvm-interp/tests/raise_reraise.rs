//! `erlang:raise(error, undef, Stack)` must
//! re-raise the caller-supplied stacktrace VERBATIM. `rebar_core:do/2`
//! catches `error:undef:Stack` and re-raises with
//! `erlang:raise(error, undef, Stack)`; a truncating raise/3 would drop the
//! inner frames (the origin) from any crashdump. This pins that raise/3
//! round-trips the supplied trace exactly, and that the auto-generated trace
//! DREAM captures matches OTP frame-for-frame at the head (the tail-called
//! deep/a/b frames are correctly elided by both VMs).
//!
//! OTP 29.0.5 oracle (verified live, `erlc` + `erl -noshell`):
//!   reraise_equal/0 -> true
//!   top_two/0       -> [{raise_reraise_test, c, 0},
//!                       {raise_reraise_test, capture, 0}]

#[path = "support/portable_terms.rs"]
mod portable_terms;
use portable_terms::*;

use dreamvm_test_harness::Harness;
use erly_etf::Term;

const FIXTURE: &str = "raise_reraise_test";

fn run(function: &str) -> Term {
    let mut harness = Harness::new();
    harness
        .load_fixture(FIXTURE)
        .expect("raise_reraise_test fixture must load");
    harness
        .run_scheduled_etf(FIXTURE, function, &[])
        .result
        .map(portable)
        .unwrap_or_else(|e| panic!("{function}() raised: {e}"))
}

fn atom(name: &str) -> Term {
    Term::Atom(erly_symbols::Atom::from_utf8(name.as_bytes()).unwrap())
}

/// `erlang:raise(error, undef, Stack)` re-raises the captured (auto-generated)
/// stack verbatim: the caught `S2 =:= Stack`. Pre-existing behaviour, pinned
/// here so a future change cannot start truncating the re-raised trace.
#[test]
fn raise3_reraises_captured_stack_verbatim() {
    assert_eq!(
        run("reraise_equal"),
        atom("true"),
        "erlang:raise(error, undef, Stack) must round-trip the supplied \
         stacktrace verbatim (the caught S2 =:= Stack)"
    );
}

/// The two deterministic head frames of the auto-generated trace: the raising
/// frame `c/0` and the `try` frame `capture/0`. Matches OTP frame-for-frame;
/// the tail-called `deep/0`, `a/0`, `b/0` are correctly absent.
#[test]
fn captured_stack_head_matches_otp() {
    let m = "raise_reraise_test";
    let frame = |f: &str| Term::Tuple(vec![atom(m), atom(f), integer(0i64)]);
    let expected = cons(frame("c"), cons(frame("capture"), Term::Nil));
    assert_eq!(run("top_two"), expected);
}
