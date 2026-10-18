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
        121,
        "direct extents stay physical"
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
    heap.young_limit = 376;
    heap.old_limit = 610;
    heap.max_heap_limits = MaxHeapSizeLimits {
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
        let cohort = sender.with_term_scope(|mut scope| {
            scope
                .detach_message_root_batch(&lease, payload, None, &tag)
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
                ProcessRegionCollectionCapacity::new(1, 1, 0),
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
