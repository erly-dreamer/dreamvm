//! Semantic occupancy and original-block sizing at the owning GC boundary.

use core::convert::Infallible;

use super::*;

fn build(
    heap: &mut ProcessHeap,
    lease: &SchedulerTermLease,
    plan: PreparedTermBuildPlan,
) -> ExecutionWord {
    let mut result = heap.with_term_scope(|scope| scope.nil());
    heap.with_term_scope(|mut scope| {
        scope
            .prepare_term_build(
                lease,
                plan,
                TermBuildRootMap::from_complete_inventory_ordinals(0, Box::new([])).unwrap(),
                |_| -> Result<AtomIndex, Infallible> { unreachable!() },
                |_| Ok::<_, Infallible>(Rootset::with_capacity(0)),
            )
            .unwrap()
            .build()
            .unwrap()
            .into_parts()
            .0
            .publish_into(&mut result);
    });
    result
}

fn build_with_ordinary_root(
    heap: &mut ProcessHeap,
    lease: &SchedulerTermLease,
    plan: PreparedTermBuildPlan,
    ordinary: &mut ExecutionWord,
) -> ExecutionWord {
    let mut result = heap.with_term_scope(|scope| scope.nil());
    heap.with_term_scope(|mut scope| {
        scope
            .prepare_term_build(
                lease,
                plan,
                TermBuildRootMap::from_complete_inventory_ordinals(0, Box::new([])).unwrap(),
                |_| -> Result<AtomIndex, Infallible> { unreachable!() },
                |admission| {
                    admission.admit(*ordinary).unwrap();
                    let mut roots = Rootset::with_capacity(1);
                    roots.push(ordinary);
                    Ok::<_, Infallible>(roots)
                },
            )
            .unwrap()
            .build()
            .unwrap()
            .into_parts()
            .0
            .publish_into(&mut result);
    });
    result
}

fn collect(
    heap: &mut ProcessHeap,
    lease: &SchedulerTermLease,
    kind: RegionSetCollectionKind,
    root: Option<&mut ExecutionWord>,
) {
    heap.with_term_scope(|mut scope| {
        scope
            .collect_with_region_root_inventory(lease, kind, |admission| {
                let mut roots = Rootset::with_capacity(usize::from(root.is_some()));
                if let Some(root) = root {
                    admission.admit(*root).unwrap();
                    roots.push(root);
                }
                Ok::<_, Infallible>((roots, ProcessRegionPostCollection::none()))
            })
            .unwrap();
    });
}

#[test]
fn ordinary_reductions_charge_semantic_words_and_only_new_promotions() {
    let runtime = dreamvm_term::VmIdentityRuntimeOwner::new(dreamvm_term::VmIdentityDomain::new());
    let (_domain, lease) = runtime.claim_term_domain_owner().unwrap();
    let mut heap = ProcessHeap::new_in_term_domain(&lease).unwrap();
    let plan = PreparedTermBuildPlan::build(0, |builder, _| {
        let mut fields = Vec::new();
        for number in 0..60 {
            fields.push(builder.bigint(((1_u128 << 60) + number as u128).into())?);
        }
        let tuple = builder.tuple(&fields)?;
        builder.select_result(tuple)
    })
    .unwrap();
    let mut root = build(&mut heap, &lease, plan);
    let mut charge = |heap: &mut ProcessHeap, kind| {
        heap.with_term_scope(|mut scope| {
            scope
                .collect_with_region_root_inventory(&lease, kind, |admission| {
                    admission.admit(root).unwrap();
                    let mut roots = Rootset::with_capacity(1);
                    roots.push(&mut root);
                    Ok::<_, Infallible>((roots, ProcessRegionPostCollection::none()))
                })
                .unwrap()
        })
    };
    let full = charge(&mut heap, RegionSetCollectionKind::Full);
    assert_eq!(full.heap_after.young_words, 181);
    assert_eq!(full.reduction_cost, 18);
    assert_eq!(full.reclaimed_words, 0);
    // Each inline integer occupies a header, sign and limb, while semantic
    // occupancy charges only its header and limb. The tuple occupies 61 words.
    assert_eq!(full.stats.total_kept(), 61 + 60 * 3);
    let promotion = charge(&mut heap, RegionSetCollectionKind::Minor);
    assert_eq!(promotion.reduction_cost, 18);
    assert_eq!(promotion.reclaimed_words, 0);
    build(
        &mut heap,
        &lease,
        PreparedTermBuildPlan::build(0, |builder, _| {
            let dead = builder.bigint((1_u128 << 60).into())?;
            builder.select_result(dead)
        })
        .unwrap(),
    );
    let old_only = charge(&mut heap, RegionSetCollectionKind::Minor);
    assert_eq!(old_only.reduction_cost, 1);
    assert_eq!(old_only.reclaimed_words, 2);
}

#[test]
fn old_full_gate_includes_committed_boxed_float_words() {
    let runtime = dreamvm_term::VmIdentityRuntimeOwner::new(dreamvm_term::VmIdentityDomain::new());
    let (_domain, lease) = runtime.claim_term_domain_owner().unwrap();
    let mut heap = ProcessHeap::new_in_term_domain(&lease).unwrap();
    let float = build(
        &mut heap,
        &lease,
        PreparedTermBuildPlan::build(0, |builder, _| {
            let value = builder.float(3.5)?;
            builder.select_result(value)
        })
        .unwrap(),
    );
    let mut root = float;
    collect(
        &mut heap,
        &lease,
        RegionSetCollectionKind::Full,
        Some(&mut root),
    );
    collect(
        &mut heap,
        &lease,
        RegionSetCollectionKind::Minor,
        Some(&mut root),
    );

    let observation = heap.with_term_scope(|scope| scope.gc_info_observation());
    assert_eq!(observation.old_len, 2);
    assert_eq!(heap.observation().old_len, 2);
    assert_eq!(heap.old_len(), 2);
    heap.policy.max_heap_limits.old = 1;
    assert!(heap.old_full());
    assert!(!heap.minor_escalates_to_major());
}

#[test]
fn literal_copy_keeps_zero_binary_credit_until_full_collection() {
    let vm = dreamvm_term::VmIdentityDomain::new();
    let runtime = dreamvm_term::VmIdentityRuntimeOwner::new(vm.clone());
    let (_domain, lease) = runtime.claim_term_domain_owner().unwrap();
    let mut seed = ProcessHeap::new_in_term_domain(&lease).unwrap();
    let plan = PreparedTermBuildPlan::build(0, |builder, _| {
        let tag = builder.small(7)?;
        let binary = builder.binary(dreamvm_term::OwnedBinaryBytes::from_vec(vec![7; 1024]))?;
        let value = builder.tuple(&[tag, binary])?;
        builder.select_result(value)
    })
    .unwrap();
    let original = build(&mut seed, &lease, plan);
    let value = crate::heap::with_term_scope_retiring_detach(&mut seed, |mut scope, retirement| {
        scope.detach_owned_term(&lease, original, retirement)
    })
    .result
    .unwrap();
    drop(seed);
    let publication = dreamvm_term::ResidentPersistentTermStoreVersion::new(
        _domain.fragment_publication_domain(),
    )
    .put(dreamvm_term::OwnedTerm::portable_small(1).unwrap(), value)
    .unwrap();
    // Model the runtime publisher's admission before lending this area.
    publication
        .candidate_literal_area()
        .unwrap()
        .enable_admission()
        .unwrap();
    let version = publication.into_version().unwrap();
    let lookup = || {
        version
            .lookup(dreamvm_term::OwnedTerm::portable_small(1).unwrap())
            .unwrap()
            .unwrap()
    };
    let prepared = dreamvm_term::OwnedTerm::prepare_same_vm_process_import_batch(
        vec![lookup(), lookup()],
        |_| -> Result<AtomIndex, Infallible> { unreachable!("the retained values have no atoms") },
    )
    .unwrap();
    let mut heap = ProcessHeap::new_in_term_domain(&lease).unwrap();
    let imported = heap
        .region_set
        .install_prepared_same_vm_owned_term_import_batch(
            &lease,
            Box::new([]),
            prepared,
            RegionSetFragmentInstallVHeapBase::default(),
        )
        .unwrap();
    assert_eq!(imported.report.replacement_young_binary_words, 0);
    let mut values = imported.exported_roots.into_vec();
    // The test's values vector is now the root holder. Release admission before
    // retiring the persistent source, as the runtime does after publication.
    drop(imported.literal_area_admissions);
    let (_replacement, release) = version
        .erase(dreamvm_term::OwnedTerm::portable_small(1).unwrap())
        .unwrap()
        .into_parts();
    let release = release.unwrap();
    release.retire();
    heap.collect_with_region_root_inventory(&lease, RegionSetCollectionKind::Full, |admission| {
        let mut roots = Rootset::with_capacity(values.len());
        for value in &mut values {
            admission.admit(*value).unwrap();
            roots.push(value);
        }
        Ok::<_, Infallible>((roots, ProcessRegionPostCollection::none()))
    })
    .unwrap();
    assert_eq!((heap.bin_vheap(), heap.bin_old_vheap()), (0, 0));
    let before_literal_copy = heap.observation();
    let allocation = heap
        .with_term_scope(|scope| {
            scope.prepare_retired_persistent_literal_allocation(
                &release,
                ProcessRegionMaxHeapPolicy {
                    limit: Some(before_literal_copy.max_heap_young_limit + 37),
                    kill: true,
                    include_shared_binaries: true,
                    off_heap_mailbox: false,
                    check_minor_before_full: false,
                },
            )
        })
        .unwrap()
        .unwrap();
    assert_eq!(allocation.extra_old_words, 38);
    assert_eq!(
        allocation.extra_young_words,
        before_literal_copy.max_heap_young_limit
    );
    assert_eq!(
        allocation.total_words,
        before_literal_copy.max_heap_young_limit + 38
    );
    assert!(allocation.total_words > allocation.limit && allocation.kill);
    assert_eq!(heap.observation(), before_literal_copy);
    heap.with_term_scope(|mut scope| {
        let refused = scope
            .copy_retired_persistent_literals(&lease, &release, allocation, |_| Err::<_, ()>(()));
        assert!(matches!(
            refused,
            Err(ProcessRegionCollectionFailure::Inventory(()))
        ));
        assert_eq!(scope.observation(), before_literal_copy);
        scope
            .copy_retired_persistent_literals(&lease, &release, allocation, |admission| {
                let mut roots = Rootset::with_capacity(values.len());
                for value in &mut values {
                    admission.admit(*value).unwrap();
                    roots.push(value);
                }
                Ok::<_, Infallible>((roots, ProcessRegionPostCollection::none()))
            })
            .unwrap();
    });
    assert!(heap.old_len() > 0);
    assert_eq!((heap.bin_vheap(), heap.bin_old_vheap()), (0, 0));
    let before_observation = heap.observation();
    let observed = heap
        .with_term_scope(|mut scope| {
            scope.observe_heap_with_root_inventory(&lease, |admission| {
                let mut roots = Rootset::with_capacity(values.len());
                for value in &mut values {
                    admission.admit(*value).unwrap();
                    roots.push(value);
                }
                Ok::<_, Infallible>((roots, ProcessRegionPostCollection::none(), None))
            })
        })
        .unwrap();
    assert_eq!(
        (observed.bin_vheap, observed.bin_old_vheap),
        (0, 0),
        "a readonly physical census must preserve deferred literal-copy policy credit"
    );
    assert_eq!(heap.observation(), before_observation);

    // OTP's literal-copy pass links owned OLD BinRefs without adding virtual
    // heap credit. Minor retains that credit; only a later Full recomputes it.
    for (kind, expected) in [
        (RegionSetCollectionKind::Minor, (0, 0)),
        (RegionSetCollectionKind::Full, (128, 0)),
    ] {
        heap.collect_with_region_root_inventory(&lease, kind, |admission| {
            let mut roots = Rootset::with_capacity(values.len());
            for value in &mut values {
                admission.admit(*value).unwrap();
                roots.push(value);
            }
            Ok::<_, Infallible>((roots, ProcessRegionPostCollection::none()))
        })
        .unwrap();
        assert_eq!((heap.bin_vheap(), heap.bin_old_vheap()), expected);
        assert_eq!(values[0], values[1]);
        heap.with_term_scope(|mut scope| {
            scope
                .with_term_ref(values[0], |value| {
                    assert_eq!(value.tuple_arity().unwrap(), Some(2));
                    assert_eq!(
                        value
                            .with_tuple_element(1, |binary| binary.as_binary_bytes().unwrap())
                            .unwrap(),
                        Some(Some(vec![7; 1024]))
                    );
                })
                .unwrap();
        });
    }
}

#[test]
fn gc_info_uses_original_integer_age_and_placement_quantities() {
    let runtime = dreamvm_term::VmIdentityRuntimeOwner::new(dreamvm_term::VmIdentityDomain::new());
    let (_owner, lease) = runtime.claim_term_domain_owner().unwrap();
    let mut heap = ProcessHeap::new_in_term_domain(&lease).unwrap();
    let plan = PreparedTermBuildPlan::build(0, |builder, _| {
        let big = builder.bigint((1_u128 << 80).into())?;
        let pair = builder.tuple(&[big, big])?;
        builder.select_result(pair)
    })
    .unwrap();
    let mut root = build(&mut heap, &lease, plan);
    assert_eq!(heap.observation().young_len, 6);
    assert_eq!(heap.young_len(), 6);
    let snapshot =
        |heap: &mut ProcessHeap| heap.with_term_scope(|scope| scope.gc_info_observation());
    let fresh = snapshot(&mut heap);
    assert_eq!(
        (
            fresh.young_len,
            fresh.young_contiguous_len,
            fresh.young_survivor_len,
            fresh.old_len
        ),
        (6, 6, 0, 0)
    );
    for (kind, expected) in [
        (RegionSetCollectionKind::Minor, (6, 6, 6, 0)),
        (RegionSetCollectionKind::Minor, (0, 0, 0, 6)),
        (RegionSetCollectionKind::Full, (6, 6, 6, 0)),
    ] {
        collect(&mut heap, &lease, kind, Some(&mut root));
        let after = snapshot(&mut heap);
        assert_eq!(
            (
                after.young_len,
                after.young_contiguous_len,
                after.young_survivor_len,
                after.old_len
            ),
            expected
        );
        heap.with_term_scope(|mut scope| {
            scope
                .with_term_ref(root, |term| {
                    assert_eq!(term.flat_copy_words(), Ok(9));
                })
                .unwrap()
        });
    }
}

#[test]
fn gc_info_uses_original_float_age_and_placement_quantities() {
    let runtime = dreamvm_term::VmIdentityRuntimeOwner::new(dreamvm_term::VmIdentityDomain::new());
    let (_owner, lease) = runtime.claim_term_domain_owner().unwrap();
    let mut heap = ProcessHeap::new_in_term_domain(&lease).unwrap();
    let plan = PreparedTermBuildPlan::build(0, |builder, _| {
        let number = builder.float(13.25)?;
        let pair = builder.tuple(&[number, number])?;
        builder.select_result(pair)
    })
    .unwrap();
    let mut root = build(&mut heap, &lease, plan);
    assert_eq!(heap.observation().young_len, 5);
    assert_eq!(heap.young_len(), 5);
    let snapshot = |heap: &mut ProcessHeap| {
        let words = heap.with_term_scope(|scope| scope.gc_info_observation());
        (
            words.young_len,
            words.young_contiguous_len,
            words.young_survivor_len,
            words.old_len,
        )
    };
    assert_eq!(snapshot(&mut heap), (5, 5, 0, 0));
    for (kind, expected) in [
        (RegionSetCollectionKind::Minor, (5, 5, 5, 0)),
        (RegionSetCollectionKind::Minor, (0, 0, 0, 5)),
        (RegionSetCollectionKind::Full, (5, 5, 5, 0)),
    ] {
        collect(&mut heap, &lease, kind, Some(&mut root));
        assert_eq!(snapshot(&mut heap), expected);
        heap.with_term_scope(|mut scope| {
            scope
                .with_term_ref(root, |term| {
                    assert_eq!(term.flat_copy_words(), Ok(7));
                })
                .unwrap()
        });
    }
}

#[test]
fn observation_distinguishes_the_mature_prefix_from_fresh_young_words() {
    let runtime = dreamvm_term::VmIdentityRuntimeOwner::new(dreamvm_term::VmIdentityDomain::new());
    let (_domain, lease) = runtime.claim_term_domain_owner().unwrap();
    let mut heap = ProcessHeap::new_in_term_domain(&lease).unwrap();
    let cons = || {
        PreparedTermBuildPlan::build(0, |builder, _| {
            let head = builder.small(7)?;
            let nil = builder.nil()?;
            let result = builder.cons(head, nil)?;
            builder.select_result(result)
        })
        .unwrap()
    };
    let mut original = build(&mut heap, &lease, cons());
    assert_eq!(heap.observation().young_survivor_len, 0);
    collect(
        &mut heap,
        &lease,
        RegionSetCollectionKind::Minor,
        Some(&mut original),
    );
    let mut fresh = build(&mut heap, &lease, cons());
    let before = heap.observation();
    assert_eq!(
        (before.young_len, before.young_survivor_len, before.old_len),
        (4, 2, 0)
    );

    for kind in [
        RegionSetCollectionKind::Minor,
        RegionSetCollectionKind::Full,
    ] {
        heap.with_term_scope(|mut scope| {
            scope
                .collect_with_region_root_inventory(&lease, kind, |admission| {
                    admission.admit(original).unwrap();
                    admission.admit(fresh).unwrap();
                    let mut roots = Rootset::with_capacity(2);
                    roots.push(&mut original);
                    roots.push(&mut fresh);
                    Ok::<_, Infallible>((roots, ProcessRegionPostCollection::none()))
                })
                .unwrap();
        });
        let after = heap.observation();
        let expected = if kind == RegionSetCollectionKind::Minor {
            (2, 2, 2)
        } else {
            (4, 4, 0)
        };
        assert_eq!(
            (after.young_len, after.young_survivor_len, after.old_len),
            expected
        );
    }
}

#[test]
fn semantic_minor_reserves_old_space_for_a_dead_original_survivor() {
    let runtime = dreamvm_term::VmIdentityRuntimeOwner::new(dreamvm_term::VmIdentityDomain::new());
    let (_domain, lease) = runtime.claim_term_domain_owner().unwrap();
    let mut heap = ProcessHeap::new_in_term_domain(&lease).unwrap();
    let plan = PreparedTermBuildPlan::build(0, |builder, _| {
        let head = builder.small(7)?;
        let mut tail = builder.nil()?;
        for _ in 0..128 {
            tail = builder.cons(head, tail)?;
        }
        builder.select_result(tail)
    })
    .unwrap();
    let mut root = build(&mut heap, &lease, plan);
    collect(
        &mut heap,
        &lease,
        RegionSetCollectionKind::Minor,
        Some(&mut root),
    );
    assert_eq!(heap.observation().max_heap_old_limit, 0);

    // OTP erl_gc.c:1396..1440 allocates potential old space from the original
    // mature prefix before tracing can discover that this list is dead.
    collect(&mut heap, &lease, RegionSetCollectionKind::Minor, None);
    let after = heap.observation();
    assert_eq!((after.young_len, after.old_len), (0, 0));
    assert_eq!(after.max_heap_old_limit, sizing::next_heap_size(256, 1));
}

#[test]
fn semantic_full_sizes_boxed_integers_once_per_original_descriptor() {
    let runtime = dreamvm_term::VmIdentityRuntimeOwner::new(dreamvm_term::VmIdentityDomain::new());
    let (_domain, lease) = runtime.claim_term_domain_owner().unwrap();
    let mut heap = ProcessHeap::new_in_term_domain(&lease).unwrap();
    let plan = PreparedTermBuildPlan::build(0, |builder, _| {
        let mut fields = Vec::new();
        for low in 0..60 {
            let integer = builder.integer_from_magnitude(false, &[low, 1 << 16])?;
            fields.push(integer);
            fields.push(integer);
        }
        let tuple = builder.tuple(&fields)?;
        builder.select_result(tuple)
    })
    .unwrap();
    let mut root = build(&mut heap, &lease, plan);
    assert_eq!(
        heap.observation().young_len,
        301,
        "the tuple and each original three-word bignum use semantic occupancy"
    );

    collect(
        &mut heap,
        &lease,
        RegionSetCollectionKind::Full,
        Some(&mut root),
    );
    let after = heap.observation();
    assert_eq!(
        after.max_heap_young_limit, 376,
        "121 direct words plus 60 three-word bignums fit 376; repeated edges add no second box"
    );
    assert_eq!(after.max_heap_old_limit, 0);

    // Current occupancy disappears with the objects. The existing cumulative
    // construction report cannot select the next collection's block size.
    collect(&mut heap, &lease, RegionSetCollectionKind::Full, None);
    assert_eq!(heap.observation().max_heap_young_limit, INITIAL_HEAP_SIZE);
}

#[test]
fn full_collection_sizes_running_capacity_from_the_original_generations() {
    let runtime = dreamvm_term::VmIdentityRuntimeOwner::new(dreamvm_term::VmIdentityDomain::new());
    let (_domain, lease) = runtime.claim_term_domain_owner().unwrap();
    let mut heap = ProcessHeap::new_in_term_domain(&lease).unwrap();
    let list = |cells| {
        PreparedTermBuildPlan::build(0, |builder, _| {
            let head = builder.small(7)?;
            let mut tail = builder.nil()?;
            for _ in 0..cells {
                tail = builder.cons(head, tail)?;
            }
            builder.select_result(tail)
        })
        .unwrap()
    };
    let mut root = build(&mut heap, &lease, list(252));
    for _ in 0..2 {
        collect(
            &mut heap,
            &lease,
            RegionSetCollectionKind::Minor,
            Some(&mut root),
        );
    }
    assert_eq!((heap.young_len(), heap.old_len()), (0, 504));
    // These valid original block capacities reproduce the matched real churn
    // frontier. Actual B5 backing remains independently reserved and owned.
    heap.policy.max_heap_limits = MaxHeapSizeLimits {
        young: 376,
        old: 610,
    };
    heap.with_term_scope(|mut scope| {
        let _dead = scope
            .prepare_term_build(
                &lease,
                list(184),
                TermBuildRootMap::from_complete_inventory_ordinals(1, Box::new([])).unwrap(),
                |_| -> Result<AtomIndex, Infallible> { unreachable!() },
                |admission| {
                    admission.admit(root).unwrap();
                    let mut roots = Rootset::with_capacity(1);
                    roots.push(&mut root);
                    Ok::<_, Infallible>(roots)
                },
            )
            .unwrap()
            .build()
            .unwrap();
    });
    assert_eq!((heap.young_len(), heap.old_len()), (368, 504));
    heap.with_term_scope(|mut scope| {
        let commit = scope
            .collect_with_region_root_inventory_and_max_heap_semantics(
                &lease,
                RegionSetCollectionKind::Full,
                INITIAL_HEAP_SIZE,
                ProcessRegionCollectionCapacity::new(3, 11, 8),
                |admission| {
                    admission.admit(root).unwrap();
                    let mut roots = Rootset::with_capacity(1);
                    roots.push(&mut root);
                    Ok::<_, Infallible>((roots, ProcessRegionPostCollection::none(), None))
                },
            )
            .unwrap();
        assert_eq!(
            (commit.heap_before.young_words, commit.heap_before.old_words),
            (368, 504)
        );
        assert_eq!(
            (commit.heap_after.young_words, commit.heap_after.old_words),
            (504, 0)
        );
    });
    let after = heap.observation();
    assert_eq!(after.max_heap_young_limit, 987);
    assert_eq!(
        after.young_limit, 987,
        "Full first rounds the original 368+504+stack+guard, then fits the surviving need"
    );
}

#[test]
fn message_fragment_observation_stays_coherent_through_minor_and_full() {
    let runtime = dreamvm_term::VmIdentityRuntimeOwner::new(dreamvm_term::VmIdentityDomain::new());
    let (_domain, lease) = runtime.claim_term_domain_owner().unwrap();
    let mut sender = ProcessHeap::new_in_term_domain(&lease).unwrap();
    let plan = PreparedTermBuildPlan::build(0, |builder, _| {
        let item = builder.small(17)?;
        let mut list = builder.nil()?;
        for _ in 0..100 {
            list = builder.cons(item, list)?;
        }
        builder.select_result(list)
    })
    .unwrap();
    let payload = build(&mut sender, &lease, plan);
    let tag = AtomIndex::pack(erly_symbols::Atom::known("io_reply"), 0, 0);
    let mut receiver = ProcessHeap::new_in_term_domain(&lease).unwrap();
    let mut messages = Vec::with_capacity(2);
    for _ in 0..2 {
        let cohort =
            crate::heap::with_term_scope_retiring_detach(&mut sender, |mut scope, retirement| {
                scope
                    .detach_message_root_batch(&lease, payload, None, &tag, retirement)
                    .result
                    .unwrap()
                    .into_mailbox()
            });
        let mut result = receiver.with_term_scope(|scope| scope.nil());
        receiver.with_term_scope(|mut scope| {
            scope
                .prepare_fragment_root_install(&lease, |admission| {
                    let mut roots = Rootset::with_capacity(messages.len());
                    for message in &mut messages {
                        admission.admit(*message).unwrap();
                        roots.push(message);
                    }
                    Ok::<_, Infallible>(roots)
                })
                .unwrap()
                .install_prepared_mailbox_cohort(cohort, &mut result, None)
                .unwrap();
        });
        messages.push(result);
    }
    assert_eq!(receiver.young_len(), 400, "B5 owns both complete copies");
    assert_eq!(
        receiver.with_term_scope(|scope| scope.young_allocation_pressure_base()),
        (INITIAL_HEAP_SIZE, 200),
        "the second message stays fragmented when its copy cannot fit the original heap"
    );

    let before = receiver.observation();
    assert_eq!(
        (
            before.young_len,
            before.young_contiguous_len,
            before.young_survivor_len,
            before.old_len
        ),
        (400, 200, 0, 0),
    );
    for kind in [
        RegionSetCollectionKind::Minor,
        RegionSetCollectionKind::Full,
    ] {
        receiver.with_term_scope(|mut scope| {
            scope
                .collect_with_region_root_inventory(&lease, kind, |admission| {
                    let mut roots = Rootset::with_capacity(messages.len());
                    for message in &mut messages {
                        admission.admit(*message).unwrap();
                        roots.push(message);
                    }
                    Ok::<_, Infallible>((roots, ProcessRegionPostCollection::none()))
                })
                .unwrap();
        });
        let after = receiver.observation();
        assert_eq!(
            (
                after.young_len,
                after.young_contiguous_len,
                after.young_survivor_len,
                after.old_len
            ),
            (400, 400, 400, 0),
            "actual collection incorporates fragments before publishing the mature prefix",
        );
    }
}

#[test]
fn incoming_mailbox_fragment_waits_for_the_original_collection() {
    let runtime = dreamvm_term::VmIdentityRuntimeOwner::new(dreamvm_term::VmIdentityDomain::new());
    let (_domain, lease) = runtime.claim_term_domain_owner().unwrap();
    let mut sender = ProcessHeap::new_in_term_domain(&lease).unwrap();
    let plan = PreparedTermBuildPlan::build(0, |builder, _| {
        let item = builder.small(17)?;
        let mut list = builder.nil()?;
        for _ in 0..100 {
            list = builder.cons(item, list)?;
        }
        builder.select_result(list)
    })
    .unwrap();
    let payload = build(&mut sender, &lease, plan);
    let tag = AtomIndex::pack(erly_symbols::Atom::known("io_reply"), 0, 0);
    let mut receiver = ProcessHeap::new_in_term_domain(&lease).unwrap();
    let mut messages = Vec::with_capacity(2);
    for _ in 0..2 {
        let cohort =
            crate::heap::with_term_scope_retiring_detach(&mut sender, |mut scope, retirement| {
                scope
                    .detach_message_root_batch(&lease, payload, None, &tag, retirement)
                    .result
                    .unwrap()
                    .into_mailbox()
            });
        let mut result = receiver.with_term_scope(|scope| scope.nil());
        receiver.with_term_scope(|mut scope| {
            scope
                .prepare_fragment_root_install(&lease, |admission| {
                    let mut roots = Rootset::with_capacity(messages.len());
                    for message in &mut messages {
                        admission.admit(*message).unwrap();
                        roots.push(message);
                    }
                    Ok::<_, Infallible>(roots)
                })
                .unwrap()
                .install_prepared_mailbox_cohort(cohort, &mut result, None)
                .unwrap();
        });
        messages.push(result);
    }
    assert_eq!(receiver.young_len(), 400, "B5 owns both complete copies");
    assert_eq!(
        receiver.with_term_scope(|scope| scope.young_allocation_pressure_base()),
        (INITIAL_HEAP_SIZE, 200),
        "the second message stays fragmented when its copy cannot fit the original heap"
    );

    receiver.with_term_scope(|mut scope| {
        let commit = scope
            .collect_with_region_root_inventory_and_max_heap_semantics(
                &lease,
                RegionSetCollectionKind::Full,
                INITIAL_HEAP_SIZE,
                ProcessRegionCollectionCapacity::new(
                    crate::STACK_HEAP_RESERVED_WORDS,
                    crate::STACK_HEAP_RESERVED_WORDS,
                    0,
                ),
                |admission| {
                    let mut roots = Rootset::with_capacity(messages.len());
                    for message in &mut messages {
                        admission.admit(*message).unwrap();
                        roots.push(message);
                    }
                    Ok::<_, Infallible>((roots, ProcessRegionPostCollection::none(), None))
                },
            )
            .unwrap();
        assert_eq!(commit.heap_before.young_words, 400);
        assert_eq!(commit.heap_before.young_fragment_words, 200);
        assert_eq!(commit.heap_after.young_words, 400);
        assert_eq!(commit.heap_after.young_fragment_words, 0);
        assert_eq!(
            commit.max_heap_words, 1_043,
            "original 233-word block plus 200 fragment words and prospective 610-word block"
        );
    });
    assert_eq!(
        receiver.with_term_scope(|scope| scope.young_allocation_pressure_base()),
        (610, 400),
        "actual collection incorporates both message copies in its surviving heap"
    );
}

#[test]
fn admitted_collection_refuses_without_changing_original_heap_or_roots() {
    let runtime = dreamvm_term::VmIdentityRuntimeOwner::new(dreamvm_term::VmIdentityDomain::new());
    let (_domain, lease) = runtime.claim_term_domain_owner().unwrap();
    let mut heap = ProcessHeap::new_in_term_domain(&lease).unwrap();
    let plan = PreparedTermBuildPlan::build(0, |builder, _| {
        let item = builder.small(7)?;
        let mut list = builder.nil()?;
        for _ in 0..64 {
            list = builder.cons(item, list)?;
        }
        builder.select_result(list)
    })
    .unwrap();
    let mut root = build(&mut heap, &lease, plan);
    let original_root = root;
    let before = heap.observation();
    let request = ProcessRegionCollectionRequest {
        kind: RegionSetCollectionKind::Full,
        min_heap_size: INITIAL_HEAP_SIZE,
        capacity: ProcessRegionCollectionCapacity::default(),
        max_heap: ProcessRegionMaxHeapPolicy {
            limit: Some(1),
            kill: true,
            include_shared_binaries: false,
            off_heap_mailbox: false,
            check_minor_before_full: false,
        },
    };
    let mut roots = Rootset::with_capacity(1);
    roots.push(&mut root);
    let outcome = heap
        .parts()
        .collect_region_set_roots_admitted(
            &lease,
            ProcessRegionCollectionAdmission::Prepare(request),
            &mut roots,
            ProcessRegionPostCollection::none(),
            None,
            None,
            &mut ProcessGcScratch::default(),
        )
        .unwrap();
    drop(roots);
    let ProcessRegionCollectionOutcome::Deferred(deferred) = outcome else {
        panic!("hard max refuses before copying");
    };
    assert!(deferred.admission.kill);
    assert!(deferred.admission.total_words > deferred.admission.limit);
    assert_eq!(root, original_root);
    assert_eq!(heap.observation(), before);
    drop(deferred);
    assert_eq!(root, original_root);
    assert_eq!(heap.observation(), before);
}

#[test]
fn admitted_collection_resumes_once_after_original_policy_and_source_validation() {
    let runtime = dreamvm_term::VmIdentityRuntimeOwner::new(dreamvm_term::VmIdentityDomain::new());
    let (_domain, lease) = runtime.claim_term_domain_owner().unwrap();
    let mut heap = ProcessHeap::new_in_term_domain(&lease).unwrap();
    let plan = PreparedTermBuildPlan::build(0, |builder, _| {
        let item = builder.small(7)?;
        let nil = builder.nil()?;
        let list = builder.cons(item, nil)?;
        builder.select_result(list)
    })
    .unwrap();
    let mut root = build(&mut heap, &lease, plan);
    let original_root = root;
    let before = heap.observation();
    let request = ProcessRegionCollectionRequest {
        kind: RegionSetCollectionKind::Full,
        min_heap_size: INITIAL_HEAP_SIZE,
        capacity: ProcessRegionCollectionCapacity::default(),
        max_heap: ProcessRegionMaxHeapPolicy {
            limit: Some(1),
            kill: false,
            include_shared_binaries: false,
            off_heap_mailbox: false,
            check_minor_before_full: false,
        },
    };
    let mut roots = Rootset::with_capacity(1);
    roots.push(&mut root);
    let outcome = heap
        .parts()
        .collect_region_set_roots_admitted(
            &lease,
            ProcessRegionCollectionAdmission::Prepare(request),
            &mut roots,
            ProcessRegionPostCollection::none(),
            None,
            None,
            &mut ProcessGcScratch::default(),
        )
        .unwrap();
    drop(roots);
    let ProcessRegionCollectionOutcome::Deferred(deferred) = outcome else {
        panic!("the max event precedes non-killing collection too");
    };
    assert!(!deferred.admission.kill);
    assert_eq!(root, original_root);
    assert_eq!(heap.observation(), before);

    let prior = heap.set_min_bin_vheap_size(before.min_bin_vheap_size.saturating_mul(2));
    let mut roots = Rootset::with_capacity(1);
    roots.push(&mut root);
    let (phase, error) = heap
        .parts()
        .collect_region_set_roots_admitted(
            &lease,
            ProcessRegionCollectionAdmission::Resume(deferred),
            &mut roots,
            ProcessRegionPostCollection::none(),
            None,
            None,
            &mut ProcessGcScratch::default(),
        )
        .unwrap_err();
    drop(roots);
    assert_eq!(error, RegionSetCollectionRejection::DeferredSourceChanged);
    assert_eq!(root, original_root);
    heap.set_min_bin_vheap_size(prior);
    let mut roots = Rootset::with_capacity(1);
    roots.push(&mut root);
    let completed = heap
        .parts()
        .collect_region_set_roots_admitted(
            &lease,
            phase,
            &mut roots,
            ProcessRegionPostCollection::none(),
            None,
            None,
            &mut ProcessGcScratch::default(),
        )
        .unwrap();
    drop(roots);
    let ProcessRegionCollectionOutcome::Completed(commit) = completed else {
        panic!("the original one-use admission completes without another max event");
    };
    assert_eq!(commit.heap_before.young_words, 2);
    assert_eq!(commit.heap_after.young_words, 2);
    assert!(heap.observation().has_collected);
}

#[test]
fn preliminary_minor_admission_keeps_its_own_blocks_before_full() {
    let runtime = dreamvm_term::VmIdentityRuntimeOwner::new(dreamvm_term::VmIdentityDomain::new());
    let (_domain, lease) = runtime.claim_term_domain_owner().unwrap();
    let mut heap = ProcessHeap::new_in_term_domain(&lease).unwrap();
    let plan = PreparedTermBuildPlan::build(0, |builder, _| {
        let item = builder.small(7)?;
        let mut list = builder.nil()?;
        for _ in 0..64 {
            list = builder.cons(item, list)?;
        }
        builder.select_result(list)
    })
    .unwrap();
    let mut root = build(&mut heap, &lease, plan);
    collect(
        &mut heap,
        &lease,
        RegionSetCollectionKind::Full,
        Some(&mut root),
    );
    let original = root;
    let before = heap.observation();
    let request = ProcessRegionCollectionRequest {
        kind: RegionSetCollectionKind::Full,
        min_heap_size: INITIAL_HEAP_SIZE,
        capacity: ProcessRegionCollectionCapacity::default(),
        max_heap: ProcessRegionMaxHeapPolicy {
            limit: Some(1),
            kill: true,
            include_shared_binaries: false,
            off_heap_mailbox: false,
            check_minor_before_full: true,
        },
    };
    let mut roots = Rootset::with_capacity(1);
    roots.push(&mut root);
    let first = heap
        .parts()
        .collect_region_set_roots_admitted(
            &lease,
            ProcessRegionCollectionAdmission::Prepare(request),
            &mut roots,
            ProcessRegionPostCollection::none(),
            None,
            None,
            &mut ProcessGcScratch::default(),
        )
        .unwrap();
    drop(roots);
    let ProcessRegionCollectionOutcome::Deferred(minor) = first else {
        panic!("the first Minor phase precedes allocation");
    };
    assert_eq!(
        minor.stage,
        ProcessRegionCollectionAdmissionStage::MinorBeforeFull
    );
    let minor_old_words = minor.admission.extra_old_words;
    assert!(minor.admission.total_words > minor.admission.limit);
    assert!(
        minor.admission.extra_old_words > 0,
        "original mature prefix requires a prospective old block"
    );
    assert_eq!(root, original);
    assert_eq!(heap.observation(), before);
    let mut roots = Rootset::with_capacity(1);
    roots.push(&mut root);
    let next = heap
        .parts()
        .collect_region_set_roots_admitted(
            &lease,
            ProcessRegionCollectionAdmission::Resume(minor),
            &mut roots,
            ProcessRegionPostCollection::none(),
            None,
            None,
            &mut ProcessGcScratch::default(),
        )
        .unwrap();
    drop(roots);
    let ProcessRegionCollectionOutcome::Deferred(full) = next else {
        panic!("Full has its own original admission after the Minor edge");
    };
    assert_eq!(
        full.stage,
        ProcessRegionCollectionAdmissionStage::Collection
    );
    // OTP allocates the prospective Old block after the Minor check and
    // retains it if that Minor then falls through to a Major.
    assert_eq!(full.admission.extra_old_words, minor_old_words);
    assert_eq!(root, original);
    assert_eq!(heap.observation(), before);
    drop(full);
    assert_eq!(heap.observation(), before);
}

#[test]
fn off_heap_binary_collection_excludes_semantic_words_through_generations() {
    for (bytes, fragmented) in [(8, false), (1024, false), (8, true), (1024, true)] {
        let runtime =
            dreamvm_term::VmIdentityRuntimeOwner::new(dreamvm_term::VmIdentityDomain::new());
        let (_domain, lease) = runtime.claim_term_domain_owner().unwrap();
        let mut heap = ProcessHeap::new_in_term_domain(&lease).unwrap();
        // Keep a genuine ordinary mature root outside the excluded mailbox.
        // It makes each requested Minor eligible under OTP's Old-space test.
        let ordinary_plan = PreparedTermBuildPlan::build(0, |builder, _| {
            let item = builder.small(9)?;
            let tuple = builder.tuple(&[item])?;
            builder.select_result(tuple)
        })
        .unwrap();
        let mut ordinary = build(&mut heap, &lease, ordinary_plan);
        collect(
            &mut heap,
            &lease,
            RegionSetCollectionKind::Full,
            Some(&mut ordinary),
        );
        let plan = PreparedTermBuildPlan::build(0, |builder, _| {
            let binary =
                builder.binary(dreamvm_term::OwnedBinaryBytes::from_vec(vec![7; bytes]))?;
            builder.select_result(binary)
        })
        .unwrap();
        let binary = if fragmented {
            // Exhaust the receiver's original contiguous block. The actual
            // mailbox installer must select Fragment placement for this copy.
            let fill = PreparedTermBuildPlan::build(0, |builder, _| {
                let item = builder.small(17)?;
                let mut list = builder.nil()?;
                for _ in 0..116 {
                    list = builder.cons(item, list)?;
                }
                builder.select_result(list)
            })
            .unwrap();
            let _dead = build_with_ordinary_root(&mut heap, &lease, fill, &mut ordinary);
            let mut sender = ProcessHeap::new_in_term_domain(&lease).unwrap();
            let payload = build(&mut sender, &lease, plan);
            let tag = AtomIndex::pack(erly_symbols::Atom::known("io_reply"), 0, 0);
            let cohort = crate::heap::with_term_scope_retiring_detach(
                &mut sender,
                |mut scope, retirement| {
                    scope
                        .detach_message_root_batch(&lease, payload, None, &tag, retirement)
                        .result
                        .unwrap()
                        .into_mailbox()
                },
            );
            let mut result = heap.with_term_scope(|scope| scope.nil());
            heap.with_term_scope(|mut scope| {
                scope
                    .prepare_fragment_root_install(&lease, |admission| {
                        admission.admit(ordinary).unwrap();
                        let mut roots = Rootset::with_capacity(1);
                        roots.push(&mut ordinary);
                        Ok::<_, Infallible>(roots)
                    })
                    .unwrap()
                    .install_prepared_mailbox_cohort(cohort, &mut result, None)
                    .unwrap();
            });
            result
        } else {
            build_with_ordinary_root(&mut heap, &lease, plan, &mut ordinary)
        };
        let mut messages = [binary, binary];
        // OTP erl_bits.h: HeapBits has two header words and its payload;
        // a SubBits window has five words beside one three-word BinRef.
        let semantic_words = if bytes == 8 { 3 } else { 8 };
        for (step, kind) in [
            RegionSetCollectionKind::Minor,
            RegionSetCollectionKind::Minor,
            RegionSetCollectionKind::Full,
        ]
        .into_iter()
        .enumerate()
        {
            let request = ProcessRegionCollectionRequest {
                kind,
                min_heap_size: INITIAL_HEAP_SIZE,
                capacity: ProcessRegionCollectionCapacity::default(),
                max_heap: ProcessRegionMaxHeapPolicy {
                    limit: None,
                    kill: false,
                    include_shared_binaries: true,
                    off_heap_mailbox: true,
                    check_minor_before_full: false,
                },
            };
            let mut roots = Rootset::with_capacity(messages.len() + 1);
            roots.push(&mut ordinary);
            for message in &mut messages {
                roots.push(message);
            }
            let outcome = heap
                .parts()
                .collect_region_set_roots_admitted(
                    &lease,
                    ProcessRegionCollectionAdmission::Prepare(request),
                    &mut roots,
                    ProcessRegionPostCollection::none(),
                    Some(RegionSetCollectionRootRange::new(1, 2)),
                    None,
                    &mut ProcessGcScratch::default(),
                )
                .unwrap();
            drop(roots);
            let ProcessRegionCollectionOutcome::Completed(commit) = outcome else {
                panic!("unlimited collection completes");
            };
            let trace = commit.gc_trace_observation(heap.observation());
            assert_eq!(trace.young_len + trace.old_len, 2);
            assert_eq!((trace.bin_vheap, trace.bin_old_vheap), (0, 0));
            assert_eq!(
                messages[0], messages[1],
                "binary aliases survive relocation"
            );
            assert_eq!(
                commit.excluded.young_heap_words_before + commit.excluded.old_heap_words_before,
                semantic_words,
            );
            assert_eq!(
                commit.excluded.young_fragment_words_before,
                if fragmented && step == 0 {
                    semantic_words
                } else {
                    0
                },
            );
            assert_eq!(
                commit.excluded.young_survivor_words_before,
                commit.heap_before.young_survivor_words - if step == 0 { 2 } else { 0 },
            );
            assert_eq!(
                commit.excluded.old_heap_words_before,
                commit.heap_before.old_words - if step > 0 { 2 } else { 0 },
            );
            assert_eq!(
                commit.excluded.young_heap_words_after,
                commit.heap_after.young_words
                    - if kind == RegionSetCollectionKind::Full {
                        2
                    } else {
                        0
                    },
            );
            assert_eq!(
                commit.excluded.old_heap_words_after,
                commit.heap_after.old_words
                    - if kind == RegionSetCollectionKind::Minor {
                        2
                    } else {
                        0
                    },
            );
        }
    }
}

#[test]
fn queued_fragment_custody_refreshes_after_collection_without_payload_reachability() {
    use allocator_api2::vec::Vec as AllocatorVec;

    fn post(
        span: &mut dreamvm_term::RegionSetLiteralAreaFragmentSpan,
    ) -> ProcessRegionPostCollection<'_> {
        let mut fragments = AllocatorVec::new_in(dreamvm_alloc::capture_allocator());
        fragments.push(ProcessRegionQueuedFragment {
            kind: ProcessRegionQueuedFragmentKind::Message,
            source: Some(span),
            fragment_words: 5,
            message_ordinal: None,
            payload_root_ordinal: 0,
            label_root_ordinal: None,
            off_heap: true,
        });
        let mut placements = AllocatorVec::new_in(dreamvm_alloc::capture_allocator());
        placements.push(dreamvm_term::RegionSetHeapRootPlacement::OffHeap);
        ProcessRegionPostCollection::none().with_queued_fragments(fragments, Some(placements))
    }

    let runtime = dreamvm_term::VmIdentityRuntimeOwner::new(dreamvm_term::VmIdentityDomain::new());
    let (_domain, lease) = runtime.claim_term_domain_owner().unwrap();
    let mut sender = ProcessHeap::new_in_term_domain(&lease).unwrap();
    let original = build(
        &mut sender,
        &lease,
        PreparedTermBuildPlan::build(0, |builder, _| {
            let number = builder.float(3.5)?;
            let tag = builder.small(17)?;
            let tuple = builder.tuple(&[tag, number])?;
            builder.select_result(tuple)
        })
        .unwrap(),
    );
    let owned =
        crate::heap::with_term_scope_retiring_detach(&mut sender, |mut scope, retirement| {
            scope.detach_owned_term(&lease, original, retirement)
        })
        .result
        .unwrap();
    let prepared = dreamvm_term::OwnedTerm::prepare_same_vm_process_import_batch(
        vec![owned],
        |_| -> Result<AtomIndex, Infallible> { unreachable!("the tuple has no atoms") },
    )
    .unwrap()
    .with_incoming_message_allocation(None);
    let mut heap = ProcessHeap::new_in_term_domain(&lease).unwrap();
    let imported = heap
        .region_set
        .install_prepared_same_vm_owned_term_import_batch_with_fragment_slot(
            &lease,
            Box::new([]),
            prepared,
            RegionSetFragmentInstallVHeapBase::default(),
            || Ok(()),
        )
        .unwrap();
    let mut span = imported
        .fragment_span
        .expect("incoming copy retains its hfrag");
    // The original tuple is now garbage inside the attached allocation. Its
    // carrier still owns that storage, including the cold float descriptor.
    let mut message = heap.with_term_scope(|scope| scope.nil());
    for kind in [
        RegionSetCollectionKind::Minor,
        RegionSetCollectionKind::Minor,
        RegionSetCollectionKind::Full,
        RegionSetCollectionKind::Hibernate,
    ] {
        heap.with_term_scope(|mut scope| {
            scope
                .collect_with_region_root_inventory(&lease, kind, |admission| {
                    admission.admit(message).unwrap();
                    let mut roots = Rootset::with_capacity(1);
                    roots.push(&mut message);
                    Ok::<_, Infallible>((roots, post(&mut span)))
                })
                .unwrap();
        });
        let observation = heap.with_term_scope(|mut scope| {
            scope
                .observe_heap_with_root_inventory(&lease, |admission| {
                    admission.admit(message).unwrap();
                    let mut roots = Rootset::with_capacity(1);
                    roots.push(&mut message);
                    Ok::<_, Infallible>((roots, post(&mut span), None))
                })
                .unwrap()
        });
        assert_eq!(observation.young_len, 0);
        assert_eq!(observation.old_len, 0);
        assert_eq!(observation.fragment_words, 5);
        assert_eq!(
            heap.region_set.heap_word_observation().young_fragment_words,
            5
        );
        assert_eq!(heap.region_set.heap_word_observation().old_words, 0);
    }
}

#[test]
fn collection_prepares_physical_tail_for_its_selected_semantic_reservation() {
    let runtime = dreamvm_term::VmIdentityRuntimeOwner::new(dreamvm_term::VmIdentityDomain::new());
    let (_domain, lease) = runtime.claim_term_domain_owner().unwrap();
    let mut heap = ProcessHeap::new_in_term_domain(&lease).unwrap();
    let plan = PreparedTermBuildPlan::build(0, |builder, _| {
        let item = builder.small(7)?;
        let mut list = builder.nil()?;
        for _ in 0..64 {
            list = builder.cons(item, list)?;
        }
        builder.select_result(list)
    })
    .unwrap();
    let mut root = build(&mut heap, &lease, plan);
    let commit = heap.with_term_scope(|mut scope| {
        scope
            .collect_with_region_root_inventory_and_max_heap_semantics(
                &lease,
                RegionSetCollectionKind::Full,
                INITIAL_HEAP_SIZE,
                ProcessRegionCollectionCapacity::new(0, 1000, 1000),
                |admission| {
                    admission.admit(root).unwrap();
                    let mut roots = Rootset::with_capacity(1);
                    roots.push(&mut root);
                    Ok::<_, Infallible>((roots, ProcessRegionPostCollection::none(), None))
                },
            )
            .unwrap()
    });
    assert_eq!(commit.stats.young_kept, 128);
    assert_eq!(heap.observation().minor_gcs, 0);
    let semantic_limit = heap.observation().young_limit;
    assert!(semantic_limit >= 1128);
    heap.with_term_scope(|mut scope| {
        let fields = [scope.small(1).unwrap(), scope.small(2).unwrap()];
        for _ in 0..300 {
            assert!(
                scope
                    .with_young_cursor(|c| c.alloc_tuple_from_slice(&fields))
                    .unwrap()
                    .is_some(),
                "the selected reservation fits the original nonmoving tuple tail"
            );
        }
    });
    assert_eq!(heap.observation().young_limit, semantic_limit);
    assert_eq!(heap.observation().minor_gcs, 0);
}

#[test]
fn empty_admitted_collection_publishes_selected_limits_only_after_resume() {
    let runtime = dreamvm_term::VmIdentityRuntimeOwner::new(dreamvm_term::VmIdentityDomain::new());
    let (_domain, lease) = runtime.claim_term_domain_owner().unwrap();
    let mut heap = ProcessHeap::new_in_term_domain(&lease).unwrap();
    let before = heap.observation();
    let request = ProcessRegionCollectionRequest {
        kind: RegionSetCollectionKind::Full,
        min_heap_size: INITIAL_HEAP_SIZE,
        capacity: ProcessRegionCollectionCapacity::new(0, 1000, 1000),
        max_heap: ProcessRegionMaxHeapPolicy {
            limit: Some(1),
            kill: false,
            include_shared_binaries: false,
            off_heap_mailbox: false,
            check_minor_before_full: false,
        },
    };
    let mut roots = Rootset::with_capacity(0);
    let outcome = heap
        .parts()
        .collect_region_set_roots_admitted(
            &lease,
            ProcessRegionCollectionAdmission::Prepare(request),
            &mut roots,
            ProcessRegionPostCollection::none(),
            None,
            None,
            &mut ProcessGcScratch::default(),
        )
        .unwrap();
    let ProcessRegionCollectionOutcome::Deferred(deferred) = outcome else {
        panic!("the original max event defers empty collection before allocation");
    };
    assert_eq!(heap.observation(), before);
    let outcome = heap
        .parts()
        .collect_region_set_roots_admitted(
            &lease,
            ProcessRegionCollectionAdmission::Resume(deferred),
            &mut roots,
            ProcessRegionPostCollection::none(),
            None,
            None,
            &mut ProcessGcScratch::default(),
        )
        .unwrap();
    assert!(matches!(
        outcome,
        ProcessRegionCollectionOutcome::Completed(_)
    ));
    assert!(heap.observation().young_limit >= 1000);
    heap.with_term_scope(|mut scope| {
        let fields = [scope.small(1).unwrap(), scope.small(2).unwrap()];
        for _ in 0..300 {
            assert!(
                scope
                    .with_young_cursor(|c| c.alloc_tuple_from_slice(&fields))
                    .unwrap()
                    .is_some()
            );
        }
    });
}

#[test]
fn process_scope_cons_fields_reads_direct_and_literal_lists() {
    use core::num::NonZeroU64;
    use dreamvm_term::{
        ActivatedModuleLiteralSelection, ModuleLiteralActivationIdentity, ModuleLiteralInput,
        atom_registry,
    };
    use erly_etf::Term as EtfTerm;

    let runtime = dreamvm_term::VmIdentityRuntimeOwner::new(dreamvm_term::VmIdentityDomain::new());
    let (_domain, lease) = runtime.claim_term_domain_owner().unwrap();
    let mut heap = ProcessHeap::new_in_term_domain(&lease).unwrap();
    let direct = build(
        &mut heap,
        &lease,
        PreparedTermBuildPlan::build(0, |builder, _| {
            let head = builder.small(42)?;
            let tail = builder.small(99)?;
            let list = builder.cons(head, tail)?;
            builder.select_result(list)
        })
        .unwrap(),
    );
    let literals = lease
        .activate_module_literal_image(
            &[ModuleLiteralInput::etf(&EtfTerm::List {
                elements: vec![EtfTerm::SmallInteger(7), EtfTerm::SmallInteger(8)],
                tail: Box::new(EtfTerm::Nil),
            })],
            ModuleLiteralActivationIdentity::new(
                NonZeroU64::new(1).unwrap(),
                NonZeroU64::new(1).unwrap(),
            ),
            |atom| Ok::<_, Infallible>(atom_registry::intern_atom(&atom)),
        )
        .unwrap();
    literals
        .resident_literal_area()
        .unwrap()
        .enable_admission()
        .unwrap();
    let selection = literals.select_role(&literals.roles()[0]).unwrap();
    let prepared =
        ActivatedModuleLiteralSelection::prepare_same_vm_process_module_literal_batch_import(
            vec![selection],
            &lease,
        )
        .unwrap();
    let commit = heap
        .region_set
        .install_prepared_same_vm_module_literal_batch(
            &lease,
            Box::new([direct]),
            prepared,
            RegionSetFragmentInstallVHeapBase::default(),
        )
        .unwrap();
    let direct = commit
        .rewritten_existing_roots
        .as_ref()
        .map_or(direct, |roots| roots[0]);
    let literal = commit.exported_roots[0];
    heap.policy.settle_region_set_install_report(&commit.report);
    heap.with_term_scope(|mut scope| {
        let (head, tail) = scope.cons_fields(direct).unwrap().unwrap();
        assert_eq!(head, scope.small(42).unwrap());
        assert_eq!(tail, scope.small(99).unwrap());
        assert_eq!(scope.cons_fields(tail).unwrap(), None);
        let (head, tail) = scope.cons_fields(literal).unwrap().unwrap();
        assert_eq!(head, scope.small(7).unwrap());
        let (head, tail) = scope.cons_fields(tail).unwrap().unwrap();
        assert_eq!(head, scope.small(8).unwrap());
        assert_eq!(tail, scope.nil());
        assert_eq!(scope.cons_fields(tail).unwrap(), None);
        let mut list = literal;
        let mut head = scope.nil();
        assert_eq!(
            scope.project_list_cell_into(&mut list, &mut head).unwrap(),
            dreamvm_term::RegionSetResidentListCell::Cons
        );
        assert_eq!(head, scope.small(7).unwrap());
        assert_eq!(
            scope.cons_fields(list).unwrap().unwrap().0,
            scope.small(8).unwrap()
        );
    });
}

#[test]
fn young_cursor_reserve_relocates_old_and_preserves_complete_roots() {
    let runtime = dreamvm_term::VmIdentityRuntimeOwner::new(dreamvm_term::VmIdentityDomain::new());
    let (_domain, lease) = runtime.claim_term_domain_owner().unwrap();
    for amortize in [false, true] {
        let mut heap = ProcessHeap::new_in_term_domain(&lease).unwrap();
        let mut root = build(
            &mut heap,
            &lease,
            PreparedTermBuildPlan::build(0, |builder, _| {
                let small = builder.small(42)?;
                let tuple = builder.tuple(&[small])?;
                builder.select_result(tuple)
            })
            .unwrap(),
        );
        collect(
            &mut heap,
            &lease,
            RegionSetCollectionKind::Minor,
            Some(&mut root),
        );
        collect(
            &mut heap,
            &lease,
            RegionSetCollectionKind::Minor,
            Some(&mut root),
        );
        assert!(heap.with_term_scope(|scope| scope.observation().old_len) > 0);
        heap.with_term_scope(|mut scope| {
            assert!(!scope.has_young_cursor_capacity(20_400));
            let before = scope.observation();
            let constructed = scope.committed_allocation_words();
            scope
                .ensure_young_cursor_capacity_with_inventory(
                    &lease,
                    20_400,
                    1400,
                    amortize,
                    |admission| {
                        admission
                            .admit(root)
                            .unwrap_or_else(|_| panic!("complete-root cursor reserve"));
                        let mut roots = Rootset::with_capacity(1);
                        roots.push(&mut root);
                        Ok::<_, Infallible>(roots)
                    },
                )
                .unwrap_or_else(|_| panic!("complete-root cursor reserve"));
            assert_eq!(scope.observation().young_limit, before.young_limit);
            assert_eq!(scope.observation().minor_gcs, before.minor_gcs);
            assert_eq!(scope.committed_allocation_words(), constructed);
            assert!(scope.has_young_cursor_capacity(20_400));
            assert_eq!(scope.has_young_cursor_capacity(40_800), amortize);
            scope
                .with_term_ref(root, |value| {
                    assert_eq!(
                        value
                            .with_tuple_element(0, |field| field.as_small())
                            .unwrap(),
                        Some(Some(42))
                    );
                })
                .unwrap();
            let nil = scope.nil();
            for _ in 0..if amortize { 4 } else { 1 } {
                let built = scope
                    .with_young_built_term(20_400, 0, |cursor| {
                        let mut list = nil;
                        for _ in 0..10_200 {
                            list = cursor.alloc_cons(cursor.small(7)?, list)?;
                        }
                        Ok(list)
                    })
                    .unwrap();
                assert!(
                    built.is_some(),
                    "reserved tail supports consecutive cursor builds"
                );
            }
        });
    }
}

#[test]
fn young_cursor_gc_demand_is_consumed_and_admits_repeated_slot_builds() {
    struct ResetSlot;
    impl Drop for ResetSlot {
        fn drop(&mut self) {
            crate::clear_alloc_pressure_cap();
        }
    }
    let _reset = ResetSlot;
    let runtime = dreamvm_term::VmIdentityRuntimeOwner::new(dreamvm_term::VmIdentityDomain::new());
    let (_domain, lease) = runtime.claim_term_domain_owner().unwrap();
    let mut heap = ProcessHeap::new_in_term_domain(&lease).unwrap();
    heap.with_term_scope(|mut scope| scope.note_young_cursor_demand(20_400));
    assert_eq!(heap.young_limit(), INITIAL_HEAP_SIZE);
    collect(&mut heap, &lease, RegionSetCollectionKind::Full, None);
    assert!(heap.young_limit() >= 81_600);
    heap.with_term_scope(|mut scope| {
        assert_eq!(scope.policy.young_cursor_heap_floor_shift, 0);
        scope
            .ensure_young_cursor_capacity_with_inventory(&lease, 20_400, 0, true, |_| {
                Ok::<_, Infallible>(Rootset::with_capacity(0))
            })
            .unwrap_or_else(|_| panic!("complete-root cursor reserve"));
        let (limit, occupied) = scope.young_allocation_pressure_base();
        crate::arm_alloc_pressure_cap(limit, occupied);
        let nil = scope.nil();
        for _ in 0..4 {
            assert!(
                crate::request_young_capacity(20_400),
                "logical headroom fits the next cursor build"
            );
            let built = scope
                .with_young_built_term(20_400, 0, |cursor| {
                    let mut list = nil;
                    for _ in 0..10_200 {
                        list = cursor.alloc_cons(cursor.small(7)?, list)?;
                    }
                    Ok(list)
                })
                .unwrap();
            assert!(built.is_some());
            let (_, occupied) = scope.young_allocation_pressure_base();
            dreamvm_term::refresh_young_alloc_occupancy(occupied);
        }
        assert!(!crate::young_alloc_pressure());
    });
    collect(&mut heap, &lease, RegionSetCollectionKind::Full, None);
    assert_eq!(
        heap.young_limit(),
        INITIAL_HEAP_SIZE,
        "one-time demand does not pin a lifetime floor"
    );
}
