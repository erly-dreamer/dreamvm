//! D-OPAQUE-VIEW and parameter-substitution integration tests.
//!
//! A module sees its own opaque types transparently (in-module view); an
//! outside module sees them nominally (distinct opaque identities are
//! disjoint, and an opaque is not a subtype of its underlying body). User-
//! type bodies with parameters instantiate by position.

use erly_symbols::{Atom, ModuleRef, TypeRef};
use erly_types::{TypeCtx, ops};

fn erlang_module(name: &str) -> ModuleRef {
    ModuleRef::Erlang(Atom::known(name))
}

fn type_ref(module: &str, name: &str, arity: u8) -> TypeRef {
    TypeRef::new(erlang_module(module), Atom::known(name), arity)
}

#[test]
fn opaque_is_nominal_outside_defining_module() {
    let ctx = TypeCtx::new();
    // -opaque queue() :: list().  Defined in module `queue`.
    let r = type_ref("queue", "queue", 0);
    let body = ctx.proper_list(ctx.any());
    ctx.define_opaque_body(&r, 0, body);

    let opaque = ctx.opaque(r, vec![]);
    let list = ctx.proper_list(ctx.any());

    // Outside the defining module the opaque is nominal: it is NOT a
    // subtype of its underlying list body.
    assert!(!ops::is_subtype(&ctx, opaque, list));
    // And the opaque is not empty as a nominal value.
    assert!(!ops::is_empty(&ctx, opaque));
}

#[test]
fn opaque_is_transparent_inside_defining_module() {
    let ctx = TypeCtx::new();
    // -opaque token() :: atom().  Defined in module `auth`.
    let r = type_ref("auth", "token", 0);
    let body = ctx.atom_any();
    ctx.define_opaque_body(&r, 0, body);

    let opaque = ctx.opaque(r, vec![]);
    let atom_any = ctx.atom_any();
    let auth = erlang_module("auth");

    // Inside the defining module the opaque is transparent: it equals its
    // atom() body, so `token() <: atom()` and `atom() <: token()`.
    assert!(ops::is_subtype_in(&ctx, opaque, atom_any, Some(&auth)));
    assert!(ops::is_subtype_in(&ctx, atom_any, opaque, Some(&auth)));
}

#[test]
fn distinct_opaques_are_disjoint_outside() {
    let ctx = TypeCtx::new();
    let a = ctx.opaque(type_ref("m", "a", 0), vec![]);
    let b = ctx.opaque(type_ref("m", "b", 0), vec![]);
    let inter = ops::inf(&ctx, a, b);
    assert!(ops::is_empty(&ctx, inter), "distinct opaques are disjoint");
}

#[test]
fn user_type_body_resolves_for_emptiness() {
    let ctx = TypeCtx::new();
    // -type t() :: integer().  t() & atom() is empty.
    let r = type_ref("m", "t", 0);
    let int = ctx.integer();
    ctx.define_body(&r, 0, int);

    let user = ctx.user_type(r, vec![]);
    let atom_any = ctx.atom_any();
    let inter = ops::inf(&ctx, user, atom_any);
    assert!(
        ops::is_empty(&ctx, inter),
        "t()=integer() intersected with atom() is empty via body resolution"
    );
}

#[test]
fn parametric_user_type_substitutes_argument() {
    let ctx = TypeCtx::new();
    // -type box(X) :: {box, X}.  box(integer()) & {box, atom()} is empty.
    let r = type_ref("m", "box", 1);
    let param = ctx.param(0);
    let tag = ctx.atom_lit(Atom::known("box"));
    let body = ctx.tuple(vec![tag, param]);
    ctx.define_body(&r, 1, body);

    let int = ctx.integer();
    let box_int = ctx.user_type(r, vec![int]);

    // box(integer()) is non-empty.
    assert!(!ops::is_empty(&ctx, box_int));

    // box(integer()) intersected with {box, atom()} is empty: the second
    // component integer() & atom() is empty.
    let tag2 = ctx.atom_lit(Atom::known("box"));
    let atom_any = ctx.atom_any();
    let other = ctx.tuple(vec![tag2, atom_any]);
    let inter = ops::inf(&ctx, box_int, other);
    assert!(
        ops::is_empty(&ctx, inter),
        "box(integer()) & {{box, atom()}} is empty"
    );
}

#[test]
fn recursive_parameterized_user_type_keeps_concrete_base_case() {
    let ctx = TypeCtx::new();
    // -type chain(A, B) :: {A, B} | chain(A, B).
    let r = type_ref("m", "chain", 2);
    let params = vec![ctx.param(0), ctx.param(1)];
    let base = ctx.tuple(params.clone());
    let recursive = ctx.user_type(r.clone(), params);
    ctx.define_body(&r, 2, ctx.union(vec![base, recursive]));

    let chain = ctx.user_type(r, vec![ctx.integer(), ctx.atom_any()]);
    assert!(
        !ops::is_empty(&ctx, chain),
        "recursive alias retains its concrete parameterized base case"
    );
}

#[test]
fn parametric_opaque_keeps_inside_and_outside_views() {
    let ctx = TypeCtx::new();
    // -opaque pair(A, B) :: {A, B}.
    let r = type_ref("pairing", "pair", 2);
    let body = ctx.tuple(vec![ctx.param(0), ctx.param(1)]);
    ctx.define_opaque_body(&r, 2, body);
    let instantiated = ctx.opaque(r, vec![ctx.integer(), ctx.atom_any()]);
    let concrete = ctx.tuple(vec![ctx.integer(), ctx.atom_any()]);
    let pairing = erlang_module("pairing");

    assert!(ops::is_subtype_in(
        &ctx,
        instantiated,
        concrete,
        Some(&pairing)
    ));
    assert!(
        !ops::is_subtype(&ctx, instantiated, concrete),
        "outside the defining module the parameterized opaque stays nominal"
    );
}

#[test]
fn substitute_params_public_api_instantiates_body() {
    let ctx = TypeCtx::new();
    // body: Param(0) ; substituting Param(0) := integer() yields integer().
    let param = ctx.param(0);
    let int = ctx.integer();
    let subst: std::collections::HashMap<_, _> =
        [(erly_types::ParamId(0), int)].into_iter().collect();
    let instantiated = erly_types::substitute_params(&ctx, param, &subst);
    assert_eq!(instantiated, int, "Param(0) := integer() yields integer()");
}

#[test]
fn empty_parameter_substitutions_are_identity_operations() {
    let ctx = TypeCtx::new();
    let body = ctx.tuple(vec![ctx.param(0), ctx.proper_list(ctx.param(1))]);
    let empty = std::collections::HashMap::new();

    assert_eq!(erly_types::substitute_params(&ctx, body, &empty), body);
    assert_eq!(
        erly_types::substitute_params_at_indices(&ctx, body, &[]),
        body
    );
}
