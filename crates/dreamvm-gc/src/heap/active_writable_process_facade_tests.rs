use core::convert::Infallible;

use dreamvm_term::{
    OwnedBitstringBytes, PreparedTermBuildPlan, RegionSetWritableAppendMode, TermBuildRootMap,
    VmIdentityDomain, VmIdentityRuntimeOwner,
};

use super::*;

// Heaptrack observes allocations in the real facade, including populated
// owner admission, successful append and source-preserving refusal paths.
#[test]
#[ignore = "fixed-work allocation profiling"]
fn writable_pin_allocation_profile() {
    let case = std::env::var("DREAM_GC_PIN_CASE").unwrap_or_else(|_| "fit".into());
    let iterations =
        std::env::var("DREAM_GC_PIN_ITERS").map_or(100, |value| value.parse::<usize>().unwrap());
    assert!(iterations > 0);
    assert!(matches!(case.as_str(), "fit" | "pinned" | "refuse"));
    let vm = VmIdentityDomain::new();
    let runtime = VmIdentityRuntimeOwner::new(vm);
    let (_owner, lease) = runtime.claim_term_domain_owner().unwrap();
    let mut digest = 0;
    for _ in 0..iterations {
        let mut heap = ProcessHeap::new_in_term_domain(&lease).unwrap();
        let mut source = heap.with_term_scope(|scope| scope.nil());
        let plan = PreparedTermBuildPlan::build(0, |builder, _roots| {
            let active = builder.active_writable_binary(64)?;
            let item = builder.small(7)?;
            let mut list = builder.nil()?;
            for _ in 0..16 {
                list = builder.cons(item, list)?;
            }
            let tuple = builder.tuple(&[active, list])?;
            builder.select_result(tuple)
        })
        .unwrap();
        heap.with_term_scope(|mut scope| {
            let commit = scope
                .prepare_term_build(
                    &lease,
                    plan,
                    TermBuildRootMap::from_complete_inventory_ordinals(0, Box::new([])).unwrap(),
                    |_atom| -> Result<AtomIndex, Infallible> { unreachable!() },
                    |_admission| Ok::<_, Infallible>(Rootset::with_capacity(0)),
                )
                .unwrap()
                .build()
                .unwrap();
            commit.into_parts().0.publish_into(&mut source);
        });
        if case == "pinned" {
            let mut active = heap.with_term_scope(|scope| scope.nil());
            heap.with_term_scope(|mut scope| {
                assert!(
                    scope
                        .project_tuple_element_into(source, 0, &mut active)
                        .unwrap()
                );
            });
            assert!(
                heap.region_set
                    .pin_writable_binary_for_match_context(active)
                    .unwrap()
            );
        }
        let pin = heap.with_term_scope(|mut scope| {
            scope
                .with_term_ref(source, |tuple| {
                    tuple
                        .with_tuple_element(if case == "refuse" { 1 } else { 0 }, |field| {
                            field.pin().unwrap()
                        })
                        .unwrap()
                        .unwrap()
                })
                .unwrap()
        });
        let tail = OwnedBitstringBytes::try_from_vec(vec![0x5a], 8).unwrap();
        let result = heap.with_term_scope(|mut scope| {
            scope.try_active_writable_append(
                &lease,
                pin,
                tail,
                RegionSetWritableAppendMode::Checked,
            )
        });
        match result {
            Ok(Ok(commit)) => {
                assert_eq!(case, "fit");
                let (built, copied_bits, incident) = commit.into_parts();
                assert_eq!(copied_bits, 0);
                assert!(!incident);
                let mut output = heap.with_term_scope(|scope| scope.nil());
                built.publish_into(&mut output);
                heap.with_term_scope(|mut scope| {
                    scope
                        .with_term_ref(output, |value| {
                            assert_eq!(value.as_binary_bytes().unwrap(), Some(vec![0x5a]))
                        })
                        .unwrap();
                });
                digest += 1;
            }
            Ok(Err(tail)) => {
                assert_eq!(case, "pinned");
                assert_eq!(tail.bit_len(), 8);
                assert_eq!(tail.bytes(), &[0x5a]);
                digest += 2;
            }
            Err(failure) => {
                assert_eq!(case, "refuse");
                assert_eq!(failure.tail.bit_len(), 8);
                assert_eq!(failure.tail.bytes(), &[0x5a]);
                digest += 3;
            }
        }
        heap.with_term_scope(|mut scope| {
            scope
                .with_term_ref(source, |tuple| {
                    assert_eq!(tuple.tuple_arity().unwrap(), Some(2));
                    tuple
                        .with_tuple_element(0, |value| {
                            assert_eq!(value.as_binary_bytes().unwrap(), Some(vec![]));
                        })
                        .unwrap()
                        .unwrap();
                })
                .unwrap();
        });
        heap.with_term_scope(|mut scope| {
            let mut list = scope.nil();
            let mut head = scope.nil();
            assert!(
                scope
                    .project_tuple_element_into(source, 1, &mut list)
                    .unwrap()
            );
            for _ in 0..16 {
                assert!(matches!(
                    scope.project_list_cell_into(&mut list, &mut head).unwrap(),
                    dreamvm_term::RegionSetResidentListCell::Cons
                ));
                scope
                    .with_term_ref(head, |value| assert_eq!(value.as_small(), Some(7)))
                    .unwrap();
            }
            scope
                .with_term_ref(list, |value| assert!(value.is_nil()))
                .unwrap();
        });
        std::hint::black_box(heap);
    }
    println!("case={case} iterations={iterations} digest={digest}");
}

#[test]
fn preparation_retains_tail_and_install_failure_returns_it_before_retry() {
    let vm = VmIdentityDomain::new();
    let runtime = VmIdentityRuntimeOwner::new(vm);
    let (_owner, lease) = runtime.claim_term_domain_owner().unwrap();
    let mut heap = ProcessHeap::new_in_term_domain(&lease).unwrap();
    let mut source = heap.with_term_scope(|scope| scope.nil());
    let mut output = source;
    let plan = PreparedTermBuildPlan::build(0, |builder, roots| {
        assert!(roots.is_empty());
        let active = builder.active_writable_binary(64)?;
        builder.select_result(active)
    })
    .unwrap();
    heap.with_term_scope(|mut scope| {
        let commit = scope
            .prepare_term_build(
                &lease,
                plan,
                TermBuildRootMap::from_complete_inventory_ordinals(0, Box::new([])).unwrap(),
                |_atom| -> Result<AtomIndex, Infallible> {
                    unreachable!("the active builder contains no atoms")
                },
                |_admission| Ok::<_, Infallible>(Rootset::with_capacity(0)),
            )
            .unwrap()
            .build()
            .unwrap();
        commit.into_parts().0.publish_into(&mut source);
    });
    assert_eq!(
        heap.policy.binary_vheap_policy.bin_vheap,
        64 / core::mem::size_of::<usize>()
    );

    let mut tail = Some(OwnedBitstringBytes::try_from_vec(vec![0x5a], 8).unwrap());
    let preparation = heap.with_term_scope(|mut scope| {
        match scope.prepare_active_writable_append(
            &lease,
            1,
            &mut tail,
            RegionSetWritableAppendMode::Checked,
            |admission| {
                admission.admit(source).unwrap();
                let mut roots = Rootset::with_capacity(1);
                roots.push(&mut source);
                Ok::<_, Infallible>(roots)
            },
        ) {
            Ok(_) => Ok(()),
            Err(failure) => Err(failure),
        }
    });
    assert!(matches!(
        preparation,
        Err(ProcessRegionWritableAppendPreparationFailure::SourceOrdinal)
    ));
    assert!(
        tail.is_some(),
        "preparation leaves the move-only tail present"
    );

    let source_before = source;
    heap.policy.binary_vheap_policy = heap.policy.binary_vheap_policy.with_imported_usage(0, 0);
    let policy_before_failure = heap.policy.binary_vheap_policy;
    let failure = heap.with_term_scope(|mut scope| {
        scope
            .prepare_active_writable_append(
                &lease,
                0,
                &mut tail,
                RegionSetWritableAppendMode::Checked,
                |admission| {
                    admission.admit(source).unwrap();
                    let mut roots = Rootset::with_capacity(1);
                    roots.push(&mut source);
                    Ok::<_, Infallible>(roots)
                },
            )
            .unwrap()
            .install()
            .unwrap_err()
    });
    assert_eq!(source, source_before);
    assert_eq!(heap.policy.binary_vheap_policy, policy_before_failure);
    assert!(matches!(
        failure.rejection,
        RegionSetWritableAppendRejection::Build(RegionSetTermBuildRejection::Capacity)
    ));
    tail = Some(failure.tail);

    heap.policy.binary_vheap_policy = heap
        .policy
        .binary_vheap_policy
        .with_imported_usage(64 / core::mem::size_of::<usize>(), 0);
    let commit = heap.with_term_scope(|mut scope| {
        scope
            .prepare_active_writable_append(
                &lease,
                0,
                &mut tail,
                RegionSetWritableAppendMode::Checked,
                |admission| {
                    admission.admit(source).unwrap();
                    let mut roots = Rootset::with_capacity(1);
                    roots.push(&mut source);
                    Ok::<_, Infallible>(roots)
                },
            )
            .unwrap()
            .install()
            .unwrap()
    });
    assert!(tail.is_none());
    let (built, copied_bits, retirement_incident) = commit.into_parts();
    assert_eq!(copied_bits, 0);
    assert!(!retirement_incident);
    built.publish_into(&mut output);
    assert_eq!(
        heap.with_term_scope(|mut scope| {
            scope
                .with_term_ref(output, |binary| binary.as_binary_bytes().unwrap())
                .unwrap()
        }),
        Some(vec![0x5a])
    );
}

#[test]
fn active_writable_append_allocation_accounting() {
    let vm = VmIdentityDomain::new();
    let runtime = VmIdentityRuntimeOwner::new(vm);
    let (_owner, lease) = runtime.claim_term_domain_owner().unwrap();
    let mut heap = ProcessHeap::new_in_term_domain(&lease).unwrap();
    let mut source = heap.with_term_scope(|scope| scope.nil());
    let mut output = source;
    let plan = PreparedTermBuildPlan::build(0, |builder, roots| {
        assert!(roots.is_empty());
        let active = builder.active_writable_binary(64)?;
        builder.select_result(active)
    })
    .unwrap();
    heap.with_term_scope(|mut scope| {
        let commit = scope
            .prepare_term_build(
                &lease,
                plan,
                TermBuildRootMap::from_complete_inventory_ordinals(0, Box::new([])).unwrap(),
                |_atom| -> Result<AtomIndex, Infallible> {
                    unreachable!("the active builder contains no atoms")
                },
                |_admission| Ok::<_, Infallible>(Rootset::with_capacity(0)),
            )
            .unwrap()
            .build()
            .unwrap();
        commit.into_parts().0.publish_into(&mut source);
    });

    let before_checked = heap.committed_allocation_words();

    // Checked append accounts ERL_SUB_BITS_WORDS (5 words)
    let pin_checked = heap.with_term_scope(|mut scope| {
        scope
            .with_term_ref(source, |term| term.pin().unwrap())
            .unwrap()
    });
    let tail_checked = OwnedBitstringBytes::try_from_vec(vec![0x41], 8).unwrap();
    let commit = heap
        .with_term_scope(|mut scope| {
            scope.try_active_writable_append(
                &lease,
                pin_checked,
                tail_checked,
                RegionSetWritableAppendMode::Checked,
            )
        })
        .unwrap()
        .ok()
        .unwrap();
    commit.into_parts().0.publish_into(&mut output);

    assert_eq!(
        heap.committed_allocation_words(),
        before_checked + 5,
        "Checked append must account ERL_SUB_BITS_WORDS (5 words) for the allocated sub-binary"
    );

    let before_private = heap.committed_allocation_words();

    // Private append mutates the sub-binary in place and accounts 0 words
    let pin_private = heap.with_term_scope(|mut scope| {
        scope
            .with_term_ref(output, |term| term.pin().unwrap())
            .unwrap()
    });
    let tail_private = OwnedBitstringBytes::try_from_vec(vec![0x42], 8).unwrap();
    let commit = heap
        .with_term_scope(|mut scope| {
            scope.try_active_writable_append(
                &lease,
                pin_private,
                tail_private,
                RegionSetWritableAppendMode::Private,
            )
        })
        .unwrap()
        .ok()
        .unwrap();
    commit.into_parts().0.publish_into(&mut output);

    assert_eq!(
        heap.committed_allocation_words(),
        before_private,
        "Private append reuses the sub-binary in place and must account 0 words"
    );
}

#[test]
fn cursor_free_process_scope_builders_respect_slot_accounting_and_encode_fence() {
    use core::num::NonZeroU64;

    let domain = dreamvm_term::VmIdentityDomain::new();
    let runtime = dreamvm_term::VmIdentityRuntimeOwner::new(domain);
    let (_term_domain, lease) = runtime.claim_term_domain_owner().unwrap();
    let mut heap = ProcessHeap::new_in_term_domain(&lease).unwrap();

    // Fresh empty ProcessHeap has 0 young words, so non-empty direct builders return Ok(None)
    // while empty tuple returns Ok(Some(_)) with 0 words committed.
    heap.with_term_scope(|mut scope| {
        crate::with_young_alloc_slot(|slot| {
            let one = scope.small(1).unwrap();
            assert!(scope.alloc_tuple_with_slot(slot, &[]).unwrap().is_some());
            assert_eq!(
                scope.alloc_cons_with_slot(slot, one, scope.nil()).unwrap(),
                None
            );
            assert_eq!(scope.alloc_tuple_with_slot(slot, &[one]).unwrap(), None);
        });
    });
    assert_eq!(heap.committed_allocation_words(), 0);

    // Reserve 64 words of young capacity via minor/full collection sizing.
    heap.with_term_scope(|mut scope| {
        scope
            .collect_with_region_root_inventory_and_max_heap_semantics(
                &lease,
                dreamvm_term::RegionSetCollectionKind::Full,
                INITIAL_HEAP_SIZE,
                ProcessRegionCollectionCapacity::new(0, 64, 64),
                |_admission| {
                    Ok::<_, Infallible>((
                        Rootset::with_capacity(0),
                        ProcessRegionPostCollection::none(),
                        None,
                    ))
                },
            )
            .unwrap();
    });

    let (empty, cons, tuple, updated) = heap.with_term_scope(|mut scope| {
        crate::with_young_alloc_slot(|slot| {
            let empty = scope.alloc_tuple_with_slot(slot, &[]).unwrap().unwrap();
            let cons = scope
                .alloc_cons_with_slot(slot, scope.small(10).unwrap(), scope.nil())
                .unwrap()
                .unwrap();

            let tuple = scope
                .alloc_tuple(&[scope.small(1).unwrap(), scope.small(2).unwrap(), cons])
                .unwrap()
                .unwrap();
            let updated = scope
                .try_alloc_tuple_update_direct_with_slot(
                    slot,
                    tuple,
                    3,
                    &[(1, scope.small(22).unwrap())],
                )
                .unwrap()
                .unwrap();
            (empty, cons, tuple, updated)
        })
    });

    assert_eq!(heap.committed_allocation_words(), 2 + 4 + 4);

    heap.with_term_scope(|mut scope| {
        assert_eq!(
            scope.owner_lexical_class(empty).unwrap(),
            Ok(dreamvm_term::LexicalTermClass::Tuple { arity: 0 })
        );
        let mut head = scope.nil();
        let mut tail = cons;
        assert_eq!(
            scope.project_list_cell_into(&mut tail, &mut head).unwrap(),
            dreamvm_term::RegionSetResidentListCell::Cons
        );
        assert_eq!(head, scope.small(10).unwrap());
        assert_eq!(tail, scope.nil());

        let mut e0 = scope.nil();
        let mut e1 = scope.nil();
        let mut e2 = scope.nil();
        assert!(
            scope
                .project_tuple_element_into(updated, 0, &mut e0)
                .unwrap()
        );
        assert!(
            scope
                .project_tuple_element_into(updated, 1, &mut e1)
                .unwrap()
        );
        assert!(
            scope
                .project_tuple_element_into(updated, 2, &mut e2)
                .unwrap()
        );
        assert_eq!(e0, scope.small(1).unwrap());
        assert_eq!(e1, scope.small(22).unwrap());
        assert_eq!(e2, cons);
        crate::with_young_alloc_slot(|slot| {
            assert_eq!(
                scope
                    .try_alloc_tuple_update_direct_with_slot(slot, tuple, 99, &[(0, e0)])
                    .unwrap(),
                None
            );
        });
    });

    // Encode fence rejects cursor-free direct builders cleanly with 0 words committed.
    let serial = NonZeroU64::new(1).unwrap();
    let claim = heap.with_term_scope(|mut scope| scope.arm_encode_fence(&lease, serial).unwrap());
    let committed_before = heap.committed_allocation_words();
    heap.with_term_scope(|mut scope| {
        crate::with_young_alloc_slot(|slot| {
            let one = scope.small(1).unwrap();
            assert_eq!(
                scope.alloc_cons(one, scope.nil()).unwrap_err(),
                dreamvm_term::RegionSetTermBuildRejection::EncodeFenced
            );
            assert_eq!(
                scope
                    .alloc_cons_with_slot(slot, one, scope.nil())
                    .unwrap_err(),
                dreamvm_term::RegionSetTermBuildRejection::EncodeFenced
            );
            assert_eq!(
                scope.alloc_tuple(&[one]).unwrap_err(),
                dreamvm_term::RegionSetTermBuildRejection::EncodeFenced
            );
            assert_eq!(
                scope.alloc_tuple_with_slot(slot, &[one]).unwrap_err(),
                dreamvm_term::RegionSetTermBuildRejection::EncodeFenced
            );
            assert_eq!(
                scope
                    .try_alloc_tuple_update_direct_with_slot(slot, tuple, 3, &[(0, one)])
                    .unwrap_err(),
                dreamvm_term::RegionSetTermBuildRejection::EncodeFenced
            );
        });
    });
    assert_eq!(heap.committed_allocation_words(), committed_before);
    heap.with_term_scope(|mut scope| scope.release_encode_fence(&lease, serial, &claim).unwrap());
}
