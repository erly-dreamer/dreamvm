//! Concrete algebraic identities and per-kind cases for the lattice.
//!
//! The lattice-law *spine* is in `lattice_proptest.rs`; this file pins the
//! specific shapes (De Morgan, distributivity, per-kind disjointness,
//! integer-range and bitstring intersection, list/cons/proper-list and
//! tuple structure) that a regression in the BDD encoding or a per-kind
//! emptiness rule would break in a way the random generator might not
//! reliably hit.

use erly_types::{IntBound, IntRange, MapShape, TypeCtx, ops};

fn atom(s: &str) -> erly_symbols::Atom {
    s.parse().unwrap()
}

/// The bitstring leaf does not decide a union of residues whose
/// progressions jointly cover the positive whole — every length is even
/// or odd, so `bitstring(1, 0) <: bitstring(2, 0) | bitstring(2, 1)`
/// holds set-theoretically, but the leaf stays conservatively undecided.
/// The function-kind domain proof must honour that undecided answer:
/// the arrow over `bitstring() & ~(even | odd)` with an empty range
/// stays non-empty (its domain emptiness is undecided, so no subset can
/// prove the line empty), never empty.
#[test]
fn vacuous_arrow_with_undecided_bitstring_domain_is_not_empty() {
    let ctx = TypeCtx::new();
    let even = ctx.bitstring(2, 0);
    let odd = ctx.bitstring(2, 1);
    let dom = ops::inf(
        &ctx,
        ctx.bitstring(1, 0),
        ctx.negation(ctx.union_pair(even, odd)),
    );
    let arrow = ctx.function(vec![dom], ctx.none());
    assert!(!ops::is_empty(&ctx, arrow));
}

/// A function domain naming an unregistered user type has an undecided
/// emptiness; it must not be read as inhabited to prove the arrow empty
/// against an empty range. Once the body registers as `none()`, the
/// domain is provably empty and the arrow is inhabited by the vacuous
/// function — still not empty.
#[test]
fn vacuous_arrow_with_unresolved_alias_domain_is_not_empty() {
    let ctx = TypeCtx::new();
    let r = erly_symbols::TypeRef::new(
        erly_symbols::ModuleRef::erlang("algebra_probe"),
        atom("unresolved"),
        0,
    );
    let unresolved = ctx.user_type(r.clone(), Vec::new());
    let arrow = ctx.function(vec![unresolved], ctx.none());
    assert!(
        !ops::is_empty(&ctx, arrow),
        "an undecided domain must not prove the arrow empty"
    );
    ctx.define_body(&r, 0, ctx.none());
    assert!(
        !ops::is_empty(&ctx, arrow),
        "a registered empty domain inhabits the arrow vacuously"
    );
}

#[test]
fn integer_tails_extend_past_i128() {
    let ctx = TypeCtx::new();
    let integer = ctx.integer();
    let finite = ctx.int_range(IntRange {
        low: IntBound::Value(i128::MIN),
        high: IntBound::Value(i128::MAX),
    });
    assert!(!ops::is_subtype(&ctx, integer, finite));
    let prefix = ctx.int_range(IntRange {
        low: IntBound::NegInf,
        high: IntBound::Value(i128::MAX),
    });
    let suffix = ctx.int_range(IntRange {
        low: IntBound::Value(i128::MIN),
        high: IntBound::PosInf,
    });
    assert!(!ops::is_subtype(&ctx, integer, prefix));
    assert!(!ops::is_subtype(&ctx, integer, suffix));
    assert!(ops::is_subtype(
        &ctx,
        integer,
        ctx.union_pair(prefix, suffix)
    ));
}

#[test]
fn tuple_partitions_cover_a_product() {
    let ctx = TypeCtx::new();
    let int = ctx.integer();
    let yes = ctx.atom_lit(atom("true"));
    let no = ctx.atom_lit(atom("false"));
    let boolean = ctx.boolean();
    let whole = ctx.tuple(vec![boolean, int]);
    let left = ctx.tuple(vec![yes, int]);
    let unrelated = ctx.tuple(vec![no, ctx.atom_any()]);
    let right = ctx.tuple(vec![no, int]);
    assert!(!ops::is_subtype(
        &ctx,
        whole,
        ctx.union_pair(left, unrelated)
    ));
    assert!(ops::is_subtype(&ctx, whole, ctx.union_pair(left, right)));
    assert!(ops::is_subtype(
        &ctx,
        ctx.intersection_pair(
            ctx.function(vec![yes, int], int),
            ctx.function(vec![no, int], int)
        ),
        ctx.function(vec![boolean, int], int),
    ));
}

#[test]
fn function_result_partitions_do_not_cover_mixed_results() {
    let ctx = TypeCtx::new();
    let yes = ctx.function_any_arity(ctx.atom_lit(atom("true")));
    let no = ctx.function_any_arity(ctx.atom_lit(atom("false")));
    let boolean = ctx.function_any_arity(ctx.boolean());
    assert!(ops::is_subtype(&ctx, yes, boolean));
    assert!(!ops::is_subtype(&ctx, boolean, ctx.union_pair(yes, no)));
    let ints = ctx.integer();
    let int_range = ctx.function_any_arity(ints);
    let other = ctx.function_any_arity(ctx.negation(ints));
    assert!(!ops::is_subtype(
        &ctx,
        ctx.function_any(),
        ctx.union_pair(int_range, other)
    ));
}

#[test]
fn vacuous_arrows_with_matching_arity_exclude_each_other() {
    let ctx = TypeCtx::new();
    let a = ctx.function(vec![ctx.none()], ctx.integer());
    let b = ctx.function(vec![ctx.none()], ctx.atom_any());
    assert!(ops::is_subtype(&ctx, a, b));
    assert!(ops::is_subtype(&ctx, b, a));
}

#[test]
fn map_required_value_must_be_inhabited() {
    let ctx = TypeCtx::new();
    let k = ctx.atom_lit(atom("k"));
    let map = ctx.map_with_shape(MapShape {
        required: vec![(k, ctx.none())],
        optional: vec![],
        rest: None,
    });
    assert!(ops::is_empty(&ctx, map));
}

#[test]
fn map_required_keys_obey_other_shapes() {
    let ctx = TypeCtx::new();
    let k = ctx.atom_lit(atom("k"));
    let required = ctx.map_with_shape(MapShape {
        required: vec![(k, ctx.integer())],
        optional: vec![],
        rest: None,
    });
    let optional = ctx.map_with_shape(MapShape {
        required: vec![],
        optional: vec![(k, ctx.atom_any())],
        rest: None,
    });
    let empty = ctx.map_with_shape(MapShape {
        required: vec![],
        optional: vec![],
        rest: None,
    });
    assert!(ops::is_empty(
        &ctx,
        ctx.intersection_pair(required, optional)
    ));
    assert!(ops::is_empty(&ctx, ctx.intersection_pair(required, empty)));
    assert!(!ops::is_empty(
        &ctx,
        ctx.intersection_pair(required, ctx.map_any())
    ));
}

#[test]
fn disjoint_map_field_order_does_not_affect_subtyping() {
    let ctx = TypeCtx::new();
    let a = (ctx.atom_lit(atom("a")), ctx.integer());
    let b = (ctx.atom_lit(atom("b")), ctx.atom_any());
    let left = ctx.map_with_shape(MapShape {
        required: vec![a, b],
        optional: vec![],
        rest: None,
    });
    let right = ctx.map_with_shape(MapShape {
        required: vec![b, a],
        optional: vec![],
        rest: None,
    });
    assert!(ops::is_subtype(&ctx, left, right));
    assert!(ops::is_subtype(&ctx, right, left));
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

    // With a shared literal, both sides keep a surviving branch instead
    // of reducing to bottom on both ends.
    let lhs = ops::inf(&ctx, a, ops::sup(&ctx, a, b));
    let rhs = ops::sup(&ctx, ops::inf(&ctx, a, a), ops::inf(&ctx, a, b));
    assert_eq!(lhs, rhs);
    assert_ne!(lhs, ctx.none(), "the shared literal survives distribution");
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

#[test]
fn bitstring_intersection_lcm_overflow_stays_non_empty() {
    // Two coprime u32 units (both prime) whose product exceeds u32::MAX:
    //   65537 * 65539 = 4_295_229_443 > 2^32 = 4_294_967_296.
    // Each progression contains 0 (base=0, both units divide 0), so the
    // intersection contains 0 -- non-empty. A previous implementation
    // returned `None` (treated as empty) once the LCM no longer fit in
    // u32; the lattice must NOT claim the intersection is empty in that
    // case.
    let ctx = TypeCtx::new();
    let a = ctx.bitstring(65537, 0);
    let b = ctx.bitstring(65539, 0);
    let inter = ops::inf(&ctx, a, b);
    assert!(
        !ops::is_empty(&ctx, inter),
        "bitstring intersection with coprime units whose LCM overflows \
         u32 must remain non-empty (the integer-valued intersection \
         exists); the lattice's conservative bias forbids collapsing it \
         to empty"
    );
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

// --- FunctionAnyArity (`fun((...) -> R)`) --------------------------------

#[test]
fn function_any_arity_with_any_range_collapses_to_function_any() {
    // `function_any_arity(any())` is exactly `function_any()`; the
    // constructor collapses to avoid two representations of the same type.
    let ctx = TypeCtx::new();
    let any = ctx.any();
    assert_eq!(ctx.function_any_arity(any), ctx.function_any());
}

#[test]
fn function_any_arity_is_subtype_of_function_any() {
    let ctx = TypeCtx::new();
    let int = ctx.integer();
    let any_arity_int = ctx.function_any_arity(int);
    assert!(ops::is_subtype(&ctx, any_arity_int, ctx.function_any()));
    // Strict: function_any() is NOT a subtype of fun((...) -> integer()).
    assert!(!ops::is_subtype(&ctx, ctx.function_any(), any_arity_int));
}

#[test]
fn concrete_function_with_any_domain_is_subtype_of_function_any_arity() {
    // The Castagna set-theoretic encoding of `fun((...) -> R)` (matching
    // dialyzer's `t_fun(Range) -> ?function(?any, Range)`) is the arrow
    // `(any -> R)`: functions that accept ANY input and return R. So a
    // concrete arrow `(any -> R)` IS a subtype of `fun((...) -> R)`, but
    // narrower-domain arrows like `(int -> R)` are NOT (they don't
    // accept non-int inputs, so they are not in the all-accepting set).
    //
    // This matches dialyzer's behaviour and preserves Castagna's
    // contravariant-input subtyping. Consumers needing the looser
    // "OTP-spec-intent" semantics (any concrete-arity function with
    // range R should fit `fun((...) -> R)`) implement that as a separate
    // check on top of the lattice primitives.
    let ctx = TypeCtx::new();
    let int = ctx.integer();
    let any = ctx.any();
    let any_arity_int = ctx.function_any_arity(int);
    // (any -> int) <: fun((...) -> int): YES (same arrow at arity 1).
    let any_to_int = ctx.function(vec![any], int);
    assert!(ops::is_subtype(&ctx, any_to_int, any_arity_int));
    // (int -> int) is NOT a subtype: contravariant domain narrows.
    let int_to_int = ctx.function(vec![int], int);
    assert!(!ops::is_subtype(&ctx, int_to_int, any_arity_int));
}

#[test]
fn function_any_arity_subtype_by_range_inclusion() {
    let ctx = TypeCtx::new();
    let int = ctx.integer();
    // fun((...) -> int) <: fun((...) -> number()): range widens. Both
    // ranges are non-top, so neither side collapses to `function_any()`
    // and the assertion compares two genuine any-arity constraints.
    let int_arity = ctx.function_any_arity(int);
    let num_arity = ctx.function_any_arity(ctx.number());
    assert!(ops::is_subtype(&ctx, int_arity, num_arity));
    // Strict: the reverse does not hold because number() is wider.
    assert!(!ops::is_subtype(&ctx, num_arity, int_arity));
}

#[test]
fn function_any_arity_is_not_subtype_of_concrete_function() {
    let ctx = TypeCtx::new();
    let int = ctx.integer();
    let any_arity_int = ctx.function_any_arity(int);
    // fun((...) -> int) is NOT a subtype of (int -> int): any-arity
    // contains arrows at arities other than 1.
    let one_arg = ctx.function(vec![int], int);
    assert!(!ops::is_subtype(&ctx, any_arity_int, one_arg));
}

#[test]
fn function_any_arity_intersection_with_concrete_narrows_range() {
    // FunctionAnyArity(R1) ∩ Function([D], R2) is semantically equivalent
    // to Function([D], R1 ∩ R2) -- the value must satisfy both, which
    // collapses to a |D|-arity arrow whose range is the intersection.
    // The lattice doesn't necessarily reduce to the same canonical
    // handle, but the two types must be mutual subtypes.
    let ctx = TypeCtx::new();
    let int = ctx.integer();
    let any = ctx.any();
    let any_arity_int = ctx.function_any_arity(int);
    let one_arg_any = ctx.function(vec![any], any);
    let intersected = ops::inf(&ctx, any_arity_int, one_arg_any);
    let expected = ctx.function(vec![any], int);
    assert!(ops::is_subtype(&ctx, intersected, expected));
    assert!(ops::is_subtype(&ctx, expected, intersected));
}

#[test]
fn function_any_arity_intersection_narrows_ranges() {
    // FunctionAnyArity(R1) ∩ FunctionAnyArity(R2) = FunctionAnyArity(R1 ∩ R2).
    let ctx = TypeCtx::new();
    let int = ctx.integer();
    let bin = ctx.binary();
    let union_int_bin = ops::sup(&ctx, int, bin);
    let any_arity_union = ctx.function_any_arity(union_int_bin);
    let any_arity_int = ctx.function_any_arity(int);
    let intersected = ops::inf(&ctx, any_arity_union, any_arity_int);
    assert!(ops::is_subtype(&ctx, intersected, any_arity_int));
    assert!(ops::is_subtype(&ctx, any_arity_int, intersected));
}

#[test]
fn function_any_arity_intersection_with_empty_range_is_empty() {
    let ctx = TypeCtx::new();
    let any_arity_int = ctx.function_any_arity(ctx.integer());
    let any_arity_atom = ctx.function_any_arity(ctx.atom_any());
    let intersected = ops::inf(&ctx, any_arity_int, any_arity_atom);
    assert!(ops::is_empty(&ctx, intersected));
}

#[test]
fn concrete_function_and_empty_any_arity_range_is_empty() {
    let ctx = TypeCtx::new();
    let one_arg_any_to_any = ctx.function(vec![ctx.any()], ctx.any());
    let any_arity_int = ctx.function_any_arity(ctx.integer());
    let any_arity_atom = ctx.function_any_arity(ctx.atom_any());
    let range_empty = ops::inf(&ctx, any_arity_int, any_arity_atom);
    // Precondition: the disjoint any-arity ranges collapse to canonical
    // bottom at the apply level, so the assertion below observes that
    // bottom (the structured mixed-path case is covered by
    // `concrete_function_and_structured_empty_any_arity_range_is_empty`).
    assert_eq!(
        range_empty,
        ctx.none(),
        "precondition: disjoint any-arity ranges collapse to bottom"
    );
    let intersected = ops::inf(&ctx, one_arg_any_to_any, range_empty);
    assert!(ops::is_empty(&ctx, intersected));
}

#[test]
fn concrete_function_and_structured_empty_any_arity_range_is_empty() {
    let ctx = TypeCtx::new();
    // A semantically empty but non-canonical range: {x} with an empty
    // component. Intersecting a concrete arrow with the any-arity
    // function over that range must decide empty through the structured
    // function-kind path, not through canonical bottom.
    let tuple_with_no_value = ctx.tuple(vec![ctx.none()]);
    assert_ne!(
        tuple_with_no_value,
        ctx.none(),
        "precondition: the range handle is not canonical bottom"
    );
    assert!(
        ops::is_empty(&ctx, tuple_with_no_value),
        "precondition: the range is semantically empty"
    );
    let one_arg_any_to_any = ctx.function(vec![ctx.any()], ctx.any());
    let structured_empty = ctx.function_any_arity(tuple_with_no_value);
    let intersected = ops::inf(&ctx, one_arg_any_to_any, structured_empty);
    assert!(ops::is_empty(&ctx, intersected));
}

#[test]
fn function_any_arity_semantically_empty_range_is_empty() {
    let ctx = TypeCtx::new();
    let tuple_with_no_value = ctx.tuple(vec![ctx.none()]);
    let any_arity_empty = ctx.function_any_arity(tuple_with_no_value);
    assert!(ops::is_empty(&ctx, any_arity_empty));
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
    use erly_symbols::{ModuleRef, TypeRef};

    let template = TypeCtx::new();
    let int = template.integer();

    let forked = template.fork();

    // Register a user-type body in the fork only. The body table is
    // observable across forks via `resolve_user_type_body`; the
    // template must not see the fork's registration.
    let r = TypeRef::new(
        ModuleRef::Erlang("forked_only".parse().unwrap()),
        "t".parse().unwrap(),
        0,
    );
    forked.define_body(&r, 0, int);

    assert_eq!(
        forked.resolve_user_type_body(&r, 0),
        Some(int),
        "fork sees its own body registration"
    );
    assert_eq!(
        template.resolve_user_type_body(&r, 0),
        None,
        "template must not see body registrations made in the fork"
    );

    // Symmetric: template-only registrations made AFTER the fork
    // must not leak back into the fork. (Mints before the fork are
    // shared via the cloned arena -- that's the fork contract.)
    let r2 = TypeRef::new(
        ModuleRef::Erlang("template_only_late".parse().unwrap()),
        "t".parse().unwrap(),
        0,
    );
    template.define_body(&r2, 0, int);
    assert_eq!(
        template.resolve_user_type_body(&r2, 0),
        Some(int),
        "template sees its own late registration"
    );
    assert_eq!(
        forked.resolve_user_type_body(&r2, 0),
        None,
        "fork must not see template registrations made after the fork"
    );
}

#[test]
fn fork_with_widening_overrides_widening_only() {
    use erly_types::WideningParams;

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

// --- Regression: FunctionAnyArity with a semantically-top range ----------
//
// `function_any_arity(R)` means "functions whose entire range is a subset
// of R". When `R` is semantically `any` -- even when it is interned as a
// distinct `Type` rather than `ctx.any()` -- the type IS the top of the
// function lattice (`function_any`), and every concrete function is a
// subtype of it.
//
// The `function_any_arity` constructor collapses the literal `ctx.any()`
// case to `function_any`, but a range like `¬(empty tuple)` BDD-reduces to
// `any` while interning at a different arena index, so it slips past that
// identity check and reaches the BDD function-kind decision as a genuine
// `FunctionAnyArity(¬empty)` atom. Before the fix, that atom decided
// emptiness differently from `function_any`, so two equal types gave
// different subtype answers against the same concrete function -- a
// soundness break surfacing as a `subtype_is_transitive` proptest failure.

#[test]
fn function_any_arity_with_top_range_behaves_like_function_any() {
    let ctx = TypeCtx::new();
    let int = ctx.integer();

    // A tuple with a `none` component is empty; its negation is `any`,
    // interned as `¬empty_tuple` rather than the canonical `ctx.any()`.
    let empty_tuple = ctx.tuple(vec![ctx.none(), ctx.binary()]);
    assert!(
        ops::is_empty(&ctx, empty_tuple),
        "tuple with none component is empty"
    );

    let r = ops::negate(&ctx, empty_tuple);
    assert!(
        ops::is_subtype(&ctx, ctx.any(), r) && ops::is_subtype(&ctx, r, ctx.any()),
        "negation of an empty type is semantically `any`"
    );

    let faa_r = ctx.function_any_arity(r);
    let function_any = ctx.function_any();
    let simple_fn = ctx.function(vec![int], int);

    // Precondition: the non-canonical top range keeps its distinct
    // FunctionAnyArity representation (only a literal-top range
    // collapses), so the subtype checks below exercise that branch.
    assert_ne!(
        faa_r, function_any,
        "function_any_arity(¬empty) must keep its distinct representation"
    );

    // `function_any_arity(top)` is the top of the function lattice.
    assert!(ops::is_subtype(&ctx, faa_r, function_any));
    assert!(ops::is_subtype(&ctx, function_any, faa_r));

    // Every concrete function is a subtype of it -- the bug made this false.
    assert!(
        ops::is_subtype(&ctx, simple_fn, faa_r),
        "(int -> int) must be a subtype of function_any_arity(top)"
    );

    // Equal types must give equal subtype answers against the same
    // concrete function: the transitivity invariant the proptest enforces.
    assert_eq!(
        ops::is_subtype(&ctx, simple_fn, faa_r),
        ops::is_subtype(&ctx, simple_fn, ctx.function_any_arity(ctx.any())),
        "function_any_arity(¬empty) and function_any_arity(any) must agree"
    );
    assert_eq!(
        ops::is_subtype(&ctx, simple_fn, faa_r),
        ops::is_subtype(&ctx, simple_fn, function_any),
        "function_any_arity(top) and function_any must agree"
    );
}

#[test]
fn function_any_arity_with_proper_range_still_constrains() {
    // Guardrail: a clean positive (non-top) range must NOT be reclassified
    // as `function_any`. `function_any_arity(integer)` is strictly narrower
    // than `function_any` -- the former is a subtype, but not the reverse.
    // (A concrete arrow `(int -> int)` is not a subtype of
    // `function_any_arity(integer)`, since it permits arbitrary behaviour
    // on non-int inputs; `function_any_arity(any)` is a different case: it
    // collapses to `function_any()`, of which every concrete arrow IS a
    // subtype. Both asymmetries are covered by
    // `function_any_arity_is_not_subtype_of_concrete_function`,
    // `function_any_arity_subtype_by_range_inclusion`, and
    // `function_any_arity_with_top_range_behaves_like_function_any`.)
    let ctx = TypeCtx::new();
    let int = ctx.integer();

    let faa_int = ctx.function_any_arity(int);
    let function_any = ctx.function_any();

    assert!(
        ops::is_subtype(&ctx, faa_int, function_any),
        "function_any_arity(integer) <: function_any"
    );
    assert!(
        !ops::is_subtype(&ctx, function_any, faa_int),
        "function_any is NOT a subtype of function_any_arity(integer): the \
         proper range must not be treated as top"
    );
}

/// A reversed integer range (`5..3`) contains no integers: OTP maps
/// reversed finite bounds to bottom (`erl_types.erl`). The lattice must
/// normalise it to `none()` at construction so the emptiness walk and the
/// rigid-leaf subtype shortcut never treat it as an inhabited concrete
/// integer type.
#[test]
fn a_reversed_integer_range_is_empty() {
    let ctx = TypeCtx::new();
    let reversed = ctx.int_range(IntRange {
        low: IntBound::Value(5),
        high: IntBound::Value(3),
    });
    assert!(ops::is_empty(&ctx, reversed), "5..3 has no inhabitants");
    assert_eq!(reversed, ctx.none(), "reversed range normalises to none()");
    // `none()` is a subtype of everything, so the rigid-leaf shortcut no
    // longer mis-classes the empty interval as a rigid concrete kind.
    assert!(ops::is_subtype(&ctx, reversed, ctx.atom_any()));
    assert!(ops::is_subtype(&ctx, reversed, ctx.integer()));
}
