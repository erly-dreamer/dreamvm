//! Canonicalisation tests: `inf` must return the same Type handle as the
//! semantically-equal leaf operand, not a structurally-distinct
//! Intersection.
//!
//! The BDD apply algorithm answers is_subtype correctly even without these
//! simplifications, but callers that dispatch on `TypeKind` (pattern-match
//! on the structural view) see `Intersection([Union(...), Atom(...)])` when
//! they expect `Atom(...)`. Every consumer pays the mismatch cost; fixing it
//! once in the lattice removes it everywhere.

use rizer_types::{IntBound, IntRange, TypeCtx, ops};

// ---- (Union & Atom) where Atom absorbs one leg of the Union ----------------
//
// number() = integer() | float(). integer() = IntRange(-inf, +inf).
// 1..10    = IntRange(1, 10).
//
// number() & 1..10 is semantically 1..10 (float & 1..10 = none();
// integer() & 1..10 = 1..10). The BDD must return the same Type index as
// constructing 1..10 directly.

#[test]
fn number_intersect_range_canonicalises_to_range() {
    let ctx = TypeCtx::new();
    let num = ctx.number();
    let r110 = ctx.int_range(IntRange {
        low: IntBound::Value(1),
        high: IntBound::Value(10),
    });
    let inter = ops::inf(&ctx, num, r110);
    // Semantic sanity: mutual subtype (already passed before the fix).
    assert!(
        ops::is_subtype(&ctx, inter, r110),
        "inter should be <= r110"
    );
    assert!(
        ops::is_subtype(&ctx, r110, inter),
        "r110 should be <= inter"
    );
    // Canonicalisation: same handle, not a distinct Intersection node.
    assert_eq!(
        inter, r110,
        "inf(number(), 1..10) must canonicalise to 1..10"
    );
}

// ---- Commutativity: fix must hold in both argument orders ------------------

#[test]
fn range_intersect_number_canonicalises_to_range() {
    let ctx = TypeCtx::new();
    let num = ctx.number();
    let r110 = ctx.int_range(IntRange {
        low: IntBound::Value(1),
        high: IntBound::Value(10),
    });
    let inter = ops::inf(&ctx, r110, num);
    assert_eq!(
        inter, r110,
        "inf(1..10, number()) must canonicalise to 1..10"
    );
}

// ---- (integer() | atom()) & integer() = integer() -------------------------
//
// A union of two disjoint-kind types intersected with one of its members.

#[test]
fn union_of_kinds_intersect_member_canonicalises() {
    let ctx = TypeCtx::new();
    let int = ctx.integer();
    let at = ctx.atom_any();
    let int_or_atom = ops::sup(&ctx, int, at);
    let inter = ops::inf(&ctx, int_or_atom, int);
    assert_eq!(
        inter, int,
        "inf(integer()|atom(), integer()) must canonicalise to integer()"
    );
}

// ---- (A | B) & A where A, B same kind but disjoint -------------------------
//
// (non_neg_integer() | neg_integer_range) & non_neg_integer() = non_neg_integer().
// neg_integer = -inf..-1 (constructed as IntRange(-inf, -1)).

#[test]
fn union_same_kind_disjoint_intersect_member_canonicalises() {
    let ctx = TypeCtx::new();
    let nn = ctx.non_neg_integer(); // 0..+inf
    let neg = ctx.int_range(IntRange {
        low: IntBound::NegInf,
        high: IntBound::Value(-1),
    });
    // The union of the two disjoint sub-ranges covers integer() semantically;
    // whether the BDD represents that as a single node or a two-level union
    // is a separate canonicalisation question. We test the intersection.
    let nn_or_neg = ops::sup(&ctx, nn, neg);
    let inter = ops::inf(&ctx, nn_or_neg, nn);
    // Semantic sanity.
    assert!(ops::is_subtype(&ctx, inter, nn));
    assert!(ops::is_subtype(&ctx, nn, inter));
    // Canonicalisation: same handle.
    assert_eq!(
        inter, nn,
        "inf(non_neg|neg, non_neg) must canonicalise to non_neg_integer()"
    );
}

// ---- non_neg_integer() as a union leg (0..+inf | atom()) & 0..+inf --------

#[test]
fn union_with_foreign_kind_leg_intersect_member_canonicalises() {
    let ctx = TypeCtx::new();
    let nn = ctx.non_neg_integer();
    let at = ctx.atom_any();
    let nn_or_atom = ops::sup(&ctx, nn, at);
    let inter = ops::inf(&ctx, nn_or_atom, nn);
    assert_eq!(
        inter, nn,
        "inf(non_neg_integer()|atom(), non_neg_integer()) must be non_neg_integer()"
    );
}

// ---- Regression: distinct UserType refs are NOT pre-disjoint ---------------
//
// Two distinct `UserType` references can resolve to equal bodies (e.g.
// `file:date_time/0` is a transparent alias for `calendar:datetime/0`).
// Claiming `atom_implies_pos(UserType(A), UserType(B)) == Some(false)`
// for A != B at the atom level pre-empts body-table resolution and lets
// the new redundant-positive-atom reduction collapse intersections it
// has no business simplifying. The fix is to fall through to `None`
// (independent) and let the leaf machinery decide once bodies are
// resolved.
//
// Specifically: `is_subtype(file:date_time/0, calendar:datetime/0)` is
// asked of two distinct UserType references whose bodies make the
// subtype hold. With the bug, this returned `false` because the atom
// layer reported disjointness without consulting the body table.

#[test]
fn distinct_user_type_refs_resolve_through_body_table() {
    let ctx = TypeCtx::new();

    let cal_dt_ref = rizer_symbols::TypeRef::new(
        rizer_symbols::ModuleRef::Erlang("calendar".parse().unwrap()),
        "datetime".parse().unwrap(),
        0,
    );
    let file_dt_ref = rizer_symbols::TypeRef::new(
        rizer_symbols::ModuleRef::Erlang("file".parse().unwrap()),
        "date_time".parse().unwrap(),
        0,
    );

    let cal_dt = ctx.user_type(cal_dt_ref.clone(), vec![]);
    let file_dt = ctx.user_type(file_dt_ref.clone(), vec![]);

    // file:date_time/0 aliases calendar:datetime/0 (its body IS the
    // calendar:datetime/0 user-type reference, one-step transparent alias).
    ctx.define_body(&file_dt_ref, 0, cal_dt);
    // calendar:datetime/0 has a concrete body (tuple_any() stands in
    // for the real {date(), time()} shape).
    let tup_any = ctx.tuple_any();
    ctx.define_body(&cal_dt_ref, 0, tup_any);

    assert!(
        ops::is_subtype(&ctx, file_dt, cal_dt),
        "distinct UserType refs whose bodies make the subtype hold must \
         resolve through the body table, not be pre-disjoint at the atom level"
    );
}
