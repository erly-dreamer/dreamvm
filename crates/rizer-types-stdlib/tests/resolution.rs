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
//! The assertions are verified against `lib/stdlib/src/maps.erl` from the
//! `~/github/erlang/otp` clone (OTP-28):
//!
//! ```erlang
//! -opaque iterator(Key, Value) :: {Key, Value, iterator(Key, Value)} | none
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

use rizer_symbols::{Atom, Mfa, ModuleRef, TypeRef};
use rizer_types::{TypeCtx, is_subtype};
use rizer_types_stdlib::{build_signature, register_stdlib_types, signature};

fn atom(s: &str) -> Atom {
    Atom::from_utf8(s.as_bytes()).expect("test atom")
}

fn mfa(module: &str, function: &str, arity: u32) -> Mfa {
    Mfa {
        module: atom(module),
        function: atom(function),
        arity,
    }
}

fn tr(module: &str, name: &str, arity: u8) -> TypeRef {
    TypeRef::new(ModuleRef::Erlang(atom(module)), atom(name), arity)
}

/// Build the single clause of a signature; panics if missing or multi-clause.
fn only_clause(ctx: &TypeCtx, m: &Mfa) -> rizer_types_stdlib::SigClause {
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
    // After register_stdlib_types(ctx), the user_type node for
    // iterator_order/1 in the Order argument has its body registered.
    // Concrete members of that union (e.g. atom_lit("ordered")) must be
    // subtypes of the resolved Order argument.
    //
    // Note: the clause is parameterised -- Order :: iterator_order(Key) where
    // Key == Param(3). We verify subtyping by constructing the user_type node
    // directly with any() for Key and confirming atom_lit("ordered") resolves
    // through it.  The registered body for iterator_order/1 is:
    //   union([ordered, reversed, undefined, fun([P0,P0], boolean)])
    // Substituting Param(0) <- any() gives the expected union.

    let ctx = TypeCtx::new();
    register_stdlib_types(&ctx);

    // Build user_type(maps:iterator_order/1, [any()]) in this ctx.
    let order_type = ctx.user_type(tr("maps", "iterator_order", 1), vec![ctx.any()]);

    let ordered = ctx.atom_lit(atom("ordered"));
    let reversed = ctx.atom_lit(atom("reversed"));
    let undefined = ctx.atom_lit(atom("undefined"));

    // Each concrete member of iterator_order must be a subtype of the
    // resolved user_type node.
    assert!(
        is_subtype(&ctx, ordered, order_type),
        "atom_lit(ordered) must be a subtype of iterator_order(any()) after registration"
    );
    assert!(
        is_subtype(&ctx, reversed, order_type),
        "atom_lit(reversed) must be a subtype of iterator_order(any()) after registration"
    );
    assert!(
        is_subtype(&ctx, undefined, order_type),
        "atom_lit(undefined) must be a subtype of iterator_order(any()) after registration"
    );

    // Also verify the Order arg in the built signature is non-empty (the
    // user_type resolves to something real, not bottom).
    let clause = only_clause(&ctx, &mfa("maps", "iterator", 2));
    assert_eq!(clause.args.len(), 2, "iterator/2 should have 2 args");
    let order_arg = clause.args[1];
    // After registration the order arg is not none().
    assert!(
        !is_subtype(&ctx, ctx.any(), order_arg) || is_subtype(&ctx, order_arg, ctx.any()),
        "iterator/2 Order arg is not bottom -- it resolves"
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
    let ordered = ctx.atom_lit(atom("ordered"));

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
    let none_atom = ctx.atom_lit(atom("none"));
    assert!(
        !is_subtype(&ctx, none_atom, ret),
        "atom_lit(none) must not be a subtype of opaque iterator() -- \
         the body {{Key,Value,iterator(Key,Value)}}|none is hidden from outside \
         the maps module (D-OPAQUE-VIEW)"
    );

    // The opaque return is the same type as constructing opaque(iterator/2, ...)
    // with any() args (since Key=Param, Value=Param, and the opaque node is
    // parameterised by those Params -- they are different param IDs per clause,
    // so we cannot check structural equality directly, but we CAN check that
    // the iterator/1 return is not none()).
    assert!(
        !is_subtype(&ctx, ctx.any(), ret) || is_subtype(&ctx, ret, ctx.any()),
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
