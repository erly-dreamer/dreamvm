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
