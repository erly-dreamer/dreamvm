//! Tests for the widening knobs the ctx is constructed with.
//!
//! The knobs are defined on `WideningParams` in
//! `crates/erly-types/src/widening.rs`; this suite pins each knob's
//! observable behaviour:
//!
//! - `set_size_limit`: a union of more atom-literal singletons than the
//!   limit collapses to `atom()`.
//! - `tuple_arity_widen`: a union spanning more distinct tuple arities than
//!   the limit collapses to `tuple()` (`tuple_any`).
//! - `expand_depth`: recursive user-type body unfolding respects the cap.
//! - `expand_limit`: a single lattice op whose BDD node count exceeds the
//!   cap is bounded -- it returns the conservative `any()` rather than
//!   running unbounded.
//!
//! In this arena API the knobs are set on a `WideningParams` value the ctx
//! is built with ([`TypeCtx::with_widening`]); a knob of `0` means
//! "uncapped" (so to isolate one path, set the other knobs to `0`, not to a
//! large sentinel). The default ctx (`TypeCtx::new`) carries the
//! `WideningPreset::Default` params, so widening is always active and
//! isolating one knob needs the all-zero `WideningParams` below.

use erly_symbols::{Atom, ModuleRef, TypeRef};
use erly_types::{TypeCtx, WideningParams, WideningPreset, ops};

fn type_ref(module: &str, name: &str, arity: u32) -> TypeRef {
    TypeRef::new(
        ModuleRef::Erlang(module.parse::<Atom>().unwrap()),
        name.parse::<Atom>().unwrap(),
        arity,
    )
}

/// A params value with every knob uncapped (`0`), so a test can enable
/// exactly the one knob it exercises.
fn uncapped() -> WideningParams {
    WideningParams {
        set_size_limit: 0,
        tuple_arity_widen: 0,
        expand_depth: 0,
        expand_limit: 0,
        solver_iteration_limit: 0,
    }
}

// --- set_size_limit -------------------------------------------------------

/// 33 distinct atom literals unioned with `set_size_limit = 32` collapse to
/// `atom()`. The widening fires in `union` before the BDD reducer.
#[test]
fn set_size_limit_collapses_atom_union_above_threshold() {
    let params = WideningParams {
        set_size_limit: 32,
        ..uncapped()
    };
    let ctx = TypeCtx::with_widening(params);
    let atoms: Vec<_> = (0..33)
        .map(|i| ctx.atom_lit(format!("atom_{i}").parse().unwrap()))
        .collect();

    let widened = ctx.union(atoms);
    assert_eq!(
        widened,
        ctx.atom_any(),
        "33 atom literals with set_size_limit=32 must widen to atom()"
    );
}

/// At the exact limit the union stays explicit -- the cap is exceeded only
/// strictly above it.
#[test]
fn set_size_limit_preserves_union_at_threshold() {
    let params = WideningParams {
        set_size_limit: 32,
        ..uncapped()
    };
    let ctx = TypeCtx::with_widening(params);
    let atoms: Vec<_> = (0..32)
        .map(|i| ctx.atom_lit(format!("atom_{i}").parse().unwrap()))
        .collect();

    let unioned = ctx.union(atoms);
    assert_ne!(
        unioned,
        ctx.atom_any(),
        "32 atom literals at the limit must NOT widen"
    );
}

/// With the knob uncapped (`0`), even a large atom union stays explicit.
#[test]
fn set_size_limit_uncapped_keeps_large_union_explicit() {
    let ctx = TypeCtx::with_widening(uncapped());
    let atoms: Vec<_> = (0..50)
        .map(|i| ctx.atom_lit(format!("atom_{i}").parse().unwrap()))
        .collect();

    let unioned = ctx.union(atoms);
    assert_ne!(
        unioned,
        ctx.atom_any(),
        "with set_size_limit=0 (uncapped) a 50-entry union stays explicit"
    );
}

/// Duplicate atom-literal operands are one distinct member: a union of
/// the same literal many times stays explicit even under a one-member
/// cap, matching the documented distinct-literal counting.
#[test]
fn set_size_limit_counts_distinct_literals_not_operand_positions() {
    let params = WideningParams {
        set_size_limit: 1,
        ..uncapped()
    };
    let ctx = TypeCtx::with_widening(params);

    // One distinct literal, repeated: a one-member set, no widening.
    let ok = ctx.atom_lit(Atom::known("ok"));
    let repeated = ctx.union(vec![ok; 33]);
    assert_ne!(
        repeated,
        ctx.atom_any(),
        "33 copies of one literal are one distinct member and must not widen"
    );
    assert_eq!(repeated, ok);
}

/// The convergence knobs are caller-union policy: a user union of two
/// distinct literals above a one-member cap widens to `atom()`, but the
/// fixed `boolean()` builtin keeps its exact two-literal shape.
#[test]
fn set_size_limit_widens_user_unions_but_not_the_boolean_builtin() {
    let params = WideningParams {
        set_size_limit: 1,
        ..uncapped()
    };
    let ctx = TypeCtx::with_widening(params);
    let t = ctx.atom_lit(Atom::known("true"));
    let f = ctx.atom_lit(Atom::known("false"));

    assert_eq!(
        ctx.union(vec![t, f]),
        ctx.atom_any(),
        "two distinct literals over a one-member cap widen a user union"
    );
    assert_ne!(
        ctx.boolean(),
        ctx.atom_any(),
        "the boolean() builtin must not inherit caller union widening"
    );
    assert_eq!(
        ctx.boolean(),
        ops::sup(&ctx, t, f),
        "boolean() stays exactly true | false"
    );
}

// --- tuple_arity_widen ----------------------------------------------------

/// 17 tuples with distinct arities (1..=17) under `tuple_arity_widen = 16`
/// collapse to `tuple()`.
#[test]
fn tuple_arity_widen_collapses_distinct_arities_above_threshold() {
    let params = WideningParams {
        tuple_arity_widen: 16,
        ..uncapped()
    };
    let ctx = TypeCtx::with_widening(params);
    let any = ctx.any();
    let tuples: Vec<_> = (1..=17).map(|n| ctx.tuple(vec![any; n])).collect();

    let widened = ctx.union(tuples);
    assert_eq!(
        widened,
        ctx.tuple_any(),
        "17 distinct tuple arities with tuple_arity_widen=16 must widen to tuple()"
    );
}

/// At the exact limit the union stays explicit.
#[test]
fn tuple_arity_widen_preserves_union_at_threshold() {
    let params = WideningParams {
        tuple_arity_widen: 16,
        ..uncapped()
    };
    let ctx = TypeCtx::with_widening(params);
    let any = ctx.any();
    let tuples: Vec<_> = (1..=16).map(|n| ctx.tuple(vec![any; n])).collect();

    let unioned = ctx.union(tuples);
    assert_ne!(
        unioned,
        ctx.tuple_any(),
        "16 distinct tuple arities at the limit must NOT widen"
    );
}

/// Multiple tuples of the *same* arity do not count as distinct arities;
/// five tuples all of arity 2 stay explicit even with the limit at 1.
#[test]
fn tuple_arity_widen_counts_distinct_arities_only() {
    let params = WideningParams {
        tuple_arity_widen: 1,
        ..uncapped()
    };
    let ctx = TypeCtx::with_widening(params);
    let any = ctx.any();
    let tuples: Vec<_> = (0..5).map(|_| ctx.tuple(vec![any, any])).collect();

    let unioned = ctx.union(tuples);
    assert_ne!(
        unioned,
        ctx.tuple_any(),
        "5 tuples of the same arity 2 must NOT trip a distinct-arity limit of 1"
    );
}

/// Mixed input: a few atoms plus many distinct-arity tuples widens the
/// tuple part to `tuple_any` while leaving the atoms intact.
#[test]
fn mixed_widening_only_collapses_kinds_above_their_threshold() {
    let params = WideningParams {
        set_size_limit: 16,
        tuple_arity_widen: 4,
        ..uncapped()
    };
    let ctx = TypeCtx::with_widening(params);
    let any = ctx.any();
    let mut input = vec![
        ctx.atom_lit("ok".parse().unwrap()),
        ctx.atom_lit("error".parse().unwrap()),
    ];
    input.extend((1..=6).map(|n| ctx.tuple(vec![any; n])));

    let widened = ctx.union(input);
    // Tuple arities (1..=6) exceed 4 -> tuple part becomes tuple_any.
    // Atom-literal count (2) under 16 -> atoms preserved.
    let expected = ctx.union(vec![
        ctx.atom_lit("ok".parse().unwrap()),
        ctx.atom_lit("error".parse().unwrap()),
        ctx.tuple_any(),
    ]);
    assert_eq!(
        widened, expected,
        "atom literals stay explicit; tuple arities widen to tuple_any"
    );
}

// --- expand_depth ---------------------------------------------------------

/// With expansion permitted, the lattice unfolds a `UserType m:t/0` whose
/// body is `none()` and proves the type empty.
#[test]
fn expand_depth_permits_user_type_body_expansion() {
    let params = WideningParams {
        expand_depth: 8,
        ..uncapped()
    };
    let ctx = TypeCtx::with_widening(params);
    let r = type_ref("m", "t", 0);
    ctx.define_body(&r, 0, ctx.none());
    let user = ctx.user_type(r, vec![]);

    assert!(
        ops::is_empty(&ctx, user),
        "with expand_depth permitting unfolding, UserType m:t/0 = none() is empty"
    );
}

/// A self-referential `UserType m:t/0` whose body refers back to itself
/// terminates through the emptiness machinery's optimistic assumption cut:
/// `user_types_empty` enters the `expand_depth` guard once, resolves the
/// body (which is the same handle), seeds the type as assumed-empty, and
/// the recursive reference inside the body hits that assumption before any
/// second guard is created. The optimistic fixpoint proves the direct
/// cycle empty.
#[test]
fn direct_self_referential_body_resolves_via_assumption_cut() {
    let params = WideningParams {
        expand_depth: 4,
        ..uncapped()
    };
    let ctx = TypeCtx::with_widening(params);
    let r = type_ref("m", "t", 0);
    // Body is the type itself: m:t() = m:t().
    let user = ctx.user_type(r.clone(), vec![]);
    ctx.define_body(&r, 0, user);

    assert!(
        ops::is_empty(&ctx, user),
        "the direct self-cycle resolves empty through the assumption cut"
    );
}

/// A chain of distinct user types `c0() = c1() = ... = c8() = none()`
/// unfolds one fresh handle per level, so the assumption cut never fires
/// and only the `expand_depth` guard can stop the descent. Uncapped, the
/// chain unfolds to `none()` and is proven empty; with `expand_depth = 4`
/// the guard stops the descent and the answer is the conservative
/// not-proven-empty. The two outcomes together show the cap is what
/// bounded the query.
#[test]
fn expand_depth_caps_unfolding_of_a_type_chain() {
    let build_chain = |ctx: &TypeCtx| -> erly_types::Type {
        let refs: Vec<_> = (0..=8)
            .map(|i| type_ref("m", &format!("chain_level_{i}"), 0))
            .collect();
        for window in refs.windows(2) {
            let next = ctx.user_type(window[1].clone(), vec![]);
            ctx.define_body(&window[0], 0, next);
        }
        ctx.define_body(&refs[8], 0, ctx.none());
        ctx.user_type(refs[0].clone(), vec![])
    };

    let uncapped_ctx = TypeCtx::with_widening(uncapped());
    let t0 = build_chain(&uncapped_ctx);
    assert!(
        ops::is_empty(&uncapped_ctx, t0),
        "uncapped chain unfolds to none() and is proven empty"
    );

    let capped_params = WideningParams {
        expand_depth: 4,
        ..uncapped()
    };
    let capped_ctx = TypeCtx::with_widening(capped_params);
    let t0_capped = build_chain(&capped_ctx);
    assert!(
        !ops::is_empty(&capped_ctx, t0_capped),
        "depth-capped chain stays conservative (not proven empty)"
    );
}

/// A function type whose domain unfolds to `none()` through an alias
/// chain is inhabited: an arrow over an empty domain is satisfied
/// vacuously by every function (Frisch's subset rule requires a non-empty
/// candidate domain). When `expand_depth` stops the domain proof, the
/// subset walk must give up instead of reading the undecided "not
/// proven empty" domain as inhabited and claiming the line empty from
/// the `none()` range.
#[test]
fn function_domain_at_the_unfold_limit_stays_conservative() {
    let build = |ctx: &TypeCtx| -> erly_types::Type {
        // -type a() :: b().  -type b() :: none().
        let b = type_ref("m", "b", 0);
        let a = type_ref("m", "a", 0);
        ctx.define_body(&a, 0, ctx.user_type(b.clone(), vec![]));
        ctx.define_body(&b, 0, ctx.none());
        ctx.function(vec![ctx.user_type(a, vec![])], ctx.none())
    };

    let free_ctx = TypeCtx::with_widening(uncapped());
    assert!(
        !ops::is_empty(&free_ctx, build(&free_ctx)),
        "uncapped: the empty domain proves vacuous inhabitation"
    );

    let capped = TypeCtx::with_widening(WideningParams {
        expand_depth: 1,
        ..uncapped()
    });
    assert!(
        !ops::is_empty(&capped, build(&capped)),
        "a domain proof at the unfold limit gives up instead of claiming empty"
    );
}

// --- expand_limit ---------------------------------------------------------

#[test]
fn expand_limit_bounds_large_construction() {
    // Two wide unions of distinct atom literals; their `sup` is a genuinely
    // large BDD, not a value that collapses to none()/any() via a
    // short-circuit rule.
    let build_operands = |ctx: &TypeCtx| -> (erly_types::Type, erly_types::Type) {
        let lits = |pre: &str| -> Vec<erly_types::Type> {
            (0..200)
                .map(|i| ctx.atom_lit(format!("{pre}_{i}").parse().unwrap()))
                .collect()
        };
        (ctx.union(lits("a")), ctx.union(lits("b")))
    };

    // The cap is sized between the two stages' op costs so the test pins
    // which op trips it: each operand union is its own top-level op and
    // stays precise under the cap, and the single final `sup` is the op
    // that exceeds it and falls back to the conservative `any()`.
    let tight = WideningParams {
        expand_limit: 160,
        ..uncapped()
    };
    let generous = WideningParams {
        expand_limit: 0, // uncapped
        ..uncapped()
    };

    let tight_ctx = TypeCtx::with_widening(tight);
    let (left, right) = build_operands(&tight_ctx);
    assert_ne!(
        left,
        tight_ctx.any(),
        "operand construction must stay precise under the cap"
    );
    assert_ne!(
        right,
        tight_ctx.any(),
        "operand construction must stay precise under the cap"
    );
    let bounded = ops::sup(&tight_ctx, left, right);
    assert_eq!(
        bounded,
        tight_ctx.any(),
        "expand_limit must short-circuit the wide sup to the any() fallback"
    );

    let generous_ctx = TypeCtx::with_widening(generous);
    let (uncapped_left, uncapped_right) = build_operands(&generous_ctx);
    let precise = ops::sup(&generous_ctx, uncapped_left, uncapped_right);
    // Uncapped, the union is a precise, non-trivial type -- neither extreme.
    assert_ne!(
        precise,
        generous_ctx.any(),
        "uncapped sup is precise, not any()"
    );
    assert_ne!(precise, generous_ctx.none(), "uncapped sup is non-empty");
}

/// The leaf emptiness query is bounded like `sup` / `inf`: its nested
/// BDD work (here, the per-component tuple merge) charges the shared
/// counter, and once that counter passes the cap the wrapper returns the
/// conservative "not provably empty" instead of trusting an answer
/// decided over budget.
#[test]
fn expand_limit_bounds_the_leaf_emptiness_query() {
    let params = WideningParams {
        expand_limit: 4,
        ..uncapped()
    };
    let ctx = TypeCtx::with_widening(params);
    let uncapped_ctx = TypeCtx::with_widening(uncapped());

    // Eight components with one empty member: the tuple merge loop
    // charges one apply visit per component before its emptiness check
    // fires, so the leaf decides "empty" only after the counter passed
    // the cap of four. The other components are distinct literals so
    // each merge visit is uncached work.
    let build = |ctx: &TypeCtx| {
        let mut components: Vec<erly_types::Type> = (0..8)
            .map(|i| ctx.atom_lit(format!("c_{i}").parse::<Atom>().unwrap()))
            .collect();
        components[3] = ctx.none();
        ctx.tuple(components)
    };
    let capped_t = build(&ctx);
    let uncapped_t = build(&uncapped_ctx);

    assert!(
        ops::is_empty(&uncapped_ctx, uncapped_t),
        "the tuple is genuinely empty when the walk is uncapped"
    );
    assert!(
        !ops::is_empty(&ctx, capped_t),
        "an over-budget leaf query stays conservative (not provably empty)"
    );
}

/// The subtype / emptiness paths now establish a top-level `BddOpScope`, so
/// the per-op node counter is reset on entry and the `expand_limit` bounds
/// the `a & ~b` construction the same way it bounds `sup` / `inf`. This test
/// pins the *no-corruption* property: a batch of subtype queries under a
/// live (non-zero) cap leaves a subsequent precise lattice fact intact. It
/// guards against a future change that wires these paths into the counter
/// incorrectly (e.g. leaking a non-reset count into the next op).
#[test]
fn subtype_queries_do_not_leak_node_count() {
    // A direct per-query reset witness: each subtype query below does
    // real BDD construction work (a few uncached apply visits) but
    // comfortably under the cap on its own. The batch's cumulative work
    // is far over the cap, so if the counter leaked across queries the
    // cap would trip mid-batch and later queries would return the
    // conservative `false` instead of the precise `true` answers
    // asserted below. (A 0 cap would no-op the whole guard and defeat
    // the test, so the cap is non-zero.)
    let params = WideningParams {
        expand_limit: 30,
        ..uncapped()
    };
    let ctx = TypeCtx::with_widening(params);

    // A batch of subtype queries, each constructing `a & ~b` with a
    // true (precise) answer.
    for n in 0..50 {
        let a = ctx.tuple(vec![ctx.integer(), ctx.integer()]);
        let b = ctx.tuple(vec![ctx.number(), ctx.number()]);
        assert!(
            ops::is_subtype(&ctx, a, b),
            "query {n}: (int, int) <: (number, number) must stay precise; \
             a conservative false here means the counter leaked across queries"
        );
    }

    // After all that work, a precise lattice fact must still compute
    // correctly: `integer() <: number()`. If the counter had leaked, this
    // could spuriously widen and break.
    let int = ctx.integer();
    let num = ctx.number();
    assert!(
        ops::is_subtype(&ctx, int, num),
        "integer() <: number() must hold after a batch of subtype queries"
    );
    assert!(
        !ops::is_empty(&ctx, int),
        "integer() is non-empty after a batch of subtype queries"
    );
}

// --- preset sanity --------------------------------------------------------

/// The named presets carry the documented knob values; `Default` is what
/// `TypeCtx::new` installs.
#[test]
fn presets_carry_documented_knobs() {
    let ctx = TypeCtx::new();
    assert_eq!(ctx.widening(), WideningPreset::Default.params());

    let tight = WideningPreset::Tight.params();
    assert_eq!(tight.set_size_limit, 8);
    assert_eq!(tight.tuple_arity_widen, 4);

    let dz = WideningPreset::DialyzerCompat.params();
    assert_eq!(dz.set_size_limit, 13, "mirrors OTP ?SET_LIMIT");
    assert_eq!(dz.tuple_arity_widen, 8, "mirrors OTP ?TUPLE_ARITY_LIMIT");
    assert_eq!(dz.expand_limit, 10_000, "mirrors OTP ?EXPAND_LIMIT");
}
