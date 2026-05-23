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

// ---- Targeted: UserType `mk_branch` reductions don't pre-empt body table ---
//
// Tighter sentinel for the regression fixed in ee3d50e: the new
// redundant-positive-atom reduction in mk_branch (9424b67) calls
// positive_chain_disjoint_from_atom, which consumes atom_implies_pos.
// When two distinct UserType atoms were treated as `Some(false)`
// (disjoint), the reduction wrongly dropped a `~UserType(B)` guard
// from `UserType(A) AND ~UserType(B)`, collapsing the BDD to True.
// The body-table substitution path then read back the wrong shape and
// the integration-level subtype query in the sibling test above failed.
//
// This test builds the exact lattice-level shape the reduction
// inspects, without going through is_subtype or body resolution. The
// constructed BDD must NOT collapse to True; the two UserType atoms
// must remain independent at the atom level.

#[test]
fn distinct_user_type_atoms_are_not_disjoint_in_lattice() {
    let ctx = TypeCtx::new();

    let r_a = rizer_symbols::TypeRef::new(
        rizer_symbols::ModuleRef::Erlang("mod_a".parse().unwrap()),
        "t".parse().unwrap(),
        0,
    );
    let r_b = rizer_symbols::TypeRef::new(
        rizer_symbols::ModuleRef::Erlang("mod_b".parse().unwrap()),
        "t".parse().unwrap(),
        0,
    );
    let a = ctx.user_type(r_a, vec![]);
    let b = ctx.user_type(r_b, vec![]);

    // a AND NOT b: without body-table substitution, the lattice cannot
    // prove this is empty (the two user-types could alias). The result
    // must not collapse to `none()` (False) -- which is what the bug
    // would have produced via the wrong `Some(false)` reduction path.
    let not_b = ops::negate(&ctx, b);
    let inter = ops::inf(&ctx, a, not_b);
    assert_ne!(
        inter,
        ctx.none(),
        "(UserType(A) & ~UserType(B)) must not collapse to none() at the \
         atom level when A != B; bodies could alias"
    );

    // Symmetric: a AND b also must not collapse to none() (or any() --
    // they could alias, or be disjoint; the lattice cannot decide).
    let inter2 = ops::inf(&ctx, a, b);
    // No assertion on inter2's exact value -- the contract is just that
    // it remains an open question for the leaf machinery to decide.
    let _ = inter2;
}
