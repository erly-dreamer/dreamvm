//! Property-based tests for the type lattice algebra -- the correctness
//! spine in place of an OTP differential oracle (ADR 0008 N/A; the lattice
//! is our own analysis construct). Each property is one invariant the
//! algebra must satisfy under union (`sup`), intersection (`inf`), and
//! negation; proptest's shrinker narrows on any small failing input.
//!
//! Covered: `is_empty(none())` / `!is_empty(any())`; `is_subtype`
//! reflexivity + `none() <: t <: any()`; subtype transitivity; `sup` /
//! `inf` commutativity, associativity, and idempotence; identity /
//! annihilation laws; double-negation involution; `a <: b iff
//! is_empty(a & ~b)`; `is_empty(t) iff is_subtype(t, none())`; union /
//! intersection absorption (same-operation and cross-operation); De
//! Morgan over both union and intersection.
//!
//! Limits (deliberate, for a seconds-not-minutes harness): no Param /
//! UserType / Opaque generation (those need a populated body table,
//! exercised by tests/opaque_view.rs); bounded depth / children / integer
//! window / atom alphabet; the Frisch tally's conservative proper-subset
//! short-circuits are tolerated because both sides of every equivalence
//! see the same approximation.
//!
//! # Case counts and the deep-stress mode
//!
//! The default case count is `PROPTEST_CASES` (4096). This was chosen as
//! the highest count that keeps the full suite under ~5 s wall-clock on a
//! typical dev machine (measured at ~3.5 s), while covering the
//! combinatorially-rich region where two ImproperList soundness bugs were
//! only found at 2000-10000 cases -- a 64-case config would have missed
//! both.
//!
//! For periodic deep coverage (e.g. nightly CI or a manual audit run),
//! set `ERLY_TYPES_PROPTEST_CASES` to any u32. When the env var is present
//! and parses cleanly, it overrides the compiled-in default. Example:
//!
//! ```text
//! ERLY_TYPES_PROPTEST_CASES=20000 cargo test -p erly-types --test lattice_proptest
//! ```

use erly_types::{IntBound, IntRange, MapShape, TypeCtx, ops};
use proptest::prelude::*;

const MAX_DEPTH: u32 = 3;
const MAX_CHILDREN: usize = 3;
const INT_BOUND: i32 = 100;
const ATOMS: &[&str] = &[
    "ok", "error", "true", "false", "nil", "left", "right", "leaf", "node",
];
/// Default proptest case count. Chosen as the highest value that keeps the
/// full suite under ~5 s wall-clock (~3.5 s measured). Override at run time
/// with the `ERLY_TYPES_PROPTEST_CASES` env var for deep-stress runs.
const PROPTEST_CASES: u32 = 4096;

/// Read the effective case count: `ERLY_TYPES_PROPTEST_CASES` when set and
/// parseable as u32, otherwise `PROPTEST_CASES`.
fn effective_cases() -> u32 {
    std::env::var("ERLY_TYPES_PROPTEST_CASES")
        .ok()
        .and_then(|v| v.parse::<u32>().ok())
        .unwrap_or(PROPTEST_CASES)
}

// ---------------------------------------------------------------------------
// Shape generation
//
// `Shape` is the lifetime-free structural description proptest generates;
// each property translates it to a `Type` against a fresh `TypeCtx` inside
// the test body.
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
enum ShapeAtom {
    Any,
    None,
    AtomLit(String),
    AtomAny,
    IntRange(i64, i64),
    Float,
    BinaryUnit8,
    Bitstring,
    Tuple(Vec<Shape>),
    TupleAny,
    EmptyList,
    Cons(Box<Shape>, Box<Shape>),
    ProperList(Box<Shape>),
    /// `ImproperList(head, term)` -- the recursive `mu X. term |
    /// Cons(head, X)` atom behind the improper-list family.
    ImproperList(Box<Shape>, Box<Shape>),
    MapAny,
    MapWith {
        required: Vec<(Box<Shape>, Box<Shape>)>,
        optional: Vec<(Box<Shape>, Box<Shape>)>,
        rest: Option<(Box<Shape>, Box<Shape>)>,
    },
    FunctionAny,
    Function(Vec<Shape>, Box<Shape>),
    FunctionAnyArity(Box<Shape>),
    Pid,
    Port,
    Reference,
}

#[derive(Debug, Clone)]
enum Shape {
    Atom(Box<ShapeAtom>),
    Union(Vec<Shape>),
    Intersection(Vec<Shape>),
    Negation(Box<Shape>),
}

fn arb_int_range() -> impl Strategy<Value = (i64, i64)> {
    (-(INT_BOUND as i64)..=INT_BOUND as i64)
        .prop_flat_map(|lo| (Just(lo), (lo..=INT_BOUND as i64).boxed()))
}

fn arb_atom_name() -> impl Strategy<Value = String> {
    proptest::sample::select(ATOMS).prop_map(|s| s.to_string())
}

fn arb_leaf_atom() -> impl Strategy<Value = ShapeAtom> {
    prop_oneof![
        Just(ShapeAtom::Any),
        Just(ShapeAtom::None),
        arb_atom_name().prop_map(ShapeAtom::AtomLit),
        Just(ShapeAtom::AtomAny),
        arb_int_range().prop_map(|(lo, hi)| ShapeAtom::IntRange(lo, hi)),
        Just(ShapeAtom::Float),
        Just(ShapeAtom::BinaryUnit8),
        Just(ShapeAtom::Bitstring),
        Just(ShapeAtom::TupleAny),
        Just(ShapeAtom::EmptyList),
        Just(ShapeAtom::MapAny),
        Just(ShapeAtom::FunctionAny),
        Just(ShapeAtom::Pid),
        Just(ShapeAtom::Port),
        Just(ShapeAtom::Reference),
    ]
}

fn arb_shape() -> impl Strategy<Value = Shape> {
    let leaf = arb_leaf_atom()
        .prop_map(|a| Shape::Atom(Box::new(a)))
        .boxed();
    leaf.prop_recursive(MAX_DEPTH, 24, MAX_CHILDREN as u32, |inner| {
        prop_oneof![
            prop::collection::vec(inner.clone(), 0..=MAX_CHILDREN)
                .prop_map(|children| Shape::Atom(Box::new(ShapeAtom::Tuple(children)))),
            (inner.clone(), inner.clone()).prop_map(|(h, t)| Shape::Atom(Box::new(
                ShapeAtom::Cons(Box::new(h), Box::new(t)),
            ))),
            inner
                .clone()
                .prop_map(|elem| Shape::Atom(Box::new(ShapeAtom::ProperList(Box::new(elem))))),
            (inner.clone(), inner.clone()).prop_map(|(h, t)| Shape::Atom(Box::new(
                ShapeAtom::ImproperList(Box::new(h), Box::new(t)),
            ))),
            (
                prop::collection::vec((inner.clone(), inner.clone()), 0..=MAX_CHILDREN),
                prop::collection::vec((inner.clone(), inner.clone()), 0..=MAX_CHILDREN),
                proptest::option::of((inner.clone(), inner.clone())),
            )
                .prop_map(|(required, optional, rest)| {
                    let req = required
                        .into_iter()
                        .map(|(k, v)| (Box::new(k), Box::new(v)))
                        .collect();
                    let opt = optional
                        .into_iter()
                        .map(|(k, v)| (Box::new(k), Box::new(v)))
                        .collect();
                    let rest = rest.map(|(k, v)| (Box::new(k), Box::new(v)));
                    Shape::Atom(Box::new(ShapeAtom::MapWith {
                        required: req,
                        optional: opt,
                        rest,
                    }))
                }),
            (
                prop::collection::vec(inner.clone(), 1..=MAX_CHILDREN),
                inner.clone(),
            )
                .prop_map(|(domain, range)| {
                    Shape::Atom(Box::new(ShapeAtom::Function(domain, Box::new(range))))
                }),
            inner.clone().prop_map(|range| {
                Shape::Atom(Box::new(ShapeAtom::FunctionAnyArity(Box::new(range))))
            }),
            prop::collection::vec(inner.clone(), 1..=MAX_CHILDREN).prop_map(Shape::Union),
            prop::collection::vec(inner.clone(), 1..=MAX_CHILDREN).prop_map(Shape::Intersection),
            inner.prop_map(|s| Shape::Negation(Box::new(s))),
        ]
    })
}

// ---------------------------------------------------------------------------
// Translation: Shape -> Type
// ---------------------------------------------------------------------------

fn build_atom(ctx: &TypeCtx, atom: &ShapeAtom) -> erly_types::Type {
    match atom {
        ShapeAtom::Any => ctx.any(),
        ShapeAtom::None => ctx.none(),
        ShapeAtom::AtomLit(s) => ctx.atom_lit(s.parse().unwrap()),
        ShapeAtom::AtomAny => ctx.atom_any(),
        ShapeAtom::IntRange(lo, hi) => {
            // Shrinking may produce hi < lo; canonicalise.
            let (lo, hi) = if lo <= hi { (*lo, *hi) } else { (*hi, *lo) };
            ctx.int_range(IntRange {
                low: IntBound::Value(lo as i128),
                high: IntBound::Value(hi as i128),
            })
        }
        ShapeAtom::Float => ctx.float(),
        ShapeAtom::BinaryUnit8 => ctx.binary(),
        ShapeAtom::Bitstring => ctx.bitstring_any(),
        ShapeAtom::Tuple(elems) => {
            let ts = elems.iter().map(|s| build_type(ctx, s)).collect();
            ctx.tuple(ts)
        }
        ShapeAtom::TupleAny => ctx.tuple_any(),
        ShapeAtom::EmptyList => ctx.empty_list(),
        ShapeAtom::Cons(h, t) => {
            let ht = build_type(ctx, h);
            let tt = build_type(ctx, t);
            ctx.cons(ht, tt)
        }
        ShapeAtom::ProperList(elem) => {
            let et = build_type(ctx, elem);
            ctx.proper_list(et)
        }
        ShapeAtom::ImproperList(head, term) => {
            let ht = build_type(ctx, head);
            let tt = build_type(ctx, term);
            // The consumer-facing `nonempty_improper_list` shape, which
            // wraps the recursive ImproperList atom in an outer cons.
            ctx.improper_list(ht, tt)
        }
        ShapeAtom::MapAny => ctx.map_any(),
        ShapeAtom::MapWith {
            required,
            optional,
            rest,
        } => {
            let req = required
                .iter()
                .map(|(k, v)| (build_type(ctx, k), build_type(ctx, v)))
                .collect();
            let opt = optional
                .iter()
                .map(|(k, v)| (build_type(ctx, k), build_type(ctx, v)))
                .collect();
            let rest_ty = rest
                .as_ref()
                .map(|(k, v)| (build_type(ctx, k), build_type(ctx, v)));
            ctx.map_with_shape(MapShape {
                required: req,
                optional: opt,
                rest: rest_ty,
            })
        }
        ShapeAtom::FunctionAny => ctx.function_any(),
        ShapeAtom::Function(domain, range) => {
            let dom = domain.iter().map(|s| build_type(ctx, s)).collect();
            let rng = build_type(ctx, range);
            ctx.function(dom, rng)
        }
        ShapeAtom::FunctionAnyArity(range) => {
            let rng = build_type(ctx, range);
            ctx.function_any_arity(rng)
        }
        ShapeAtom::Pid => ctx.pid(),
        ShapeAtom::Port => ctx.port(),
        ShapeAtom::Reference => ctx.reference(),
    }
}

fn build_type(ctx: &TypeCtx, shape: &Shape) -> erly_types::Type {
    match shape {
        Shape::Atom(a) => build_atom(ctx, a),
        Shape::Union(parts) => {
            let ts = parts.iter().map(|s| build_type(ctx, s)).collect();
            ctx.union(ts)
        }
        Shape::Intersection(parts) => {
            let ts = parts.iter().map(|s| build_type(ctx, s)).collect();
            ctx.intersection(ts)
        }
        Shape::Negation(inner) => {
            let t = build_type(ctx, inner);
            ops::negate(ctx, t)
        }
    }
}

// ---------------------------------------------------------------------------
// Top-and-bottom invariants.
// ---------------------------------------------------------------------------

#[test]
fn none_is_empty() {
    let ctx = TypeCtx::new();
    assert!(ops::is_empty(&ctx, ctx.none()));
}

#[test]
fn any_is_not_empty() {
    let ctx = TypeCtx::new();
    assert!(!ops::is_empty(&ctx, ctx.any()));
}

// ---------------------------------------------------------------------------
// Property tests.
// ---------------------------------------------------------------------------

proptest! {
    #![proptest_config(ProptestConfig {
        cases: effective_cases(),
        max_shrink_iters: 256,
        ..ProptestConfig::default()
    })]

    #[test]
    fn subtype_is_reflexive(shape in arb_shape()) {
        let ctx = TypeCtx::new();
        let t = build_type(&ctx, &shape);
        prop_assert!(ops::is_subtype(&ctx, t, t), "is_subtype(t, t) must hold for all t");
    }

    #[test]
    fn none_is_subtype_of_any_type(shape in arb_shape()) {
        let ctx = TypeCtx::new();
        let t = build_type(&ctx, &shape);
        let none = ctx.none();
        prop_assert!(ops::is_subtype(&ctx, none, t));
    }

    #[test]
    fn any_is_supertype_of_any_type(shape in arb_shape()) {
        let ctx = TypeCtx::new();
        let t = build_type(&ctx, &shape);
        let any = ctx.any();
        prop_assert!(ops::is_subtype(&ctx, t, any));
    }

    /// `sup(a, b) == sup(b, a)`. Index equality is the hash-cons identity;
    /// a divergence means the BDD produced a different representative for
    /// the same value-set (a hash-cons bug).
    #[test]
    fn sup_is_commutative(a_shape in arb_shape(), b_shape in arb_shape()) {
        let ctx = TypeCtx::new();
        let a = build_type(&ctx, &a_shape);
        let b = build_type(&ctx, &b_shape);
        prop_assert_eq!(ops::sup(&ctx, a, b), ops::sup(&ctx, b, a));
    }

    #[test]
    fn inf_is_commutative(a_shape in arb_shape(), b_shape in arb_shape()) {
        let ctx = TypeCtx::new();
        let a = build_type(&ctx, &a_shape);
        let b = build_type(&ctx, &b_shape);
        prop_assert_eq!(ops::inf(&ctx, a, b), ops::inf(&ctx, b, a));
    }

    #[test]
    fn sup_with_none_is_identity(shape in arb_shape()) {
        let ctx = TypeCtx::new();
        let a = build_type(&ctx, &shape);
        let none = ctx.none();
        prop_assert_eq!(ops::sup(&ctx, a, none), a);
    }

    #[test]
    fn inf_with_any_is_identity(shape in arb_shape()) {
        let ctx = TypeCtx::new();
        let a = build_type(&ctx, &shape);
        let any = ctx.any();
        prop_assert_eq!(ops::inf(&ctx, a, any), a);
    }

    #[test]
    fn sup_with_any_is_any(shape in arb_shape()) {
        let ctx = TypeCtx::new();
        let a = build_type(&ctx, &shape);
        let any = ctx.any();
        prop_assert_eq!(ops::sup(&ctx, a, any), any);
    }

    #[test]
    fn inf_with_none_is_none(shape in arb_shape()) {
        let ctx = TypeCtx::new();
        let a = build_type(&ctx, &shape);
        let none = ctx.none();
        prop_assert_eq!(ops::inf(&ctx, a, none), none);
    }

    /// `negate(negate(t))` has the same value-set as `t`. Asserted via
    /// mutual subtyping rather than literal index equality because the
    /// BDD's negation need not produce the same canonical handle.
    #[test]
    fn double_negation_is_involution(shape in arb_shape()) {
        let ctx = TypeCtx::new();
        let t = build_type(&ctx, &shape);
        let nn = ops::negate(&ctx, ops::negate(&ctx, t));
        prop_assert!(ops::is_subtype(&ctx, t, nn), "t <: !!t");
        prop_assert!(ops::is_subtype(&ctx, nn, t), "!!t <: t");
    }

    /// `is_subtype(a, b) iff is_empty(inf(a, negate(b)))`.
    #[test]
    fn subtype_via_emptiness_identity(a_shape in arb_shape(), b_shape in arb_shape()) {
        let ctx = TypeCtx::new();
        let a = build_type(&ctx, &a_shape);
        let b = build_type(&ctx, &b_shape);
        let direct = ops::is_subtype(&ctx, a, b);
        let neg_b = ops::negate(&ctx, b);
        let inter = ops::inf(&ctx, a, neg_b);
        let canonical = ops::is_empty(&ctx, inter);
        prop_assert_eq!(direct, canonical, "is_subtype(a, b) must agree with is_empty(a & ~b)");
    }

    /// `is_empty(t) iff is_subtype(t, none())`.
    #[test]
    fn emptiness_iff_subtype_of_none(shape in arb_shape()) {
        let ctx = TypeCtx::new();
        let t = build_type(&ctx, &shape);
        let none = ctx.none();
        let empty = ops::is_empty(&ctx, t);
        let sub_none = ops::is_subtype(&ctx, t, none);
        prop_assert_eq!(empty, sub_none);
    }

    /// Subtype transitivity: if `a <: b` and `b <: c`, then `a <: c`.
    #[test]
    fn subtype_is_transitive(
        a_shape in arb_shape(),
        b_shape in arb_shape(),
        c_shape in arb_shape(),
    ) {
        let ctx = TypeCtx::new();
        let a = build_type(&ctx, &a_shape);
        let b = build_type(&ctx, &b_shape);
        let c = build_type(&ctx, &c_shape);
        let ab = ops::is_subtype(&ctx, a, b);
        let bc = ops::is_subtype(&ctx, b, c);
        if ab && bc {
            prop_assert!(
                ops::is_subtype(&ctx, a, c),
                "a <: b and b <: c must imply a <: c (transitivity)",
            );
        }
    }

    /// Union absorption: `sup(a, sup(a, b)) == sup(a, b)`.
    #[test]
    fn union_absorbs_duplicate_member(a_shape in arb_shape(), b_shape in arb_shape()) {
        let ctx = TypeCtx::new();
        let a = build_type(&ctx, &a_shape);
        let b = build_type(&ctx, &b_shape);
        let ab = ops::sup(&ctx, a, b);
        let abb = ops::sup(&ctx, a, ab);
        prop_assert_eq!(ab, abb);
    }

    /// Intersection absorption: `inf(a, inf(a, b)) == inf(a, b)`.
    #[test]
    fn intersection_absorbs_duplicate_member(a_shape in arb_shape(), b_shape in arb_shape()) {
        let ctx = TypeCtx::new();
        let a = build_type(&ctx, &a_shape);
        let b = build_type(&ctx, &b_shape);
        let ab = ops::inf(&ctx, a, b);
        let abb = ops::inf(&ctx, a, ab);
        prop_assert_eq!(ab, abb);
    }

    /// Cross-operation absorption (meet over join): `inf(a, sup(a, b)) == a`.
    /// One of the two lattice absorption identities; the same-operation
    /// `union_absorbs_duplicate_member` above does not cover it. Checked by
    /// mutual subtyping rather than index equality: the canonical handle for
    /// `a & (a | b)` can differ from `a`'s while denoting the same value-set.
    #[test]
    fn meet_absorbs_join(a_shape in arb_shape(), b_shape in arb_shape()) {
        let ctx = TypeCtx::new();
        let a = build_type(&ctx, &a_shape);
        let b = build_type(&ctx, &b_shape);
        let lhs = ops::inf(&ctx, a, ops::sup(&ctx, a, b));
        prop_assert!(ops::is_subtype(&ctx, lhs, a), "a & (a | b) <: a");
        prop_assert!(ops::is_subtype(&ctx, a, lhs), "a <: a & (a | b)");
    }

    /// Cross-operation absorption (join over meet): `sup(a, inf(a, b)) == a`.
    /// The dual of `meet_absorbs_join`. Checked by mutual subtyping for the
    /// same canonical-handle reason.
    #[test]
    fn join_absorbs_meet(a_shape in arb_shape(), b_shape in arb_shape()) {
        let ctx = TypeCtx::new();
        let a = build_type(&ctx, &a_shape);
        let b = build_type(&ctx, &b_shape);
        let lhs = ops::sup(&ctx, a, ops::inf(&ctx, a, b));
        prop_assert!(ops::is_subtype(&ctx, lhs, a), "a | (a & b) <: a");
        prop_assert!(ops::is_subtype(&ctx, a, lhs), "a <: a | (a & b)");
    }

    /// De Morgan over intersection: `~(a & b) == ~a | ~b`. The proptest
    /// counterpart to the concrete `de_morgan_negation_of_intersection` in
    /// algebra.rs. Checked by mutual subtyping: the negation of a meet and
    /// the join of negations reach distinct-but-equivalent canonical handles.
    #[test]
    fn de_morgan_intersection(a_shape in arb_shape(), b_shape in arb_shape()) {
        let ctx = TypeCtx::new();
        let a = build_type(&ctx, &a_shape);
        let b = build_type(&ctx, &b_shape);
        let lhs = ops::negate(&ctx, ops::inf(&ctx, a, b));
        let rhs = ops::sup(&ctx, ops::negate(&ctx, a), ops::negate(&ctx, b));
        prop_assert!(ops::is_subtype(&ctx, lhs, rhs), "~(a & b) <: ~a | ~b");
        prop_assert!(ops::is_subtype(&ctx, rhs, lhs), "~a | ~b <: ~(a & b)");
    }

    /// De Morgan over union: `~(a | b) == ~a & ~b`. The dual of
    /// `de_morgan_intersection`; counterpart to the concrete
    /// `de_morgan_negation_of_union` in algebra.rs.
    #[test]
    fn de_morgan_union(a_shape in arb_shape(), b_shape in arb_shape()) {
        let ctx = TypeCtx::new();
        let a = build_type(&ctx, &a_shape);
        let b = build_type(&ctx, &b_shape);
        let lhs = ops::negate(&ctx, ops::sup(&ctx, a, b));
        let rhs = ops::inf(&ctx, ops::negate(&ctx, a), ops::negate(&ctx, b));
        prop_assert!(ops::is_subtype(&ctx, lhs, rhs), "~(a | b) <: ~a & ~b");
        prop_assert!(ops::is_subtype(&ctx, rhs, lhs), "~a & ~b <: ~(a | b)");
    }

    /// `sup` is associative: `(a | b) | c` has the same value-set as
    /// `a | (b | c)`. `balanced_reduce` pairs union inputs in a
    /// tree rather than a left-fold and relies on this. Checked by mutual
    /// subtyping rather than index equality: the two groupings can reach
    /// distinct-but-equivalent canonical handles.
    #[test]
    fn sup_is_associative(
        a_shape in arb_shape(),
        b_shape in arb_shape(),
        c_shape in arb_shape(),
    ) {
        let ctx = TypeCtx::new();
        let a = build_type(&ctx, &a_shape);
        let b = build_type(&ctx, &b_shape);
        let c = build_type(&ctx, &c_shape);
        let left = ops::sup(&ctx, ops::sup(&ctx, a, b), c);
        let right = ops::sup(&ctx, a, ops::sup(&ctx, b, c));
        prop_assert!(ops::is_subtype(&ctx, left, right), "(a|b)|c <: a|(b|c)");
        prop_assert!(ops::is_subtype(&ctx, right, left), "a|(b|c) <: (a|b)|c");
    }

    /// `inf` is associative: `(a & b) & c` equivalent to `a & (b & c)`.
    /// The intersection dual of `balanced_reduce`'s associativity
    /// assumption.
    #[test]
    fn inf_is_associative(
        a_shape in arb_shape(),
        b_shape in arb_shape(),
        c_shape in arb_shape(),
    ) {
        let ctx = TypeCtx::new();
        let a = build_type(&ctx, &a_shape);
        let b = build_type(&ctx, &b_shape);
        let c = build_type(&ctx, &c_shape);
        let left = ops::inf(&ctx, ops::inf(&ctx, a, b), c);
        let right = ops::inf(&ctx, a, ops::inf(&ctx, b, c));
        prop_assert!(ops::is_subtype(&ctx, left, right), "(a&b)&c <: a&(b&c)");
        prop_assert!(ops::is_subtype(&ctx, right, left), "a&(b&c) <: (a&b)&c");
    }

    /// `sup` is idempotent: `a | a == a`. Index equality is the hash-cons
    /// identity; a `sup` of a type with itself must intern back to the same
    /// handle.
    #[test]
    fn sup_is_idempotent(shape in arb_shape()) {
        let ctx = TypeCtx::new();
        let a = build_type(&ctx, &shape);
        prop_assert_eq!(ops::sup(&ctx, a, a), a, "a | a == a");
    }

    /// `inf` is idempotent: `a & a == a`.
    #[test]
    fn inf_is_idempotent(shape in arb_shape()) {
        let ctx = TypeCtx::new();
        let a = build_type(&ctx, &shape);
        prop_assert_eq!(ops::inf(&ctx, a, a), a, "a & a == a");
    }
}
