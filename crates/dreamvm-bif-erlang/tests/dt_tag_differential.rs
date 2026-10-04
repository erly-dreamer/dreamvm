//! Default-runtime differential evidence for OTP's no-probe dynamic-trace tags.
//!
//! The expected values are pinned to OTP 29.0.5 and
//! `erts/emulator/beam/bif.c`: without `USE_VM_PROBES`, `dt_spread_tag/1`
//! accepts either boolean and returns `true`, while `dt_restore_tag/1` accepts
//! only that `true` token. Invalid arguments raise `error:badarg`.

use dreamvm_error::Class;
use dreamvm_test_harness::Harness;
use erly_etf::Term;
use erly_symbols::Atom;

fn atom(name: &str) -> Term {
    Term::Atom(Atom::from_utf8(name.as_bytes()).expect("valid test atom"))
}

fn call(function: &str, argument: Term) -> Result<Term, ()> {
    let mut harness = Harness::new();
    harness
        .load_fixture("fun_call_test")
        .expect("load real apply fixture");
    let result = harness.call(
        "fun_call_test",
        "apply_one",
        &[atom("erlang"), atom(function), argument],
    );
    if result.result.is_err() {
        let (class, _, reason, _) = result.expect_exception().into_parts();
        assert_eq!(class, Class::Error);
        assert_eq!(
            dreamvm_etf::owned_to_etf(reason).expect("project exact exception reason"),
            atom("badarg")
        );
        Err(())
    } else {
        Ok(dreamvm_etf::owned_to_etf(result.expect_ok()).expect("project selected result"))
    }
}

fn on_beam_stack(name: &str, run: fn()) {
    let outcome = std::thread::Builder::new()
        .name(name.into())
        .stack_size(dreamvm_sched::BEAM_INTERP_STACK_SIZE)
        .spawn(run)
        .expect("spawn BEAM interpreter thread")
        .join();
    if let Err(incident) = outcome {
        std::panic::resume_unwind(incident);
    }
}

fn assert_true(result: Result<Term, ()>) {
    assert_eq!(
        result.expect("OTP-valid tracing tag must return"),
        atom("true")
    );
}

fn assert_badarg(result: Result<Term, ()>) {
    assert!(
        result.is_err(),
        "invalid tracing tag must raise error:badarg"
    );
}

#[test]
fn no_probe_spread_accepts_both_booleans_and_returns_true() {
    on_beam_stack("dt-spread", || {
        assert_true(call("dt_spread_tag", atom("true")));
        assert_true(call("dt_spread_tag", atom("false")));
        assert_badarg(call("dt_spread_tag", atom("undefined")));
        assert_badarg(call("dt_spread_tag", Term::SmallInteger(1)));
    });
}

#[test]
fn no_probe_restore_accepts_only_the_spread_token() {
    on_beam_stack("dt-restore", || {
        assert_true(call("dt_restore_tag", atom("true")));
        assert_badarg(call("dt_restore_tag", atom("false")));
        assert_badarg(call("dt_restore_tag", atom("undefined")));
        assert_badarg(call("dt_restore_tag", Term::SmallInteger(1)));
    });
}
