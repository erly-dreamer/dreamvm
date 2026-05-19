//! Unit tests over hand-constructed `Module` values.
//!
//! Constructed modules cover the call-graph shapes the existing
//! rizer-core-erlang oracle corpus does not natively contain:
//! mutual recursion, linear chains, multi-module programs, and the
//! four "dynamic" sub-shapes. The upstream oracle-validated decode
//! covers correctness of the typed `Module` shape; these tests
//! cover the call-graph construction logic.

use rizer_callgraph::{BuildError, ModuleCallGraph, ProgramCallGraph, build, build_program};
use rizer_core_erlang::{Anno, CApply, CCall, CLiteral, CVar, Cerl, FunctionName, Module, VarName};
use rizer_etf::Term;
use rizer_symbols::{Atom, FunctionRef, ModuleRef};

// ---------------------------------------------------------------------------
// Tiny construction helpers
// ---------------------------------------------------------------------------

fn atom(s: &str) -> Atom {
    s.parse().expect("atom literal valid")
}

fn fname(name: &str, arity: u32) -> FunctionName {
    FunctionName {
        name: atom(name),
        arity,
    }
}

fn fref(module: &str, name: &str, arity: u8) -> FunctionRef {
    FunctionRef::new(ModuleRef::Erlang(atom(module)), atom(name), arity)
}

fn lit_atom(s: &str) -> Cerl {
    Cerl::Literal(CLiteral {
        anno: Anno::default(),
        val: Term::Atom(atom(s)),
    })
}

fn lit_int(n: i32) -> Cerl {
    Cerl::Literal(CLiteral {
        anno: Anno::default(),
        val: Term::Integer(n),
    })
}

fn var_fname(name: &str, arity: u32) -> Cerl {
    Cerl::Var(CVar {
        anno: Anno::default(),
        name: VarName::FunctionName(fname(name, arity)),
    })
}

fn var_atom(s: &str) -> Cerl {
    Cerl::Var(CVar {
        anno: Anno::default(),
        name: VarName::Atom(atom(s)),
    })
}

fn apply(op: Cerl, args: Vec<Cerl>) -> Cerl {
    Cerl::Apply(CApply {
        anno: Anno::default(),
        op: Box::new(op),
        args,
    })
}

fn call(module: Cerl, name: Cerl, args: Vec<Cerl>) -> Cerl {
    Cerl::Call(CCall {
        anno: Anno::default(),
        module: Box::new(module),
        name: Box::new(name),
        args,
    })
}

/// Build a minimal `Module` value from a list of `(FunctionName, body)` defs.
fn mk_module(name: &str, defs: Vec<(FunctionName, Cerl)>) -> Module {
    let exports = defs.iter().map(|(f, _)| f.clone()).collect();
    Module {
        anno: Anno::default(),
        name: atom(name),
        exports,
        attrs: Vec::new(),
        defs,
    }
}

// ---------------------------------------------------------------------------
// Classification (per call-kind)
// ---------------------------------------------------------------------------

#[test]
fn static_remote_call_with_literal_atoms() {
    let body = call(
        lit_atom("erlang"),
        lit_atom("+"),
        vec![lit_int(1), lit_int(2)],
    );
    let m = mk_module("m", vec![(fname("f", 0), body)]);
    let g = build(&m);
    let f = fref("m", "f", 0);
    let plus = fref("erlang", "+", 2);
    assert_eq!(
        g.remote_calls.get(&f).unwrap(),
        &[plus].into_iter().collect()
    );
    assert!(g.local_calls.is_empty());
    assert_eq!(g.dynamic_count(&f), 0);
}

#[test]
fn static_local_call_via_apply_of_fname() {
    let f = fref("m", "f", 0);
    let g_ref = fref("m", "g", 0);

    let body_f = apply(var_fname("g", 0), vec![]);
    let body_g = lit_atom("ok");
    let module = mk_module("m", vec![(fname("f", 0), body_f), (fname("g", 0), body_g)]);

    let graph = build(&module);
    assert_eq!(
        graph.local_calls.get(&f).unwrap(),
        &[g_ref].into_iter().collect()
    );
    assert!(graph.remote_calls.is_empty());
    assert_eq!(graph.dynamic_count(&f), 0);
}

#[test]
fn dynamic_apply_of_non_fname_var_counts() {
    // `apply F(X)` where F is a plain variable -> dynamic.
    let body = apply(var_atom("F"), vec![var_atom("X")]);
    let m = mk_module("m", vec![(fname("f", 0), body)]);
    let g = build(&m);
    let f = fref("m", "f", 0);
    assert_eq!(g.dynamic_count(&f), 1);
    assert!(g.local_calls.is_empty());
    assert!(g.remote_calls.is_empty());
}

#[test]
fn dynamic_call_with_non_literal_module_counts() {
    // `call M:foo()` where M is a variable -> dynamic.
    let body = call(var_atom("M"), lit_atom("foo"), vec![]);
    let m = mk_module("m", vec![(fname("f", 0), body)]);
    let g = build(&m);
    let f = fref("m", "f", 0);
    assert_eq!(g.dynamic_count(&f), 1);
}

#[test]
fn dynamic_call_with_non_literal_name_counts() {
    let body = call(lit_atom("erlang"), var_atom("F"), vec![]);
    let m = mk_module("m", vec![(fname("f", 0), body)]);
    let g = build(&m);
    let f = fref("m", "f", 0);
    assert_eq!(g.dynamic_count(&f), 1);
}

#[test]
fn apply_to_known_fname_with_wrong_arity_is_dynamic() {
    // f/0's body applies the `g` fname with zero args, but g/1 is
    // the only top-level g. Arity mismatch -> classify as dynamic
    // rather than as a local edge to a non-existent g/0.
    let body_f = apply(var_fname("g", 0), vec![]);
    let body_g = lit_atom("ok");
    let module = mk_module("m", vec![(fname("f", 0), body_f), (fname("g", 1), body_g)]);
    let g = build(&module);
    let f = fref("m", "f", 0);
    assert_eq!(g.dynamic_count(&f), 1);
    assert!(
        g.local_calls.is_empty(),
        "expected no local edge on arity mismatch, got: {:?}",
        g.local_calls
    );
}

#[test]
fn arity_overflow_is_dynamic() {
    // 256 args: target arity does not fit in u8.
    let args: Vec<Cerl> = (0..256).map(|_| lit_int(0)).collect();
    let body = call(lit_atom("erlang"), lit_atom("foo"), args);
    let m = mk_module("m", vec![(fname("f", 0), body)]);
    let g = build(&m);
    let f = fref("m", "f", 0);
    assert_eq!(g.dynamic_count(&f), 1);
    assert!(g.remote_calls.is_empty());
}

#[test]
fn arity_255_is_remote_call() {
    // 255 args: exact u8 boundary -- arity_to_u8 succeeds, call is remote.
    let args: Vec<Cerl> = (0..255).map(|_| lit_int(0)).collect();
    let body = call(lit_atom("erlang"), lit_atom("foo"), args);
    let m = mk_module("m", vec![(fname("f", 0), body)]);
    let g = build(&m);
    let f = fref("m", "f", 0);
    let target = fref("erlang", "foo", 255);
    assert_eq!(g.dynamic_count(&f), 0);
    assert_eq!(
        g.remote_calls.get(&f).unwrap(),
        &[target].into_iter().collect(),
    );
}

#[test]
fn function_with_no_callees_still_in_defined() {
    let body = lit_int(0);
    let m = mk_module("m", vec![(fname("f", 0), body)]);
    let g = build(&m);
    let f = fref("m", "f", 0);
    assert!(g.defined.contains(&f));
    assert_eq!(g.dynamic_count(&f), 0);
}

// ---------------------------------------------------------------------------
// Linear chain + transitive reachability
// ---------------------------------------------------------------------------

fn linear_chain_module() -> Module {
    // a/0 -> b/0 -> c/0
    let body_a = apply(var_fname("b", 0), vec![]);
    let body_b = apply(var_fname("c", 0), vec![]);
    let body_c = lit_atom("ok");
    mk_module(
        "chain",
        vec![
            (fname("a", 0), body_a),
            (fname("b", 0), body_b),
            (fname("c", 0), body_c),
        ],
    )
}

#[test]
fn linear_chain_reachability() {
    let pg = build_program(vec![linear_chain_module()]).unwrap();
    let a = fref("chain", "a", 0);
    let b = fref("chain", "b", 0);
    let c = fref("chain", "c", 0);

    let from_a = pg.reachable_from(&a);
    assert_eq!(from_a, vec![b.clone(), c.clone()]);

    let to_c: Vec<_> = pg.reverse_reachable_from(&c);
    assert_eq!(to_c, vec![b, a]);
}

// ---------------------------------------------------------------------------
// Mutual recursion + SCC
// ---------------------------------------------------------------------------

fn mutual_recursion_module() -> Module {
    // even/1 -> odd/1; odd/1 -> even/1.
    let body_even = apply(var_fname("odd", 1), vec![lit_int(0)]);
    let body_odd = apply(var_fname("even", 1), vec![lit_int(0)]);
    mk_module(
        "mr",
        vec![(fname("even", 1), body_even), (fname("odd", 1), body_odd)],
    )
}

#[test]
fn mutual_recursion_forms_scc() {
    let pg = build_program(vec![mutual_recursion_module()]).unwrap();
    let sccs = pg.sccs();
    let even = fref("mr", "even", 1);
    let odd = fref("mr", "odd", 1);
    assert!(
        sccs.contains(&vec![even.clone(), odd.clone()]),
        "expected SCC {{even/1, odd/1}}, got: {sccs:?}"
    );
}

#[test]
fn linear_chain_sccs_are_singletons() {
    let pg = build_program(vec![linear_chain_module()]).unwrap();
    let sccs = pg.sccs();
    assert!(sccs.iter().all(|c| c.len() == 1));
    assert_eq!(sccs.len(), 3);
}

// ---------------------------------------------------------------------------
// Multi-module program
// ---------------------------------------------------------------------------

#[test]
fn multi_module_remote_resolution_and_unresolved() {
    // mod_a:foo/0 -> mod_b:bar/0 -> mod_a:baz/0.
    // Plus a call to lists:member/2 which is not in the program.
    let mod_a = mk_module(
        "mod_a",
        vec![
            (
                fname("foo", 0),
                call(lit_atom("mod_b"), lit_atom("bar"), vec![]),
            ),
            (fname("baz", 0), lit_atom("ok")),
        ],
    );
    let mod_b = mk_module(
        "mod_b",
        vec![(
            fname("bar", 0),
            // Sequence two calls so we hit both resolved-remote and unresolved-remote.
            Cerl::Seq(rizer_core_erlang::CSeq {
                anno: Anno::default(),
                arg: Box::new(call(lit_atom("mod_a"), lit_atom("baz"), vec![])),
                body: Box::new(call(
                    lit_atom("lists"),
                    lit_atom("member"),
                    vec![lit_int(0), lit_int(0)],
                )),
            }),
        )],
    );

    let pg = build_program(vec![mod_a, mod_b]).unwrap();
    let foo = fref("mod_a", "foo", 0);
    let bar = fref("mod_b", "bar", 0);
    let baz = fref("mod_a", "baz", 0);

    // Direct callees (resolved within the program only).
    let callees: Vec<_> = pg.direct_callees(&bar).cloned().collect();
    assert_eq!(callees, vec![baz.clone()]);

    // Transitive reachability from foo: bar then baz.
    let reach: Vec<_> = pg.reachable_from(&foo);
    assert_eq!(reach, vec![bar, baz]);

    // The lists:member/2 call surfaces in unresolved.
    let unresolved: Vec<_> = pg.unresolved_remote_calls().collect();
    let target = fref("lists", "member", 2);
    assert!(
        unresolved.iter().any(|(_, t)| **t == target),
        "expected lists:member/2 in unresolved, got: {unresolved:?}"
    );
}

// ---------------------------------------------------------------------------
// SCC against a hand-rolled multi-cycle graph
// ---------------------------------------------------------------------------

#[test]
fn scc_handles_cycle_feeding_into_chain() {
    // a/0 <-> b/0; both call c/0; c/0 calls d/0 (singleton sink).
    let body_a = apply(var_fname("b", 0), vec![]);
    let body_b = Cerl::Seq(rizer_core_erlang::CSeq {
        anno: Anno::default(),
        arg: Box::new(apply(var_fname("a", 0), vec![])),
        body: Box::new(apply(var_fname("c", 0), vec![])),
    });
    let body_c = apply(var_fname("d", 0), vec![]);
    let body_d = lit_atom("ok");

    let m = mk_module(
        "g",
        vec![
            (fname("a", 0), body_a),
            (fname("b", 0), body_b),
            (fname("c", 0), body_c),
            (fname("d", 0), body_d),
        ],
    );
    let pg = build_program(vec![m]).unwrap();
    let sccs = pg.sccs();

    // Tarjan emits leaves first: d, then c, then {a, b}.
    let a = fref("g", "a", 0);
    let b = fref("g", "b", 0);
    let c = fref("g", "c", 0);
    let d = fref("g", "d", 0);

    assert_eq!(sccs[0], vec![d]);
    assert_eq!(sccs[1], vec![c]);
    assert_eq!(sccs[2], vec![a, b]);
}

// ---------------------------------------------------------------------------
// Querying methods on ModuleCallGraph directly
// ---------------------------------------------------------------------------

#[test]
fn module_graph_direct_callees_chains_local_and_remote() {
    let body = Cerl::Seq(rizer_core_erlang::CSeq {
        anno: Anno::default(),
        arg: Box::new(apply(var_fname("g", 0), vec![])),
        body: Box::new(call(lit_atom("erlang"), lit_atom("now"), vec![])),
    });
    let m = mk_module(
        "m",
        vec![(fname("f", 0), body), (fname("g", 0), lit_atom("ok"))],
    );
    let graph: ModuleCallGraph = build(&m);
    let f = fref("m", "f", 0);
    let g = fref("m", "g", 0);
    let now = fref("erlang", "now", 0);

    let callees: Vec<_> = graph.direct_callees(&f).cloned().collect();
    assert!(callees.contains(&g));
    assert!(callees.contains(&now));
    assert_eq!(callees.len(), 2);
}

#[test]
fn empty_program_has_no_sccs() {
    let empty: Vec<Module> = Vec::new();
    let pg: ProgramCallGraph = build_program(empty).unwrap();
    assert!(pg.sccs().is_empty());
    assert!(pg.modules.is_empty());
    assert!(pg.unresolved_remote_calls().next().is_none());
}

#[test]
fn duplicate_module_in_program_input_surfaces_typed_error() {
    // Two `Module` values sharing a `ModuleRef` previously caused a
    // silent last-wins overwrite, making iteration order observable
    // (the scope doc declares it isn't). The builder now surfaces a
    // typed `BuildError::DuplicateModule`.
    let dup = vec![linear_chain_module(), linear_chain_module()];
    let err = build_program(dup).expect_err("duplicate module must error");
    match err {
        BuildError::DuplicateModule { module } => {
            assert_eq!(module, ModuleRef::Erlang(linear_chain_module().name));
        }
    }
}
