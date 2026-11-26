//! Regression tests for `bdd::view` kind reconstruction.
//!
//! `derive_kind` once looped on negation-of-union shapes because the
//! canonical hash-consed BDD recomposed via `bdd_and(neg_atom, _)` returns
//! the original `Type` back, sending `to_kind` into infinite recursion.
//! The fix recognises the two missing corner patterns directly:
//!
//! - `Branch { atom, False, rest }` -> `Intersection([rest, ~atom])`
//! - `Branch { atom, rest, True }`  -> `Union([rest, ~atom])`
//!
//! exhausting the four True/False corners so the general fall-through only
//! fires when both sub-trees are non-leaf -- in which case `bdd_and`
//! strictly reduces the BDD size and recursion terminates.

use erly_types::{TypeCtx, TypeKind};

fn atom(s: &str) -> erly_symbols::Atom {
    s.parse().unwrap()
}

#[test]
fn negation_of_union_does_not_loop_in_kind_view() {
    let ctx = TypeCtx::new();
    let foo = ctx.atom_lit(atom("foo"));
    let bar = ctx.atom_lit(atom("bar"));
    let union = ctx.union(vec![foo, bar]);
    let neg_union = ctx.negation(union);
    let kind = ctx.kind(neg_union);
    // The contract is that kind() terminates with a composite shape, not a
    // specific arm (the BDD canonical form influences which fires).
    match kind {
        TypeKind::Any | TypeKind::None | TypeKind::Atom(_) => {
            panic!("expected a composite kind for `not (foo | bar)`, got {kind:?}");
        }
        TypeKind::Union(_) | TypeKind::Intersection(_) | TypeKind::Negation(_) => {}
    }
}

#[test]
fn negation_of_three_way_union_does_not_loop() {
    let ctx = TypeCtx::new();
    let foo = ctx.atom_lit(atom("foo"));
    let bar = ctx.atom_lit(atom("bar"));
    let baz = ctx.atom_lit(atom("baz"));
    let union = ctx.union(vec![foo, bar, baz]);
    let neg = ctx.negation(union);
    let _ = ctx.kind(neg);
}

#[test]
fn negation_of_intersection_does_not_loop() {
    let ctx = TypeCtx::new();
    // Two distinct user types with no bodies registered: their
    // intersection is a genuine compound (the lattice cannot decide
    // disjointness), so negating it exercises the compound branch of kind
    // reconstruction that once looped instead of reducing to a terminal.
    let r_a = erly_symbols::TypeRef::new(
        erly_symbols::ModuleRef::Erlang("mod_a".parse().unwrap()),
        "t".parse().unwrap(),
        0,
    );
    let r_b = erly_symbols::TypeRef::new(
        erly_symbols::ModuleRef::Erlang("mod_b".parse().unwrap()),
        "t".parse().unwrap(),
        0,
    );
    let a = ctx.user_type(r_a, vec![]);
    let b = ctx.user_type(r_b, vec![]);
    let inter = ctx.intersection(vec![a, b]);
    // The operand under test must actually be compound: neither terminal.
    assert_ne!(inter, ctx.none(), "a & b must not collapse to none()");
    assert_ne!(inter, ctx.any(), "a & b must not collapse to any()");
    let neg = ctx.negation(inter);
    let kind = ctx.kind(neg);
    assert!(
        !matches!(kind, TypeKind::Any | TypeKind::None),
        "expected a composite kind for `not (a & b)`, got {kind:?}"
    );
}

#[test]
fn nested_negation_of_union_does_not_loop() {
    let ctx = TypeCtx::new();
    let foo = ctx.atom_lit(atom("foo"));
    let bar = ctx.atom_lit(atom("bar"));
    let baz = ctx.atom_lit(atom("baz"));
    let qux = ctx.atom_lit(atom("qux"));
    let left = ctx.union(vec![foo, bar]);
    let right = ctx.union(vec![baz, qux]);
    let outer = ctx.union(vec![left, right]);
    let neg = ctx.negation(outer);
    let _ = ctx.kind(neg);
}

#[test]
fn double_negation_of_union_does_not_loop() {
    let ctx = TypeCtx::new();
    let foo = ctx.atom_lit(atom("foo"));
    let bar = ctx.atom_lit(atom("bar"));
    let union = ctx.union(vec![foo, bar]);
    let dn = ctx.negation(ctx.negation(union));
    let _ = ctx.kind(dn);
}
