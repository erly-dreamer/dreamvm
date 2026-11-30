//! `maps:merge/2` over the yielding path converts both maps with the lookup
//! identity context: a closure key merges as `=:=` merges it, and the right
//! side wins, exactly as pinned OTP 29 answers for two funs of the same
//! lambda taken from different generations of the same module
//! (`F1 =:= F2` is true and `map_size(maps:merge(#{F1 => a}, #{F2 => b}))`
//! is 1).

#![forbid(unsafe_code)]
#![allow(missing_docs, clippy::missing_errors_doc, clippy::missing_panics_doc)]

use std::sync::Arc;

use dreamvm_bif_stdlib::yielding_maps::Merge;
use dreamvm_core_bif::RegionOwnerBifExt;
use dreamvm_core_bif::yielding::{BifColdOutcome, CoreYieldStep, take_pending_cold_outcome};
use dreamvm_core_heap::cold_resources::ColdResourceTable;
use dreamvm_core_heap::ets_full::term_eq_exact_cross;
use dreamvm_core_heap::flatmap::alloc_flatmap_pairs_raw;
use dreamvm_core_heap::hamt::{
    alloc_empty_hamt_raw, hamt_get_in_heap, hamt_head_size, map_put_raw,
};
use dreamvm_core_heap::region::{HeapMut, RegionOwner};
use dreamvm_core_word::{
    AtomTable, CLOSURE_FLAG_HAS_MOD_ID, FunIdentity, FunIdentityTable, FunLambda, RawWord,
    TAG_BOXED,
};

/// A local fun of generation `mod_id`'s lambda 0, as `make_fun3` lays it out.
fn local_fun(heap: &mut HeapMut<'_>, mod_id: u32) -> RawWord {
    heap.alloc_closure(CLOSURE_FLAG_HAS_MOD_ID, u64::from(mod_id), &[])
}

#[test]
fn yielding_merge_keeps_one_association_for_equal_funs_across_generations() {
    let funs = Arc::new(FunIdentityTable::default());
    let atoms = Arc::new(AtomTable::with_bootstrap());
    atoms.attach_fun_table(Arc::clone(&funs));
    let m_atom = atoms.intern("m");
    // Two generations of the same module record the same lambda identity.
    funs.record(
        70,
        FunIdentity {
            module_atom: m_atom,
            uniq: [0x5A; 16],
            lambdas: Box::new([FunLambda {
                index: 0,
                old_uniq: -11,
                arity: 0,
            }]),
        },
    );
    funs.record(
        71,
        FunIdentity {
            module_atom: m_atom,
            uniq: [0x5A; 16],
            lambdas: Box::new([FunLambda {
                index: 0,
                old_uniq: -11,
                arity: 0,
            }]),
        },
    );

    let mut owner = RegionOwner::with_capacity(16384, 2048);
    let ((merged, fun_gen1, fun_gen2), _) = owner
        .with_bif_ctx(|ctx| {
            let fun_gen1 = local_fun(&mut ctx.heap, 70);
            let fun_gen2 = local_fun(&mut ctx.heap, 71);
            // Premise: the two funs are `=:=` through the identity context,
            // while their raw words (different generations) are not.
            assert!(term_eq_exact_cross(
                &ctx.heap,
                fun_gen1,
                &ctx.heap,
                fun_gen2,
                Some(&atoms)
            ));
            assert!(!term_eq_exact_cross(
                &ctx.heap, fun_gen1, &ctx.heap, fun_gen2, None
            ));

            // A contextual trie holding the generation-1 fun plus 33 fillers.
            let mut m1 = alloc_empty_hamt_raw(&mut ctx.heap);
            m1 = map_put_raw(&mut ctx.heap, Some(&atoms), m1, fun_gen1, RawWord::small(1)).unwrap();
            for k in 1000..=1032i64 {
                m1 = map_put_raw(
                    &mut ctx.heap,
                    Some(&atoms),
                    m1,
                    RawWord::small(k),
                    RawWord::small(k),
                )
                .unwrap();
            }
            // A flatmap holding the generation-2 fun plus distinct fillers.
            let m2 = alloc_flatmap_pairs_raw(
                &mut ctx.heap,
                &[
                    (fun_gen2, RawWord::small(2)),
                    (RawWord::small(2000), RawWord::small(0)),
                    (RawWord::small(2001), RawWord::small(0)),
                    (RawWord::small(2002), RawWord::small(0)),
                ],
            )
            .unwrap();

            let ret = Merge::start(ctx, &atoms, m1, m2);
            assert!(ret.is_cold_outcome(), "maps:merge/2 must yield here");
            let outcome = take_pending_cold_outcome().expect("yielding merge outcome");
            let BifColdOutcome::Yield {
                mut work,
                mut roots,
            } = *outcome
            else {
                panic!("expected a yielding merge continuation");
            };
            let mut resources = ColdResourceTable::new();
            let merged = loop {
                match work.step(ctx, &atoms, &mut resources, &mut roots, 10_000) {
                    CoreYieldStep::Complete { result, .. } => break result,
                    CoreYieldStep::BudgetExhausted { .. } | CoreYieldStep::Yielded { .. } => {}
                    CoreYieldStep::Failed { .. } => panic!("yielding merge failed"),
                    CoreYieldStep::Exception { .. }
                    | CoreYieldStep::GiveUp { .. }
                    | CoreYieldStep::Decline { .. } => {
                        panic!("yielding merge aborted")
                    }
                }
            };
            (merged, fun_gen1, fun_gen2)
        })
        .unwrap();

    // The right side wins on the shared key and no association duplicates.
    let ((fun_size, found_gen1, found_gen2), _) = owner
        .with_heap_mut(|heap| {
            let tail = heap.object_tail(merged, TAG_BOXED).expect("merged map");
            let size = hamt_head_size(tail);
            let found_gen1 = hamt_get_in_heap(heap, Some(&atoms), merged, fun_gen1);
            let found_gen2 = hamt_get_in_heap(heap, Some(&atoms), merged, fun_gen2);
            (size, found_gen1, found_gen2)
        })
        .unwrap();
    assert_eq!(fun_size, Some(37), "the shared fun key must merge into one");
    assert_eq!(
        found_gen1.ok(),
        Some(RawWord::small(2)),
        "the right side wins"
    );
    assert_eq!(found_gen2.ok(), Some(RawWord::small(2)));
}
