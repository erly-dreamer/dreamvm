//! Differential sweep of auto-generated exceptions, their reason terms, and
//! the TOP stacktrace frame vs OTP 29.0.5.
//!
//! Each `c_*/0` function in the `exc_sweep` fixture triggers exactly one
//! auto-generated exception, catches it with `C:R:Stk`, and returns
//! `{Class, Reason, {M, F, ArgsOrArity}}` (the Loc slot is dropped on the
//! Erlang side, since file/line precision is a documented bounded gap rather
//! than a reason-term divergence). This test pins the EXACT class atom, reason
//! term, and top-frame M:F:A against the values OTP produces -- a wrong reason
//! atom or a mis-shaped top frame breaks error reporting and supervisor logs.
//!
//! ## OTP 29.0.5 oracle (captured live; `mise exec erlang -- escript`)
//!
//! ```text
//! c_badarg_abs            => {error,badarg,{erlang,abs,[x]}}
//! c_badarith_plus         => {error,badarith,{erlang,'+',[1,an_atom]}}
//! c_badarith_div0         => {error,badarith,{erlang,'div',[1,0]}}
//! c_badarith_rem0         => {error,badarith,{erlang,'rem',[5,0]}}
//! c_badmatch              => {error,{badmatch,error_v},{exc_sweep,badmatch_boom,1}}
//! c_case_clause           => {error,{case_clause,foo},{exc_sweep,case_boom,1}}
//! c_if_clause             => {error,if_clause,{exc_sweep,if_boom,1}}
//! c_try_clause            => {error,{try_clause,nomatch},{exc_sweep,try_boom,1}}
//! c_badmap_update         => {error,{badmap,not_a_map},{exc_sweep,badmap_update_boom,1}}
//! c_badkey_update         => {error,{badkey,missing},{exc_sweep,badkey_update_boom,1}}
//! c_badmap_maps_get       => {error,{badmap,not_a_map},{erlang,map_get,[k,not_a_map]}}
//! c_badkey_maps_get       => {error,{badkey,k},{erlang,map_get,[k,#{}]}}
//! c_badfun_call           => {error,{badfun,not_a_fun},{exc_sweep,badfun_boom,1}}
//! c_badarity_fun          => {error,{badarity,{#Fun<...>,[1,2]}},{exc_sweep,badarity_boom,0}}
//! c_function_clause       => {error,function_clause,{exc_sweep,fc_target,[nope]}}
//! c_system_limit_atom     => {error,system_limit,{erlang,list_to_atom,["aaa..."]}}
//! c_system_limit_atom_malformed_256
//!     => {error,system_limit,
//!               {erlang,list_to_atom,[[97 x 255,not_an_integer]]}}
//! c_badarg_atom_improper_after_255
//!     => {error,badarg,{erlang,list_to_atom,[[97 x 255|not_a_list]]}}
//! c_badarg_existing_atom_malformed_256
//!     => {error,badarg,
//!               {erlang,list_to_existing_atom,[[97 x 255,not_an_integer]]}}
//! c_undef_apply           => {error,undef,{no_mod_xyz,no_fun,[1,2]}}
//! c_throw                 => {throw,my_throw,{exc_sweep,throw_boom,1}}
//! c_exit                  => {exit,my_exit,{exc_sweep,exit_boom,1}}
//! c_error_1               => {error,boom,{exc_sweep,error_1_boom,1}}
//! c_error_2               => {error,boom,{exc_sweep,error_2_boom,[1,2,3]}}
//! c_b2a_badarg            => {error,badarg,{erlang,binary_to_atom,[<<255,255>>,utf8]}}
//! c_l2i_badarg            => {error,badarg,{erlang,list_to_integer,["xyz"]}}
//! c_tuple_to_list_badarg  => {error,badarg,{erlang,tuple_to_list,[not_a_tuple]}}
//! c_hd_badarg             => {error,badarg,{erlang,hd,[not_a_list]}}
//! c_element_badarg        => {error,badarg,{erlang,element,[5,{a,b}]}}
//! c_setelement_badarg     => {error,badarg,{erlang,setelement,[5,{a,b},x]}}
//! ```

#[path = "support/portable_terms.rs"]
mod portable_terms;
use portable_terms::*;

use dreamvm_test_harness::Harness;
use erly_etf::Term;

const FIXTURE: &str = "exc_sweep";

fn run(function: &str) -> Term {
    let mut harness = Harness::new();
    harness
        .load_fixture(FIXTURE)
        .expect("exc_sweep fixture must load");
    harness
        .run_scheduled_etf(FIXTURE, function, &[])
        .result
        .map(portable)
        .unwrap_or_else(|e| panic!("{function}() raised instead of catching: {e}"))
}

fn atom(name: &str) -> Term {
    Term::Atom(erly_symbols::Atom::from_utf8(name.as_bytes()).unwrap())
}

fn int(n: i64) -> Term {
    integer(n)
}

fn list(items: Vec<Term>) -> Term {
    items
        .into_iter()
        .rev()
        .fold(Term::Nil, |tail, head| cons(head, tail))
}

fn repeated_charlist(count: usize, tail: Term) -> Term {
    (0..count).fold(tail, |tail, _| cons(int('a' as i64), tail))
}

/// `{M, F, ArgsOrArity}` top-frame tuple (Loc dropped by the fixture).
fn frame(m: &str, f: &str, args_or_arity: Term) -> Term {
    Term::Tuple(vec![atom(m), atom(f), args_or_arity])
}

/// `{Class, Reason, Frame}` triple.
fn triple(class: &str, reason: Term, frame: Term) -> Term {
    Term::Tuple(vec![atom(class), reason, frame])
}

/// Assert the full `{Class, Reason, {M,F,A}}` triple matches OTP exactly.
fn assert_triple(function: &str, expected: Term) {
    let got = run(function);
    assert_eq!(
        got, expected,
        "{function}: DREAM exception triple diverges from OTP 29.0.5"
    );
}

// ---------------------------------------------------------------------------
// BIF-raised errors: top frame is {erlang, F, Args} with the ACTUAL arg list.
// ---------------------------------------------------------------------------

#[test]
fn badarg_abs() {
    assert_triple(
        "c_badarg_abs",
        triple(
            "error",
            atom("badarg"),
            frame("erlang", "abs", list(vec![atom("x")])),
        ),
    );
}

#[test]
fn badarith_plus() {
    assert_triple(
        "c_badarith_plus",
        triple(
            "error",
            atom("badarith"),
            frame("erlang", "+", list(vec![int(1), atom("an_atom")])),
        ),
    );
}

#[test]
fn badarith_div_zero() {
    assert_triple(
        "c_badarith_div0",
        triple(
            "error",
            atom("badarith"),
            frame("erlang", "div", list(vec![int(1), int(0)])),
        ),
    );
}

#[test]
fn badarith_rem_zero() {
    assert_triple(
        "c_badarith_rem0",
        triple(
            "error",
            atom("badarith"),
            frame("erlang", "rem", list(vec![int(5), int(0)])),
        ),
    );
}

#[test]
fn hd_badarg() {
    assert_triple(
        "c_hd_badarg",
        triple(
            "error",
            atom("badarg"),
            frame("erlang", "hd", list(vec![atom("not_a_list")])),
        ),
    );
}

#[test]
fn element_badarg() {
    assert_triple(
        "c_element_badarg",
        triple(
            "error",
            atom("badarg"),
            frame(
                "erlang",
                "element",
                list(vec![int(5), Term::Tuple(vec![atom("a"), atom("b")])]),
            ),
        ),
    );
}

#[test]
fn setelement_badarg() {
    assert_triple(
        "c_setelement_badarg",
        triple(
            "error",
            atom("badarg"),
            frame(
                "erlang",
                "setelement",
                list(vec![
                    int(5),
                    Term::Tuple(vec![atom("a"), atom("b")]),
                    atom("x"),
                ]),
            ),
        ),
    );
}

#[test]
fn tuple_to_list_badarg() {
    assert_triple(
        "c_tuple_to_list_badarg",
        triple(
            "error",
            atom("badarg"),
            frame("erlang", "tuple_to_list", list(vec![atom("not_a_tuple")])),
        ),
    );
}

#[test]
fn list_to_integer_badarg() {
    let xyz = list(vec![int('x' as i64), int('y' as i64), int('z' as i64)]);
    assert_triple(
        "c_l2i_badarg",
        triple(
            "error",
            atom("badarg"),
            frame("erlang", "list_to_integer", list(vec![xyz])),
        ),
    );
}

// ---------------------------------------------------------------------------
// Bytecode-raised errors: top frame is {exc_sweep, Fn, Arity}.
// ---------------------------------------------------------------------------

#[test]
fn badmatch() {
    assert_triple(
        "c_badmatch",
        triple(
            "error",
            Term::Tuple(vec![atom("badmatch"), atom("error_v")]),
            frame("exc_sweep", "badmatch_boom", int(1)),
        ),
    );
}

#[test]
fn case_clause() {
    assert_triple(
        "c_case_clause",
        triple(
            "error",
            Term::Tuple(vec![atom("case_clause"), atom("foo")]),
            frame("exc_sweep", "case_boom", int(1)),
        ),
    );
}

#[test]
fn if_clause() {
    assert_triple(
        "c_if_clause",
        triple(
            "error",
            atom("if_clause"),
            frame("exc_sweep", "if_boom", int(1)),
        ),
    );
}

#[test]
fn try_clause() {
    assert_triple(
        "c_try_clause",
        triple(
            "error",
            Term::Tuple(vec![atom("try_clause"), atom("nomatch")]),
            frame("exc_sweep", "try_boom", int(1)),
        ),
    );
}

#[test]
fn badmap_update() {
    assert_triple(
        "c_badmap_update",
        triple(
            "error",
            Term::Tuple(vec![atom("badmap"), atom("not_a_map")]),
            frame("exc_sweep", "badmap_update_boom", int(1)),
        ),
    );
}

#[test]
fn badmap_update_runtime_nonmap() {
    // `Map#{K => V}` on a RUNTIME non-map raises {badmap, Map}, NOT badarg.
    // (The constant case is folded by the compiler; this routes through id/1
    // so the put_map_assoc opcode is the actual raiser.)
    assert_triple(
        "c_badmap_update_rt",
        triple(
            "error",
            Term::Tuple(vec![atom("badmap"), atom("not_a_map_rt")]),
            frame("exc_sweep", "assoc_rt", int(1)),
        ),
    );
}

#[test]
fn badmap_exact_runtime_nonmap() {
    // `Map#{K := V}` on a runtime non-map also raises {badmap, Map}, not badarg.
    assert_triple(
        "c_badmap_exact_rt",
        triple(
            "error",
            Term::Tuple(vec![atom("badmap"), atom("not_a_map_rt")]),
            frame("exc_sweep", "exact_rt", int(1)),
        ),
    );
}

#[test]
fn badkey_update() {
    assert_triple(
        "c_badkey_update",
        triple(
            "error",
            Term::Tuple(vec![atom("badkey"), atom("missing")]),
            frame("exc_sweep", "badkey_update_boom", int(1)),
        ),
    );
}

#[test]
fn badfun_call() {
    assert_triple(
        "c_badfun_call",
        triple(
            "error",
            Term::Tuple(vec![atom("badfun"), atom("not_a_fun")]),
            frame("exc_sweep", "badfun_boom", int(1)),
        ),
    );
}

#[test]
fn function_clause_uses_args_not_arity() {
    // The Args-vs-Arity rule: function_clause's top frame carries the actual
    // argument list [nope], not the arity 1.
    assert_triple(
        "c_function_clause",
        triple(
            "error",
            atom("function_clause"),
            frame("exc_sweep", "fc_target", list(vec![atom("nope")])),
        ),
    );
}

// ---------------------------------------------------------------------------
// Pure-Erlang stdlib functions DREAM registers as #[bif] (lists:nth/2, ...).
// OTP faults them as ordinary calls, so the TOP frame names the stdlib
// function itself with its ACTUAL arg list -- {lists, nth, [0,[a]]} -- NOT the
// caller. A faulting BIF that raised function_clause with no synthesised frame
// would drop this top frame entirely (the missing-frame divergence the rpc /
// erpc differential sweep surfaced: an rpc:call to a callee that hits
// lists:nth(0,L) reported a stacktrace whose head was the callee, not lists).
// ---------------------------------------------------------------------------

#[test]
fn lists_nth_function_clause_top_frame() {
    assert_triple(
        "c_lists_nth_fc",
        triple(
            "error",
            atom("function_clause"),
            frame("lists", "nth", list(vec![int(0), list(vec![atom("a")])])),
        ),
    );
}

#[test]
fn lists_nthtail_function_clause_top_frame() {
    assert_triple(
        "c_lists_nthtail_fc",
        triple(
            "error",
            atom("function_clause"),
            frame("lists", "nthtail", list(vec![int(0), atom("not_a_list")])),
        ),
    );
}

#[test]
fn lists_last_function_clause_top_frame() {
    assert_triple(
        "c_lists_last_fc",
        triple(
            "error",
            atom("function_clause"),
            frame("lists", "last", list(vec![list(vec![])])),
        ),
    );
}

// ---------------------------------------------------------------------------
// maps:get/2 inlines to the map_get BIF: {erlang, map_get, [Key, Map]}.
// ---------------------------------------------------------------------------

#[test]
fn badmap_maps_get() {
    assert_triple(
        "c_badmap_maps_get",
        triple(
            "error",
            Term::Tuple(vec![atom("badmap"), atom("not_a_map")]),
            frame(
                "erlang",
                "map_get",
                list(vec![atom("k"), atom("not_a_map")]),
            ),
        ),
    );
}

#[test]
fn badkey_maps_get() {
    assert_triple(
        "c_badkey_maps_get",
        triple(
            "error",
            Term::Tuple(vec![atom("badkey"), atom("k")]),
            frame(
                "erlang",
                "map_get",
                list(vec![atom("k"), Term::Map(vec![])]),
            ),
        ),
    );
}

// ---------------------------------------------------------------------------
// undef via apply to a missing module: {NoMod, NoFun, Args}.
// ---------------------------------------------------------------------------

#[test]
fn undef_apply() {
    assert_triple(
        "c_undef_apply",
        triple(
            "error",
            atom("undef"),
            frame("no_mod_xyz", "no_fun", list(vec![int(1), int(2)])),
        ),
    );
}

// ---------------------------------------------------------------------------
// throw / exit / error class + reason fidelity.
// ---------------------------------------------------------------------------

#[test]
fn throw_class_and_reason() {
    assert_triple(
        "c_throw",
        triple(
            "throw",
            atom("my_throw"),
            frame("exc_sweep", "throw_boom", int(1)),
        ),
    );
}

#[test]
fn exit_class_and_reason() {
    assert_triple(
        "c_exit",
        triple(
            "exit",
            atom("my_exit"),
            frame("exc_sweep", "exit_boom", int(1)),
        ),
    );
}

#[test]
fn error_1_reason_and_arity_frame() {
    assert_triple(
        "c_error_1",
        triple(
            "error",
            atom("boom"),
            frame("exc_sweep", "error_1_boom", int(1)),
        ),
    );
}

#[test]
fn error_2_substitutes_args_for_arity() {
    // error/2's Args list replaces the arity in its OWN frame.
    assert_triple(
        "c_error_2",
        triple(
            "error",
            atom("boom"),
            frame(
                "exc_sweep",
                "error_2_boom",
                list(vec![int(1), int(2), int(3)]),
            ),
        ),
    );
}

// ---------------------------------------------------------------------------
// system_limit: list_to_atom of an over-long list. Frame args is the 256-char
// list, asserted only by reason atom + frame M:F (the arg list is uninteresting).
// ---------------------------------------------------------------------------

#[test]
fn system_limit_atom_reason_and_frame_head() {
    let got = run("c_system_limit_atom");
    let Term::Tuple(elems) = &got else {
        panic!("expected 3-tuple, got {got:?}");
    };
    assert_eq!(elems[0], atom("error"));
    assert_eq!(elems[1], atom("system_limit"));
    let Term::Tuple(fr) = &elems[2] else {
        panic!("expected frame tuple, got {:?}", elems[2]);
    };
    assert_eq!(fr[0], atom("erlang"));
    assert_eq!(fr[1], atom("list_to_atom"));
}

#[test]
fn list_to_atom_checks_the_cap_before_the_256th_car() {
    let argument = repeated_charlist(255, list(vec![atom("not_an_integer")]));
    assert_triple(
        "c_system_limit_atom_malformed_256",
        triple(
            "error",
            atom("system_limit"),
            frame("erlang", "list_to_atom", list(vec![argument])),
        ),
    );
}

#[test]
fn list_to_atom_checks_an_improper_tail_after_255_characters() {
    let argument = repeated_charlist(255, atom("not_a_list"));
    assert_triple(
        "c_badarg_atom_improper_after_255",
        triple(
            "error",
            atom("badarg"),
            frame("erlang", "list_to_atom", list(vec![argument])),
        ),
    );
}

#[test]
fn list_to_existing_atom_collapses_the_same_overlimit_input_to_badarg() {
    let argument = repeated_charlist(255, list(vec![atom("not_an_integer")]));
    assert_triple(
        "c_badarg_existing_atom_malformed_256",
        triple(
            "error",
            atom("badarg"),
            frame("erlang", "list_to_existing_atom", list(vec![argument])),
        ),
    );
}

// ---------------------------------------------------------------------------
// badarity: reason is {badarity, {Fun, [1,2]}}. The Fun term is not directly
// constructible in Rust, so assert class + reason tag + the Args sublist.
// ---------------------------------------------------------------------------

#[test]
fn badarity_reason_tag_and_args() {
    let got = run("c_badarity_fun");
    let Term::Tuple(elems) = &got else {
        panic!("expected 3-tuple, got {got:?}");
    };
    assert_eq!(elems[0], atom("error"), "class must be error");
    // Reason: {badarity, {Fun, [1, 2]}}
    let Term::Tuple(reason) = &elems[1] else {
        panic!("expected {{badarity, _}}, got {:?}", elems[1]);
    };
    assert_eq!(reason.len(), 2);
    assert_eq!(reason[0], atom("badarity"));
    let Term::Tuple(inner) = &reason[1] else {
        panic!("expected {{Fun, Args}}, got {:?}", reason[1]);
    };
    assert_eq!(inner.len(), 2, "badarity inner is {{Fun, Args}}");
    assert!(
        matches!(inner[0], Term::NewFun(_)),
        "first element must be the local Fun"
    );
    assert_eq!(inner[1], list(vec![int(1), int(2)]), "Args must be [1, 2]");
    // Top frame: {exc_sweep, badarity_boom, 0}
    assert_eq!(elems[2], frame("exc_sweep", "badarity_boom", int(0)));
}

// ---------------------------------------------------------------------------
// binary_to_atom badarg: reason atom + frame M:F (binary arg comparison is
// covered by the reason; the exact binary in the frame is OTP-faithful but
// noisy to construct).
// ---------------------------------------------------------------------------

#[test]
fn binary_to_atom_badarg_reason_and_frame_head() {
    let got = run("c_b2a_badarg");
    let Term::Tuple(elems) = &got else {
        panic!("expected 3-tuple, got {got:?}");
    };
    assert_eq!(elems[0], atom("error"));
    assert_eq!(elems[1], atom("badarg"));
    let Term::Tuple(fr) = &elems[2] else {
        panic!("expected frame tuple, got {:?}", elems[2]);
    };
    assert_eq!(fr[0], atom("erlang"));
    assert_eq!(fr[1], atom("binary_to_atom"));
}
