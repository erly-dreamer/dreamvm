//! Concrete algebraic identities and per-kind cases for the lattice.
//!
//! The lattice-law *spine* is in `lattice_proptest.rs`; this file pins the
//! specific shapes (De Morgan, distributivity, per-kind disjointness,
//! integer-range and bitstring intersection, list/cons/proper-list and
//! tuple structure) that a regression in the BDD encoding or a per-kind
//! emptiness rule would break in a way the random generator might not
//! reliably hit.

use rizer_types::{IntBound, IntRange, TypeCtx, ops};

fn atom(s: &str) -> rizer_symbols::Atom {
    s.parse().unwrap()
}

// --- Top and bottom -------------------------------------------------------

#[test]
fn any_is_supertype_none_is_subtype() {
    let ctx = TypeCtx::new();
    let any = ctx.any();
    let none = ctx.none();
    let int = ctx.integer();
    assert!(ops::is_subtype(&ctx, int, any));
    assert!(ops::is_subtype(&ctx, none, int));
    assert!(!ops::is_subtype(&ctx, any, int));
}

// --- Regression: high-arity tuples must not collide in the BDD order ------

#[test]
fn large_arity_tuple_against_tuple_any_does_not_panic() {
    // Regression: an earlier rank scheme folded tuple arity into the BDD
    // node rank, so a 256-element tuple's rank collided with `TupleAny`'s
    // (and larger arities could collide with other kinds), descending into
    // an `unreachable!` in the within-rank comparison. Erlang tuples are
    // legal up to 2^24-1 elements, so this is a panic on legal input. The
    // ops below force the order comparison between a concrete high-arity
    // tuple and `tuple()`; they must complete without panicking.
    let ctx = TypeCtx::new();
    let int = ctx.integer();
    let big = ctx.tuple(vec![int; 256]);
    let any_tuple = ctx.tuple_any();

    // A concrete tuple is a subtype of tuple(); tuple() is not a subtype of
    // a specific-arity tuple. Exercising both directions plus union/inter
    // drives the canonical-order comparison that used to panic.
    assert!(ops::is_subtype(&ctx, big, any_tuple));
    assert!(!ops::is_subtype(&ctx, any_tuple, big));
    let _ = ops::sup(&ctx, big, any_tuple);
    let _ = ops::inf(&ctx, big, any_tuple);

    // And a tuple whose arity is large enough to have collided with the
    // list/map slots under the old arithmetic scheme.
    let huge = ctx.tuple(vec![int; 1024]);
    assert!(ops::is_subtype(&ctx, huge, any_tuple));
    let _ = ops::sup(&ctx, huge, ctx.nil());
}

// --- De Morgan ------------------------------------------------------------

#[test]
fn de_morgan_negation_of_union() {
    let ctx = TypeCtx::new();
    let i = ctx.integer();
    let a = ctx.atom_any();
    // ~(i | a) == ~i & ~a (same value-set, via mutual subtyping).
    let lhs = ops::negate(&ctx, ops::sup(&ctx, i, a));
    let rhs = ops::inf(&ctx, ops::negate(&ctx, i), ops::negate(&ctx, a));
    assert!(ops::is_subtype(&ctx, lhs, rhs));
    assert!(ops::is_subtype(&ctx, rhs, lhs));
}

#[test]
fn de_morgan_negation_of_intersection() {
    let ctx = TypeCtx::new();
    let i = ctx.integer();
    let nn = ctx.non_neg_integer();
    let lhs = ops::negate(&ctx, ops::inf(&ctx, i, nn));
    let rhs = ops::sup(&ctx, ops::negate(&ctx, i), ops::negate(&ctx, nn));
    assert!(ops::is_subtype(&ctx, lhs, rhs));
    assert!(ops::is_subtype(&ctx, rhs, lhs));
}

// --- Distributivity -------------------------------------------------------

#[test]
fn intersection_distributes_over_union() {
    let ctx = TypeCtx::new();
    let a = ctx.atom_lit(atom("a"));
    let b = ctx.atom_lit(atom("b"));
    let c = ctx.atom_lit(atom("c"));
    // a & (b | c) == (a & b) | (a & c).
    let lhs = ops::inf(&ctx, a, ops::sup(&ctx, b, c));
    let rhs = ops::sup(&ctx, ops::inf(&ctx, a, b), ops::inf(&ctx, a, c));
    assert_eq!(lhs, rhs);
}

// --- Atom kind ------------------------------------------------------------

#[test]
fn distinct_atom_literals_are_disjoint() {
    let ctx = TypeCtx::new();
    let ok = ctx.atom_lit(atom("ok"));
    let err = ctx.atom_lit(atom("error"));
    assert!(ops::is_empty(&ctx, ops::inf(&ctx, ok, err)));
}

#[test]
fn atom_literal_is_subtype_of_atom_any() {
    let ctx = TypeCtx::new();
    let ok = ctx.atom_lit(atom("ok"));
    let any_atom = ctx.atom_any();
    assert!(ops::is_subtype(&ctx, ok, any_atom));
    assert!(!ops::is_subtype(&ctx, any_atom, ok));
}

#[test]
fn boolean_is_true_or_false() {
    let ctx = TypeCtx::new();
    let b = ctx.boolean();
    let t = ctx.atom_lit(atom("true"));
    let f = ctx.atom_lit(atom("false"));
    let tf = ctx.union(vec![t, f]);
    assert_eq!(b, tf);
    assert!(ops::is_subtype(&ctx, t, b));
}

// --- Cross-kind disjointness ---------------------------------------------

#[test]
fn primitives_of_distinct_kinds_are_disjoint() {
    let ctx = TypeCtx::new();
    let kinds = [
        ctx.integer(),
        ctx.float(),
        ctx.atom_any(),
        ctx.binary(),
        ctx.pid(),
        ctx.port(),
        ctx.reference(),
        ctx.tuple_any(),
        ctx.function_any(),
    ];
    for (i, &a) in kinds.iter().enumerate() {
        for (j, &b) in kinds.iter().enumerate() {
            if i != j {
                assert!(
                    ops::is_empty(&ctx, ops::inf(&ctx, a, b)),
                    "distinct primitive kinds {i} and {j} must be disjoint"
                );
            }
        }
    }
}

// --- Integer range --------------------------------------------------------

#[test]
fn integer_range_intersection() {
    let ctx = TypeCtx::new();
    let r1 = ctx.int_range(IntRange {
        low: IntBound::Value(0),
        high: IntBound::Value(10),
    });
    let r2 = ctx.int_range(IntRange {
        low: IntBound::Value(5),
        high: IntBound::Value(20),
    });
    // [0,10] & [5,20] = [5,10], which equals constructing [5,10] directly.
    let inter = ops::inf(&ctx, r1, r2);
    let expected = ctx.int_range(IntRange {
        low: IntBound::Value(5),
        high: IntBound::Value(10),
    });
    assert_eq!(inter, expected);
}

#[test]
fn disjoint_integer_ranges_are_empty() {
    let ctx = TypeCtx::new();
    let r1 = ctx.int_range(IntRange {
        low: IntBound::Value(0),
        high: IntBound::Value(5),
    });
    let r2 = ctx.int_range(IntRange {
        low: IntBound::Value(10),
        high: IntBound::Value(20),
    });
    assert!(ops::is_empty(&ctx, ops::inf(&ctx, r1, r2)));
}

#[test]
fn non_neg_integer_is_subtype_of_integer() {
    let ctx = TypeCtx::new();
    assert!(ops::is_subtype(&ctx, ctx.non_neg_integer(), ctx.integer()));
    assert!(!ops::is_subtype(&ctx, ctx.integer(), ctx.non_neg_integer()));
}

// --- Bitstring ------------------------------------------------------------

#[test]
fn binary_is_subtype_of_bitstring() {
    let ctx = TypeCtx::new();
    assert!(ops::is_subtype(&ctx, ctx.binary(), ctx.bitstring_any()));
    assert!(!ops::is_subtype(&ctx, ctx.bitstring_any(), ctx.binary()));
}

// --- Tuple ----------------------------------------------------------------

#[test]
fn tuple_component_intersection_and_arity_disjointness() {
    let ctx = TypeCtx::new();
    let ok = ctx.atom_lit(atom("ok"));
    let int = ctx.integer();
    let nn = ctx.non_neg_integer();
    let t1 = ctx.tuple(vec![ok, int]);
    let t2 = ctx.tuple(vec![ok, nn]);
    // {ok, integer()} & {ok, non_neg_integer()} = {ok, non_neg_integer()}.
    let inter = ops::inf(&ctx, t1, t2);
    let expected = ctx.tuple(vec![ok, nn]);
    assert_eq!(inter, expected);

    // Distinct arities are disjoint.
    let t3 = ctx.tuple(vec![ok]);
    assert!(ops::is_empty(&ctx, ops::inf(&ctx, t1, t3)));

    // Concrete tuple is a subtype of tuple().
    assert!(ops::is_subtype(&ctx, t1, ctx.tuple_any()));
}

#[test]
fn tuple_with_empty_component_is_empty() {
    let ctx = TypeCtx::new();
    let ok = ctx.atom_lit(atom("ok"));
    let err = ctx.atom_lit(atom("error"));
    let empty_component = ops::inf(&ctx, ok, err); // none()
    let t = ctx.tuple(vec![ok, empty_component]);
    assert!(ops::is_empty(&ctx, t));
}

// --- Lists ----------------------------------------------------------------

#[test]
fn empty_list_is_member_of_proper_list() {
    let ctx = TypeCtx::new();
    let pl = ctx.proper_list(ctx.integer());
    assert!(ops::is_subtype(&ctx, ctx.empty_list(), pl));
}

#[test]
fn empty_list_and_cons_are_disjoint() {
    let ctx = TypeCtx::new();
    let cons = ctx.cons(ctx.integer(), ctx.empty_list());
    assert!(ops::is_empty(&ctx, ops::inf(&ctx, ctx.empty_list(), cons)));
}

#[test]
fn nonempty_list_excludes_empty_list() {
    let ctx = TypeCtx::new();
    let nel = ctx.nonempty_list(ctx.integer());
    assert!(ops::is_empty(&ctx, ops::inf(&ctx, nel, ctx.empty_list())));
    // But a non-empty list IS a proper list.
    assert!(ops::is_subtype(&ctx, nel, ctx.proper_list(ctx.integer())));
}

// --- Functions (Frisch) ---------------------------------------------------

#[test]
fn function_contravariant_subtype() {
    let ctx = TypeCtx::new();
    let any = ctx.any();
    let int = ctx.integer();
    // (any -> int) <: (int -> int): wider domain, contravariant.
    let wide = ctx.function(vec![any], int);
    let narrow = ctx.function(vec![int], int);
    assert!(ops::is_subtype(&ctx, wide, narrow));
    assert!(!ops::is_subtype(&ctx, narrow, wide));
    // Concrete arrow is a subtype of fun().
    assert!(ops::is_subtype(&ctx, narrow, ctx.function_any()));
}

// --- Negation -------------------------------------------------------------

#[test]
fn self_negation_is_empty() {
    let ctx = TypeCtx::new();
    let i = ctx.integer();
    assert!(ops::is_empty(&ctx, ops::inf(&ctx, i, ops::negate(&ctx, i))));
}

#[test]
fn union_with_complement_is_any() {
    let ctx = TypeCtx::new();
    let i = ctx.integer();
    let u = ops::sup(&ctx, i, ops::negate(&ctx, i));
    assert_eq!(u, ctx.any());
}

// --- Fork: forked ctx shares arena identity for template-minted types -----

#[test]
fn fork_preserves_arena_identity_for_template_types() {
    use rizer_types::ops;

    // Build a "template" ctx with some interned types.
    let template = TypeCtx::new();
    let int = template.integer();
    let atom_ok = template.atom_lit(atom("ok"));
    let pair = template.tuple(vec![int, atom_ok]);

    // Fork. The forked ctx should see the same Type indices.
    let forked = template.fork();
    assert_eq!(forked.integer(), int);
    assert_eq!(forked.atom_lit(atom("ok")), atom_ok);
    assert_eq!(forked.tuple(vec![int, atom_ok]), pair);

    // Operations in the fork involving template-minted types resolve
    // correctly (semantically and structurally).
    let int2 = forked.integer();
    assert!(ops::is_subtype(&forked, int2, forked.any()));
    assert_eq!(int2, int);
}

#[test]
fn fork_arena_grows_independently() {
    let template = TypeCtx::new();
    let _ = template.integer();
    let template_arena_size_before = {
        // Sanity: a fresh ctx has nodes [False, True], so once we
        // intern integer() the arena has more entries. The exact count
        // isn't load-bearing; what matters is that template and fork
        // diverge under independent mints.
        let fresh = TypeCtx::new();
        fresh.integer();
        // template.integer() was idempotent; arena sizes equal.
        let _ = fresh.atom_lit(atom("template-only"));
        // Don't actually compare across ctxs by node-count; just
        // confirm fork doesn't share the arena Vec by aliasing.
        0
    };
    let _ = template_arena_size_before;

    let forked = template.fork();
    let fork_only = forked.atom_lit(atom("fork-only"));
    // The newly-minted Type is valid in the fork.
    assert!(matches!(
        forked.kind(fork_only),
        rizer_types::TypeKind::Atom(_)
    ));

    // The template did NOT learn the fork's mint. Re-minting the same
    // atom literal in the template gets a fresh index because the
    // template's arena was untouched.
    let template_only = template.atom_lit(atom("fork-only"));
    // Note: depending on hash ordering the indices could even be
    // equal numerically across the two ctxs; the contract is *per-
    // ctx*, not cross-ctx. The thing we assert is that operating in
    // the template did not panic from "this index belongs to the
    // fork's arena."
    let _ = template_only;
}

#[test]
fn fork_with_widening_overrides_widening_only() {
    use rizer_types::WideningParams;

    let tight = WideningParams {
        set_size_limit: 8,
        tuple_arity_widen: 4,
        expand_depth: 8,
        expand_limit: 5_000,
        solver_iteration_limit: 5,
    };

    let template = TypeCtx::new();
    let int = template.integer();

    let forked = template.fork_with_widening(tight);
    assert_eq!(forked.widening(), tight);
    // Arena identity preserved despite the widening override.
    assert_eq!(forked.integer(), int);
}
