//! D-OPAQUE-VIEW and parameter-substitution integration tests.
//!
//! A module sees its own opaque types transparently (in-module view); an
//! outside module sees them nominally (distinct opaque identities are
//! disjoint, and an opaque is not a subtype of its underlying body). User-
//! type bodies with parameters instantiate by position.

use erly_symbols::{Atom, ModuleRef, TypeRef};
use erly_types::{
    AtomKind, TypeCtx, TypeKind, ops, substitute_in_module_opaques, substitute_params_at_indices,
};

fn erlang_module(name: &str) -> ModuleRef {
    ModuleRef::Erlang(Atom::known(name))
}

fn type_ref(module: &str, name: &str, arity: u32) -> TypeRef {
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
fn opaque_meet_preserves_both_views() {
    let ctx = TypeCtx::new();
    let a = type_ref("m", "a", 0);
    let b = type_ref("m", "b", 0);
    ctx.define_opaque_body(&a, 0, ctx.integer());
    ctx.define_opaque_body(&b, 0, ctx.integer());
    let meet = ctx.intersection_pair(ctx.opaque(a, vec![]), ctx.opaque(b, vec![]));
    assert!(ops::is_empty(&ctx, meet));
    assert!(!ops::is_empty_in(&ctx, meet, Some(&erlang_module("m"))));
}

#[test]
fn concrete_guard_survives_parameter_binding() {
    let ctx = TypeCtx::new();
    let int = ctx.integer();
    let meet = ctx.intersection_pair(int, ctx.param(0));
    assert_eq!(substitute_params_at_indices(&ctx, meet, &[int]), int);
    assert!(ops::is_empty(
        &ctx,
        substitute_params_at_indices(&ctx, meet, &[ctx.atom_any()])
    ));
}

#[test]
fn function_substitution_normalizes_top_range() {
    let ctx = TypeCtx::new();
    let generic = ctx.function_any_arity(ctx.param(0));
    assert_eq!(
        substitute_params_at_indices(&ctx, generic, &[ctx.any()]),
        ctx.function_any()
    );

    let r = type_ref("m", "result", 0);
    ctx.define_opaque_body(&r, 0, ctx.any());
    let function = ctx.function_any_arity(ctx.opaque(r, vec![]));
    assert_eq!(
        substitute_in_module_opaques(&ctx, function, &erlang_module("m")),
        ctx.function_any()
    );
}

#[test]
fn opaque_projection_distinguishes_nested_applications() {
    let ctx = TypeCtx::new();
    let r = type_ref("m", "identity", 1);
    ctx.define_opaque_body(&r, 1, ctx.param(0));
    let int = ctx.integer();
    let nested = ctx.opaque(r.clone(), vec![ctx.opaque(r, vec![int])]);
    assert_eq!(
        substitute_in_module_opaques(&ctx, nested, &erlang_module("m")),
        int
    );
}

#[test]
fn opaque_projection_shares_one_expansion_budget_across_siblings() {
    let ctx = TypeCtx::new();
    let int = ctx.integer();
    let leaf = type_ref("m", "leaf", 0);
    ctx.define_opaque_body(&leaf, 0, int);
    let leaf = ctx.opaque(leaf, vec![]);
    let mut deep = leaf;
    for i in 0..32 {
        let r = type_ref("m", &format!("alias_{i}"), 0);
        ctx.define_opaque_body(&r, 0, deep);
        deep = ctx.opaque(r, vec![]);
    }
    let module = erlang_module("m");
    assert_eq!(
        substitute_in_module_opaques(&ctx, ctx.tuple(vec![deep, leaf]), &module),
        ctx.tuple(vec![leaf, leaf])
    );
    assert_eq!(substitute_in_module_opaques(&ctx, leaf, &module), int);
}

#[test]
fn opaque_projection_bounds_branching_recursive_applications() {
    let ctx = TypeCtx::new();
    let module = erlang_module("m");
    let name = type_ref("m", "t", 1);
    let apply = |arg| ctx.opaque(name.clone(), vec![arg]);

    // -opaque t(A) :: A | {t({A}), t([A])}.
    let param = ctx.param(0);
    let body = ctx.union_pair(
        param,
        ctx.tuple(vec![
            apply(ctx.tuple(vec![param])),
            apply(ctx.proper_list(param)),
        ]),
    );
    ctx.define_opaque_body(&name, 1, body);

    let arg = ctx.integer();
    let projected = substitute_in_module_opaques(&ctx, apply(arg), &module);
    let TypeKind::Union(members) = ctx.kind(projected) else {
        panic!("expected the base case and recursive tuple");
    };
    assert!(members.contains(&arg));
    let left = apply(ctx.tuple(vec![arg]));
    let right = apply(ctx.proper_list(arg));
    assert!(members.iter().any(|&member| {
        matches!(
            ctx.kind(member),
            TypeKind::Atom(AtomKind::Tuple(fields))
                if fields.len() == 2 && (fields[0] == left || fields[1] == right)
        )
    }));
}

#[test]
fn opaque_projection_preserves_available_arguments_of_missing_body() {
    let ctx = TypeCtx::new();
    let available = type_ref("m", "available", 0);
    let missing = type_ref("m", "missing", 1);
    let int = ctx.integer();
    ctx.define_opaque_body(&available, 0, int);
    let nested = ctx.opaque(missing.clone(), vec![ctx.opaque(available, vec![])]);
    assert_eq!(
        substitute_in_module_opaques(&ctx, nested, &erlang_module("m")),
        ctx.opaque(missing, vec![int])
    );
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

    // Decided subtype resolution on chain itself: proving the instantiated
    // base tuple a subtype of the alias resolves the negative-side
    // UserType body, substitutes the arguments [integer(), atom()], and
    // complements it, collapsing the line to the empty BDD. A body-table
    // lookup failure would skip the negative UserType and leave the line
    // satisfiable (false), so this cannot be satisfied by the
    // conservative fallback that also satisfies the bare nonemptiness
    // above. Deep parameter-position mismatch on the cyclic body stays
    // conservative; that side is pinned by the non-recursive
    // `parametric_user_type_substitutes_argument` above.
    let base_tuple = ctx.tuple(vec![ctx.integer(), ctx.atom_any()]);
    assert!(
        ops::is_subtype(&ctx, base_tuple, chain),
        "the instantiated base tuple is a subtype of the recursive alias"
    );

    // Contrast control: a pure self-cycle body (no concrete disjunct)
    // resolves empty through the optimistic assumption cut, while the base
    // case above keeps the type non-empty. Its subtype query stays false:
    // the negative side resolves to the cycle's own atom handle, whose
    // complement does not cancel within the walk, leaving the conservative
    // not-subtype. The pair shows the base-case disjunct is what the
    // positive witnesses rest on, not a uniform conservative answer.
    let pure_r = type_ref("m", "pure_chain", 2);
    let pure_recursive = ctx.user_type(pure_r.clone(), vec![ctx.param(0), ctx.param(1)]);
    ctx.define_body(&pure_r, 2, pure_recursive);
    let pure = ctx.user_type(pure_r, vec![ctx.integer(), ctx.atom_any()]);
    assert!(
        ops::is_empty(&ctx, pure),
        "a pure self-cycle body resolves empty via the assumption cut"
    );
    let pure_base = ctx.tuple(vec![ctx.integer(), ctx.atom_any()]);
    assert!(
        !ops::is_subtype(&ctx, pure_base, pure),
        "the pure self-cycle decides no concrete base subtype"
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
