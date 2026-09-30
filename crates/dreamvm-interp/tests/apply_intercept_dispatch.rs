//! Differential proof (ADR 0008) for the dynamic-apply intercept-dispatch
//! consolidation: every MFA-resolving site -- the direct `CallExt` /
//! `CallExtOnly` pair AND the dynamic `Apply` / `ApplyLast` / `call_fun` /
//! `erlang:apply/{2,3}` sites -- now funnels through the one
//! `dispatch_resolved_mfa` choke-point.
//!
//! Before the consolidation the dynamic sites hand-rolled a SHORTER intercept
//! chain over the term-only `*_for_apply` shadows, so the trapping families
//! (`erlang:hibernate/3`) and the module-level `code:*` intercept were
//! unreachable via apply: `apply(erlang, hibernate, [M,F,A])` and
//! `apply(code, {soft_purge,purge}, [Mod])` fell through to a doomed autoload /
//! `undef`. The higher-order `maps:iterator/2` fun-comparator form was a
//! latent-but-free gap on the same path. The shell / `erpc` / `release_handler`
//! all route through apply, so these were live BEAM-compat divergences.
//!
//! Each pair calls the SAME MFA directly and via apply and asserts equality;
//! the values are pinned to the OTP 29.0.5 oracle captured live (`erlc` +
//! `erl -noshell`, recorded in the fixture source header).

#[path = "support/portable_terms.rs"]
mod portable_terms;
use portable_terms::*;

use dreamvm_test_harness::Harness;
use erly_etf::Term;

const FIXTURE: &str = "apply_intercept_dispatch_test";

/// Run a 0-arity fixture function through the multi-process scheduler.
fn run(function: &str) -> Term {
    let mut harness = Harness::new();
    harness
        .load_fixture(FIXTURE)
        .expect("apply_intercept_dispatch_test fixture must load");
    harness
        .run_scheduled_etf(FIXTURE, function, &[])
        .result
        .map(portable)
        .unwrap_or_else(|e| panic!("{function}() raised: {e}"))
}

fn atom(name: &str) -> Term {
    Term::Atom(erly_symbols::Atom::from_utf8(name.as_bytes()).unwrap())
}

/// Build the Erlang list `[3, 2, 1]` (the descending-comparator visit order).
fn list_3_2_1() -> Term {
    cons(integer(3), cons(integer(2), cons(integer(1), Term::Nil)))
}

fn charlist(value: &str) -> Term {
    value.chars().rev().fold(Term::Nil, |tail, character| {
        cons(integer(i64::from(u32::from(character))), tail)
    })
}

// --- maps:iterator/2 (fun comparator, the higher-order form) ---------------

#[test]
fn maps_iterator_fun_order_apply_matches_direct() {
    // OTP 29.0.5: both visit keys descending -> [3, 2, 1].
    let direct = run("direct_iter");
    let via_apply = run("apply_iter");
    assert_eq!(
        direct,
        list_3_2_1(),
        "direct maps:iterator/2 (fun Order) must visit keys descending [3,2,1]"
    );
    assert_eq!(
        via_apply, direct,
        "apply(maps, iterator, [M, Fun]) must route through the same maps HO \
         BIF table as the direct call -- equal fun-order visit sequence"
    );
}

// --- code:soft_purge/1 + code:purge/1 (module-level `code:*` intercept) -----

#[test]
fn code_soft_purge_apply_matches_direct() {
    // OTP 29.0.5: a never-loaded module has no old generation -> `true`.
    // Pre-consolidation `apply(code, soft_purge, [Mod])` fell through to
    // undef/autoload instead of reaching `try_intercept_code`.
    let direct = run("direct_softpurge");
    let via_apply = run("apply_softpurge");
    assert_eq!(
        direct,
        atom("true"),
        "code:soft_purge/1 on a clean module returns true (no old code)"
    );
    assert_eq!(
        via_apply, direct,
        "apply(code, soft_purge, [Mod]) must route through the code intercept, \
         not fall through to a doomed autoload / undef"
    );
}

#[test]
fn code_purge_apply_matches_direct() {
    // OTP 29.0.5: brutal purge with no process holding old code -> `false`.
    let direct = run("direct_purge");
    let via_apply = run("apply_purge");
    assert_eq!(
        direct,
        atom("false"),
        "code:purge/1 on a clean module returns false (nothing killed)"
    );
    assert_eq!(
        via_apply, direct,
        "apply(code, purge, [Mod]) must route through the code intercept"
    );
}

// --- erlang:hibernate/3 (the trapping family) ------------------------------

#[test]
fn hibernate_apply_matches_direct() {
    // A successful hibernate discards the stack and re-enters via apply(M,F,A)
    // on the next message -- not observable as a synchronous return. A malformed
    // call (`A` not a proper arg list) raises `badarg` synchronously, which IS.
    // OTP 29.0.5: both the direct and apply forms raise `badarg` (-> the atom
    // `badarg` after the fixture's catch). Pre-consolidation the apply form
    // raised `undef` -- hibernate is not a registered BIF and the apply chain
    // never reached `try_intercept_hibernate` (the first arm of the shared
    // intercept chain). A green differential proves apply reaches it now.
    let direct = run("direct_hibernate_badarg");
    let via_apply = run("apply_hibernate_badarg");
    assert_eq!(
        direct,
        atom("badarg"),
        "direct erlang:hibernate(foo, bar, baz) must raise badarg (baz is not a \
         proper arg list)"
    );
    assert_eq!(
        via_apply, direct,
        "apply(erlang, hibernate, [foo, bar, baz]) must reach \
         try_intercept_hibernate and raise badarg -- NOT fall through to undef"
    );
}

#[test]
fn load_nif_direct_and_dynamic_routes_preserve_their_distinct_contracts() {
    let direct_badarg = run("direct_load_nif_badarg");
    assert_eq!(direct_badarg, atom("badarg"));

    let dynamic = run("dynamic_load_nif_bad_lib");
    let bad_lib = Term::Tuple(vec![
        atom("error"),
        Term::Tuple(vec![
            atom("bad_lib"),
            charlist(
                "load_nif/2 must be explicitly called from the NIF module. \
                 It cannot be called through apply/3.",
            ),
        ]),
    ]);
    assert_eq!(dynamic, bad_lib);

    assert_eq!(
        run("direct_load_nif_missing_class"),
        Term::Tuple(vec![atom("load_failed"), atom("string")]),
        "a missing direct NIF library must retain OTP's load_failed class",
    );
}
