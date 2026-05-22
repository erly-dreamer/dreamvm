//! Tests for the widening knobs the ctx is constructed with.
//!
//! Mirrors the design points in the scope doc's Widening section:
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
//! `WideningPreset::Default` params, so widening is always active -- there
//! is no separate "no widening guard" mode the way the salsa-era
//! thread-local API had.

use rizer_symbols::{Atom, ModuleRef, TypeRef};
use rizer_types::{TypeCtx, WideningParams, WideningPreset, ops};

fn type_ref(module: &str, name: &str, arity: u8) -> TypeRef {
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

/// A self-referential `UserType m:t/0` whose body refers back to itself is
/// bounded by `expand_depth` rather than recursing forever. The cap makes
/// the unfolding terminate with a conservative answer.
#[test]
fn expand_depth_bounds_self_referential_unfolding() {
    let params = WideningParams {
        expand_depth: 4,
        ..uncapped()
    };
    let ctx = TypeCtx::with_widening(params);
    let r = type_ref("m", "t", 0);
    // Body is the type itself: m:t() = m:t(). Without a depth cap this is an
    // infinite unfold; the cap must make it terminate.
    let user = ctx.user_type(r.clone(), vec![]);
    ctx.define_body(&r, 0, user);

    // The assertion is termination: the call returns rather than blowing the
    // stack. The answer is conservative (not-empty) once the cap is hit.
    let _ = ops::is_empty(&ctx, user);
}

// --- expand_limit ---------------------------------------------------------

/// A single `sup` whose in-flight BDD node count exceeds a tight
/// `expand_limit` is bounded: the op short-circuits to the conservative
/// `any()` fallback rather than constructing the precise (large) BDD. With
/// the cap uncapped (`0`) the same construction returns a precise,
/// non-trivial result. Convergence knobs are off so the only effect under
/// test is the expand-limit guard.
#[test]
fn expand_limit_bounds_large_construction() {
    // Two wide unions of distinct tuple/atom shapes, offset so they are not
    // each other's complement -- their `sup` is a genuinely large BDD, not a
    // value that collapses to none()/any() via a short-circuit rule.
    let build = |params: WideningParams| -> rizer_types::Type {
        let ctx = TypeCtx::with_widening(params);
        let any = ctx.any();
        let wide = |off: usize| {
            let v: Vec<_> = (1..=30)
                .map(|n| {
                    let t = ctx.tuple(vec![any; (n + off) % 7 + 1]);
                    let lit = ctx.atom_lit(format!("k_{}", n + off).parse().unwrap());
                    ctx.union(vec![t, lit])
                })
                .collect();
            ctx.union(v)
        };
        ops::sup(&ctx, wide(0), wide(3))
    };

    let tight = WideningParams {
        expand_limit: 1,
        ..uncapped()
    };
    let generous = WideningParams {
        expand_limit: 0, // uncapped
        ..uncapped()
    };

    let bounded = build(tight);
    let precise = build(generous);

    let ctx = TypeCtx::with_widening(generous);
    // Uncapped, the union is a precise, non-trivial type -- neither extreme.
    assert_ne!(precise, ctx.any(), "uncapped sup is precise, not any()");
    assert_ne!(precise, ctx.none(), "uncapped sup is non-empty");
    // With a cap of 1, the in-flight node count crosses it long before the
    // op finishes, so the guard short-circuits to the conservative
    // over-limit fallback `any()`. This is the load-bearing assertion: it
    // proves the bound actually fired (a vacuous pass would leave `bounded`
    // equal to `precise`).
    assert_eq!(
        bounded,
        ctx.any(),
        "expand_limit=1 must short-circuit the wide sup to the any() fallback"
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
    // Generous enough that the genuine queries below stay precise, but
    // non-zero so the counter machinery is live (a 0 cap would no-op the
    // whole guard and defeat the test).
    let params = WideningParams {
        expand_limit: 50_000,
        ..uncapped()
    };
    let ctx = TypeCtx::with_widening(params);
    let any = ctx.any();

    // A batch of subtype queries, each constructing `a & ~b`.
    for n in 0..50 {
        let a = ctx.tuple(vec![any; n % 5 + 1]);
        let b = ctx.atom_lit(format!("q_{n}").parse().unwrap());
        // A tuple is never a subtype of an atom literal.
        assert!(!ops::is_subtype(&ctx, a, b));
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
