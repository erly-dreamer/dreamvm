//! Microbenches for BDD apply throughput, emptiness checking, and
//! substitution.
//!
//! Inputs are drawn from patterns that appear in real OTP typespecs and
//! Gleam library signatures -- not random adversarial data. The goal is
//! to catch regressions in the hot inner loop of the lattice, not to
//! find worst-case inputs.
//!
//! Measured:
//! - `bdd_union`: repeated pairwise `sup` over atom-literal types (a large
//!   union typespec, e.g. an OTP return that is a union of 30+ atoms).
//! - `ctx_union`: the public balanced n-ary reducer over the same
//!   30-atom workload, with computed BDD pairs warm so reduction overhead
//!   remains visible.
//! - `bdd_intersection`: an identity control (both handles are the same
//!   interned union, so the equal-handle fast path answers) and distinct
//!   same-size atom-literal unions whose apply walk merges branch by
//!   branch. Each call prepares a fresh context and operands so no
//!   cross-call memo table answers after the first `inf`; plus a cold
//!   tuple-specificity intersection that should return the existing
//!   concrete operand.
//! - `bdd_negation`: `negate` on a union (a subtype-check intermediate).
//! - `emptiness_check`: `is_empty` on pre-reduced terminal controls (a
//!   cross-kind-disjoint intersection and a self-negation, both collapsed
//!   into terminal shapes before the timed call), plus a many-map
//!   intersection whose walk folds required/optional shape indexes.
//! - `substitution`: `substitute_params` on a parametric type body (a
//!   UserType expansion inside a solver).
//! - `substitution_sparse_compound`: one changed parameter among many
//!   unaffected named-type atoms (the copy-on-change workload).
//! - `recursive_named_type_emptiness`: repeated expansion of a parameterized
//!   recursive alias whose immutable argument payload crosses BDD snapshots.
//! - `fork_populated_ctx`: repeated isolated forks of a populated template,
//!   exercising the snapshot-sharing path used by `fresh_ctx`.

use criterion::{BatchSize, Criterion, criterion_group, criterion_main};
use erly_symbols::{Atom, ModuleRef, TypeRef};
use erly_types::{IntRange, MapShape, ParamId, Type, TypeCtx, ops, substitute_params};
use std::collections::HashMap;
use std::hint::black_box;

/// Build a union of N distinct atom literals sharing a name prefix.
fn atom_union(ctx: &TypeCtx, prefix: &str, n: usize) -> Type {
    let atoms: Vec<Type> = (0..n)
        .map(|i| ctx.atom_lit(format!("{prefix}_atom_{i}").parse().unwrap()))
        .collect();
    atoms
        .into_iter()
        .reduce(|acc, t| ops::sup(ctx, acc, t))
        .unwrap_or_else(|| ctx.none())
}

/// Build a union of N distinct small integer singleton ranges.
fn int_union(ctx: &TypeCtx, n: usize) -> Type {
    let ints: Vec<Type> = (0..n as i64)
        .map(|i| ctx.int_range(IntRange::singleton(i as i128)))
        .collect();
    ints.into_iter()
        .reduce(|acc, t| ops::sup(ctx, acc, t))
        .unwrap_or_else(|| ctx.none())
}

fn bench_bdd_union_atoms(c: &mut Criterion) {
    let ctx = TypeCtx::new();
    let atoms: Vec<Type> = (0..30)
        .map(|i| ctx.atom_lit(format!("tag_{i}").parse().unwrap()))
        .collect();

    c.bench_function("bdd_union_30_atoms", |b| {
        b.iter(|| {
            atoms
                .iter()
                .copied()
                .reduce(|acc, t| ops::sup(&ctx, acc, t))
                .unwrap_or_else(|| ctx.none())
        });
    });
}

fn bench_ctx_balanced_union_atoms(c: &mut Criterion) {
    let ctx = TypeCtx::new();
    let atoms: Vec<Type> = (0..30)
        .map(|i| ctx.atom_lit(format!("balanced_tag_{i}").parse().unwrap()))
        .collect();

    c.bench_function("ctx_union_30_atoms_balanced", |b| {
        b.iter(|| ctx.union(atoms.clone()));
    });
}

fn bench_bdd_intersection(c: &mut Criterion) {
    // Both cases prepare a fresh context and operands per timed call, so
    // no cross-call memo table answers the query after the first `inf`.
    //
    // Identity control: the setup interns the same literals twice, so
    // the two handles are equal and the apply fast path answers without
    // branch work.
    c.bench_function("bdd_intersection_identical_atom_unions", |b| {
        b.iter_batched_ref(
            || {
                let ctx = TypeCtx::new();
                let t = atom_union(&ctx, "same", 20);
                (ctx, t)
            },
            |(ctx, t)| {
                let merged = ops::inf(ctx, *t, *t);
                black_box(merged)
            },
            BatchSize::SmallInput,
        );
    });

    // Distinct atom-literal unions of the same size: the apply walk must
    // compare and merge branch by branch.
    c.bench_function("bdd_intersection_distinct_atom_unions", |b| {
        b.iter_batched_ref(
            || {
                let ctx = TypeCtx::new();
                let left = atom_union(&ctx, "left", 20);
                let right = atom_union(&ctx, "right", 20);
                (ctx, left, right)
            },
            |(ctx, left, right)| {
                let merged = ops::inf(ctx, *left, *right);
                black_box(merged)
            },
            BatchSize::SmallInput,
        );
    });
}

fn bench_bdd_intersection_compound_specificity(c: &mut Criterion) {
    // Times the cold tuple-specificity merge path. Whether the result
    // reuses the concrete operand handle is asserted separately by
    // `compound_specificity_intersections_reuse_operand_handles` in
    // `src/bdd/apply.rs`; this benchmark only measures the timing.
    c.bench_function("bdd_intersection_tuple_any_with_128_tuple", |b| {
        b.iter_batched_ref(
            || {
                let ctx = TypeCtx::new();
                let concrete = ctx.tuple(vec![ctx.integer(); 128]);
                let tuple_any = ctx.tuple_any();
                (ctx, tuple_any, concrete)
            },
            |(ctx, tuple_any, concrete)| {
                let merged = ops::inf(ctx, *tuple_any, *concrete);
                black_box((merged, *concrete))
            },
            BatchSize::SmallInput,
        );
    });
}

fn bench_bdd_negation(c: &mut Criterion) {
    let ctx = TypeCtx::new();
    let t = atom_union(&ctx, "neg", 20);

    c.bench_function("bdd_negation_atom_union", |b| {
        b.iter(|| ops::negate(&ctx, t));
    });
}

fn bench_emptiness_check_always_empty(c: &mut Criterion) {
    let ctx = TypeCtx::new();
    // atom_union(20) & integer() -- always empty by cross-kind disjointness.
    let atom_t = atom_union(&ctx, "empty", 20);
    let int_t = ctx.integer();
    let t = ops::inf(&ctx, atom_t, int_t);

    c.bench_function("emptiness_check_atom_inter_int", |b| {
        b.iter(|| ops::is_empty(&ctx, t));
    });
}

fn bench_emptiness_check_self_negation(c: &mut Criterion) {
    let ctx = TypeCtx::new();
    // A & ~A = none() for any A.
    let t = int_union(&ctx, 15);
    let neg = ops::negate(&ctx, t);
    let inter = ops::inf(&ctx, t, neg);

    c.bench_function("emptiness_check_self_negation", |b| {
        b.iter(|| ops::is_empty(&ctx, inter));
    });
}

fn bench_emptiness_check_many_map_shapes(c: &mut Criterion) {
    let ctx = TypeCtx::new();
    let keys: Vec<Type> = (0..64)
        .map(|index| {
            ctx.atom_lit(
                format!("map_key_{index}")
                    .parse()
                    .expect("benchmark atom is valid"),
            )
        })
        .collect();
    let maps: Vec<Type> = (0..24)
        .map(|map_index| {
            let required = (0..12)
                .map(|entry_index| {
                    let key = keys[(map_index * 5 + entry_index) % keys.len()];
                    (key, ctx.integer())
                })
                .collect();
            let optional = (0..8)
                .map(|entry_index| {
                    let key = keys[(map_index * 7 + entry_index + 32) % keys.len()];
                    (key, ctx.atom_any())
                })
                .collect();
            ctx.map_with_shape(MapShape {
                required,
                optional,
                rest: Some((ctx.atom_any(), ctx.any())),
            })
        })
        .collect();
    let intersection = ctx.intersection(maps);

    c.bench_function("emptiness_check_24_map_shapes", |b| {
        b.iter(|| black_box(ops::is_empty(&ctx, intersection)));
    });
}

fn bench_substitution(c: &mut Criterion) {
    let ctx = TypeCtx::new();

    // Body: union of Param(0)..Param(4), each intersected with a distinct
    // atom so the BDD has non-trivial structure.
    let params: Vec<Type> = (0..5u32).map(|i| ctx.param(i)).collect();
    let tags: Vec<Type> = (0..5usize)
        .map(|i| ctx.atom_lit(format!("tag_{i}").parse().unwrap()))
        .collect();
    let body = params
        .iter()
        .zip(tags.iter())
        .map(|(&p, &tag)| ops::inf(&ctx, p, tag))
        .reduce(|acc, t| ops::sup(&ctx, acc, t))
        .unwrap_or_else(|| ctx.none());

    // Substitution map: each Param(i) -> a distinct 10-element atom union.
    let subst: HashMap<ParamId, Type> = (0..5u32)
        .map(|i| (ParamId(i), atom_union(&ctx, "subst", 10)))
        .collect();

    c.bench_function("substitution_5_params_into_10_atom_unions", |b| {
        b.iter(|| substitute_params(&ctx, body, &subst));
    });
}

fn bench_empty_substitution(c: &mut Criterion) {
    let ctx = TypeCtx::new();
    let body = (0..16u32)
        .map(|i| ctx.param(i))
        .reduce(|acc, t| ops::sup(&ctx, acc, t))
        .unwrap_or_else(|| ctx.none());
    let subst = HashMap::new();

    c.bench_function("substitution_empty_map", |b| {
        b.iter(|| substitute_params(&ctx, body, &subst));
    });
}

fn bench_sparse_compound_substitution(c: &mut Criterion) {
    let ctx = TypeCtx::new();
    let concrete_arg = ctx.tuple(vec![ctx.integer(), ctx.proper_list(ctx.atom_any())]);
    let mut named_types: Vec<Type> = (0..64)
        .map(|index| {
            ctx.user_type(
                TypeRef::new(
                    ModuleRef::erlang("benchmark_types"),
                    Atom::known(&format!("named_{index}")),
                    1,
                ),
                vec![concrete_arg],
            )
        })
        .collect();
    // One argument changes; the other 64 compound named-type atoms are
    // traversed but should retain their existing vectors and interned IDs.
    named_types.push(ctx.user_type(
        TypeRef::new(
            ModuleRef::erlang("benchmark_types"),
            Atom::known("parameterised"),
            1,
        ),
        vec![ctx.param(0)],
    ));
    let body = ctx.union(named_types);
    let subst = [(ParamId(0), ctx.binary())].into_iter().collect();

    c.bench_function("substitution_sparse_compound_named_types", |b| {
        b.iter(|| black_box(substitute_params(&ctx, body, &subst)));
    });
}

fn bench_recursive_parameterized_named_type_emptiness(c: &mut Criterion) {
    let ctx = TypeCtx::new();
    let arity = 32_u8;
    let type_ref = TypeRef::new(
        ModuleRef::erlang("benchmark_types"),
        Atom::known("recursive"),
        arity,
    );
    let params: Vec<Type> = (0..u32::from(arity))
        .map(|index| ctx.param(index))
        .collect();
    let recursive_body = ctx.user_type(type_ref.clone(), params);
    ctx.define_body(&type_ref, arity as usize, recursive_body);
    let args: Vec<Type> = (0..u32::from(arity))
        .map(|index| {
            if index.is_multiple_of(2) {
                ctx.integer()
            } else {
                ctx.atom_any()
            }
        })
        .collect();
    let instantiated = ctx.user_type(type_ref, args);

    c.bench_function("recursive_named_type_emptiness_32_args", |b| {
        b.iter(|| black_box(ops::is_empty(&ctx, instantiated)));
    });
}

fn bench_fork_populated_ctx(c: &mut Criterion) {
    let template = TypeCtx::new();
    for index in 0..4_096 {
        let atom = template.atom_lit(
            format!("fork_atom_{index}")
                .parse()
                .expect("benchmark atom is valid"),
        );
        let reference = TypeRef::new(
            ModuleRef::erlang("benchmark_types"),
            Atom::known(&format!("fork_type_{index}")),
            0,
        );
        template.define_body(&reference, 0, atom);
    }

    // Freeze the populated local stores before measurement. This is the
    // steady-state path used when a cached template serves repeated forks.
    drop(template.fork());

    c.bench_function("fork_populated_ctx_4096_entries", |b| {
        b.iter(|| black_box(template.fork()));
    });
}

criterion_group!(
    benches,
    bench_bdd_union_atoms,
    bench_ctx_balanced_union_atoms,
    bench_bdd_intersection,
    bench_bdd_intersection_compound_specificity,
    bench_bdd_negation,
    bench_emptiness_check_always_empty,
    bench_emptiness_check_self_negation,
    bench_emptiness_check_many_map_shapes,
    bench_substitution,
    bench_empty_substitution,
    bench_sparse_compound_substitution,
    bench_recursive_parameterized_named_type_emptiness,
    bench_fork_populated_ctx,
);
criterion_main!(benches);
