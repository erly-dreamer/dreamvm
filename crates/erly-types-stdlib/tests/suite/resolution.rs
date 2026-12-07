//! Type-reference resolution tests for the stdlib corpus.
//!
//! These tests cover the two type-reference emission paths introduced in the
//! maps fan-out:
//!
//! 1. **Transparent alias resolution** (`maps:iterator/2` references
//!    `iterator_order(Key)`, a transparent local `-type`): after
//!    `register_stdlib_types` the reference resolves through its body and
//!    concrete members (`ordered`, `reversed`, `undefined`) become subtypes
//!    of the `Order` argument.
//!
//! 2. **Opaque nominal isolation** (`maps:iterator/1` returns an
//!    `iterator(Key, Value)`, a local `-opaque`): outside the defining
//!    module the opaque is nominal -- it is not a subtype of concrete atom
//!    types, and concrete atom types are not subtypes of it (D-OPAQUE-VIEW).
//!
//! The assertions are verified against OTP `lib/stdlib/src/maps.erl` (OTP 29):
//!
//! ```erlang
//! %% iterator/2's body has further improper-list branches, elided here;
//! %% it is hidden by D-OPAQUE-VIEW in every context these tests exercise.
//! -opaque iterator(Key, Value) :: {Key, Value, iterator(Key, Value)} | none | ...
//! -type iterator() :: iterator(term(), term()).
//! -type iterator_order(Key) :: undefined | ordered | reversed
//!     | fun((Key, Key) -> boolean()).
//! -type iterator_order() :: iterator_order(term()).
//!
//! -spec iterator(Map) -> Iterator when
//!     Map :: #{Key => Value}, Iterator :: iterator(Key, Value).
//! -spec iterator(Map, Order) -> Iterator when
//!     Map :: #{Key => Value}, Order :: iterator_order(Key),
//!     Iterator :: iterator(Key, Value).
//! ```

use erly_symbols::{Atom, Mfa, ModuleRef, TypeRef};
use erly_types::{AtomKind, TypeCtx, TypeKind, is_subtype};
use erly_types_stdlib::{build_signature, register_stdlib_types, signature};

fn mfa(module: &str, function: &str, arity: u32) -> Mfa {
    Mfa {
        module: Atom::known(module),
        function: Atom::known(function),
        arity,
    }
}

fn tr(module: &str, name: &str, arity: u32) -> TypeRef {
    TypeRef::new(
        ModuleRef::Erlang(Atom::known(module)),
        Atom::known(name),
        arity,
    )
}

/// Build the single clause of a signature; panics if missing or multi-clause.
fn only_clause(ctx: &TypeCtx, m: &Mfa) -> erly_types_stdlib::SigClause {
    let sig = build_signature(ctx, m).unwrap_or_else(|| panic!("{m} should resolve"));
    assert_eq!(sig.clauses.len(), 1, "{m} should be single-clause");
    sig.clauses.into_iter().next().unwrap()
}

// ---------------------------------------------------------------------------
// maps signatures resolve
// ---------------------------------------------------------------------------

#[test]
fn maps_signatures_resolve() {
    // Spot-check a few maps signatures to ensure the module was added.
    let ctx = TypeCtx::new();
    register_stdlib_types(&ctx);
    for m in [
        mfa("maps", "keys", 1),
        mfa("maps", "values", 1),
        mfa("maps", "size", 1),
        mfa("maps", "iterator", 1),
        mfa("maps", "iterator", 2),
        mfa("maps", "next", 1),
    ] {
        assert!(signature(&m).is_some(), "{m} should resolve to a builder");
    }
}

// ---------------------------------------------------------------------------
// Transparent alias resolution (iterator_order)
// ---------------------------------------------------------------------------

#[test]
fn maps_iterator_2_order_arg_resolves_through_transparent_alias() {
    // -spec iterator(Map, Order) -> Iterator when
    //     Map :: #{Key => Value},
    //     Order :: iterator_order(Key),  -- transparent -type
    //     Iterator :: iterator(Key, Value).
    //
    // iterator_order(Key) :: undefined | ordered | reversed
    //     | fun((Key, Key) -> boolean()).
    //
    // After register_stdlib_types(ctx), the Order argument's user_type
    // node resolves through its registered body, its Key slot is the
    // same Param as the input map's key rest, and the return's opaque
    // slots are (Key, Value) in order.

    let ctx = TypeCtx::new();
    register_stdlib_types(&ctx);

    let clause = only_clause(&ctx, &mfa("maps", "iterator", 2));
    assert_eq!(clause.args.len(), 2, "iterator/2 should have 2 args");

    // (Key, Value) come from the input map's rest pair.
    let TypeKind::Atom(AtomKind::Map(map_shape)) = ctx.kind(clause.args[0]) else {
        panic!("iterator/2 Map arg should be a map node");
    };
    let Some((key, value)) = map_shape.rest else {
        panic!("iterator/2 Map arg should carry a (Key, Value) rest pair");
    };

    // Identity: the Order arg is the user_type node for
    // maps:iterator_order/1 applied to exactly the map's Key param.
    let order_arg = clause.args[1];
    let TypeKind::Atom(AtomKind::UserType(order_ref, order_args)) = ctx.kind(order_arg) else {
        panic!("iterator/2 Order arg should be a user_type node");
    };
    assert_eq!(order_ref, tr("maps", "iterator_order", 1));
    assert_eq!(
        order_args.as_slice(),
        &[key],
        "Order must apply to the map's Key param, not another param"
    );

    // Membership: each concrete iterator_order member is a subtype of
    // the built Order argument after registration.
    for member in ["ordered", "reversed", "undefined"] {
        assert!(
            is_subtype(&ctx, ctx.atom_lit(Atom::known(member)), order_arg),
            "atom_lit({member}) must be a subtype of the built Order argument"
        );
    }
    // After registration the order arg is not none() (bottom): the
    // user_type resolves to a real, inhabited type.
    assert!(
        !is_subtype(&ctx, order_arg, ctx.none()),
        "iterator/2 Order arg is not bottom -- it resolves"
    );

    // The return's opaque slots are exactly (Key, Value) from the map.
    let TypeKind::Atom(AtomKind::Opaque(ret_ref, ret_args)) = ctx.kind(clause.ret) else {
        panic!("iterator/2 return should be an opaque node");
    };
    assert_eq!(ret_ref, tr("maps", "iterator", 2));
    assert_eq!(
        ret_args.as_slice(),
        &[key, value],
        "iterator/2 return slots must be (Key, Value) in order"
    );
}

#[test]
fn transparent_alias_body_not_registered_before_call() {
    // Without register_stdlib_types, the user_type for iterator_order/1 has
    // no body registered. atom_lit("ordered") is NOT provably a subtype of
    // the unresolved reference -- it is treated as a foreign nominal type.
    // This is the contrast to the registration test above.
    let ctx = TypeCtx::new();
    // Do NOT call register_stdlib_types.

    let order_type = ctx.user_type(tr("maps", "iterator_order", 1), vec![ctx.any()]);
    let ordered = ctx.atom_lit(Atom::known("ordered"));

    assert!(
        !is_subtype(&ctx, ordered, order_type),
        "without register_stdlib_types, atom_lit(ordered) must NOT be a subtype \
         of the unresolved user_type(iterator_order/1, [any()])"
    );
}

// ---------------------------------------------------------------------------
// Opaque nominal isolation (iterator)
// ---------------------------------------------------------------------------

#[test]
fn maps_iterator_return_is_nominal_opaque() {
    // -spec iterator(Map) -> Iterator when
    //     Map :: #{Key => Value}, Iterator :: iterator(Key, Value).
    //
    // iterator(Key, Value) is declared -opaque. Outside the defining module,
    // opaque types are nominal (D-OPAQUE-VIEW): they are disjoint from
    // concrete atom types and from each other's bodies.
    //
    // Checks:
    // 1. The return type is NOT a subtype of atom_any() (opaque is not an atom).
    // 2. atom_lit("none") is NOT a subtype of the opaque return (the atom
    //    `none` is in the hidden body, but from outside the module, the body
    //    is not visible).
    // 3. The return type IS the opaque node itself (same as directly
    //    constructing ctx.opaque(iterator/2, ...)).

    let ctx = TypeCtx::new();
    register_stdlib_types(&ctx);

    let clause = only_clause(&ctx, &mfa("maps", "iterator", 1));
    let ret = clause.ret;

    // The opaque return is not a subtype of atom_any().
    assert!(
        !is_subtype(&ctx, ret, ctx.atom_any()),
        "iterator/1 return (opaque) must not be a subtype of atom_any() -- \
         opaque is nominal outside its defining module (D-OPAQUE-VIEW)"
    );

    // A concrete atom is not a subtype of the opaque return.
    let none_atom = ctx.atom_lit(Atom::known("none"));
    assert!(
        !is_subtype(&ctx, none_atom, ret),
        "atom_lit(none) must not be a subtype of opaque iterator() -- \
         the body (a tuple/none/improper-list union) is hidden from outside \
         the maps module (D-OPAQUE-VIEW)"
    );

    // (Key, Value) come from the input map's rest pair.
    let TypeKind::Atom(AtomKind::Map(map_shape)) = ctx.kind(clause.args[0]) else {
        panic!("iterator/1 Map arg should be a map node");
    };
    let Some((key, value)) = map_shape.rest else {
        panic!("iterator/1 Map arg should carry a (Key, Value) rest pair");
    };

    // Identity: the return is exactly the opaque node for
    // maps:iterator/2 applied to (Key, Value) in order, not some other
    // opaque identity or an unfolded body.
    let TypeKind::Atom(AtomKind::Opaque(iter_ref, iter_args)) = ctx.kind(ret) else {
        panic!("iterator/1 return should be an opaque node");
    };
    assert_eq!(iter_ref, tr("maps", "iterator", 2));
    assert_eq!(
        iter_args.as_slice(),
        &[key, value],
        "iterator/1 return slots must be (Key, Value) in order"
    );

    // The return is inhabited (not bottom).
    assert!(
        !is_subtype(&ctx, ret, ctx.none()),
        "opaque iterator() return type is not bottom"
    );
}

#[test]
fn maps_iterator_return_is_distinct_from_other_opaques() {
    // Two different opaque types are disjoint (D-OPAQUE-VIEW): they cannot
    // be subtypes of each other. Construct a second opaque with a different
    // TypeRef and verify mutual non-subtype.
    let ctx = TypeCtx::new();
    register_stdlib_types(&ctx);

    let clause = only_clause(&ctx, &mfa("maps", "iterator", 1));
    let real_iter = clause.ret; // opaque(maps:iterator/2, ...)

    // A fabricated opaque with a different identity.
    let fake_iter = ctx.opaque(tr("maps", "not_an_iterator", 2), vec![ctx.any(), ctx.any()]);

    assert!(
        !is_subtype(&ctx, real_iter, fake_iter),
        "opaque iterator/2 must not be a subtype of a different opaque identity"
    );
    assert!(
        !is_subtype(&ctx, fake_iter, real_iter),
        "a different opaque identity must not be a subtype of opaque iterator/2"
    );
}
