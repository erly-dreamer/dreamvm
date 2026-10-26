//! Production authority boundary for the Slice 5b heap cutover.

use std::num::NonZeroU64;

use dreamvm_gc::{
    INITIAL_HEAP_SIZE, ProcessHeap, ProcessOwnedTermCohortDetachCancellation,
    ProcessRegionPostCollection, ProcessTermScope, Rootset,
};
use dreamvm_term::external_manifest::ExternalManifestVmOwner;
use dreamvm_term::{
    ActivatedModuleLiteralCohort, ActivatedModuleLiteralSelection, AtomIndex, ExecutionWord,
    FragmentObjectShape, FragmentReferenceKind, FragmentRootShape, FragmentVmDomain,
    FragmentVmOwner, ModuleLiteralActivationIdentity, ModuleLiteralInput,
    ModuleLiteralValueBatchPreparationRejection, ObjectKind, OwnedBinaryBytes, OwnedBitstringBytes,
    OwnedTerm, OwnedTermCohort, OwnedTermCohortRejection, OwnedTermImportBatchPreparationRejection,
    OwnedTermInstallPreparationRejection, PreparedModuleLiteralValueBatch, PreparedTermBuildPlan,
    RegionSetCollectionKind, RegionSetFragmentInstallRejection, SchedulerTermLease,
    SealedUniqueFragment, SegmentId, TermBuildRootMap, VmIdentityDomain, VmIdentityRuntimeOwner,
    WordCount, WordOffset, atom_registry, execution_word_proof,
};
use erly_etf::Term as EtfTerm;

fn with_detach_scope<R>(
    heap: &mut ProcessHeap,
    run: impl for<'scope> FnOnce(
        ProcessTermScope<'scope>,
        &mut Option<ProcessOwnedTermCohortDetachCancellation>,
    ) -> R,
) -> R {
    let mut cancellation = None;
    let result = heap.with_term_scope(|scope| run(scope, &mut cancellation));
    if let Some(cancellation) = cancellation {
        assert!(cancellation.retire().is_ok());
    }
    result
}

fn activation(generation: u64) -> ModuleLiteralActivationIdentity {
    ModuleLiteralActivationIdentity::new(
        NonZeroU64::new(1).unwrap(),
        NonZeroU64::new(generation).unwrap(),
    )
}

fn prepare_literal_roles(
    cohort: &ActivatedModuleLiteralCohort,
    roles: &[usize],
    lease: &SchedulerTermLease,
) -> PreparedModuleLiteralValueBatch {
    let selections = roles
        .iter()
        .map(|role| {
            cohort
                .roles()
                .get(*role)
                .and_then(|role| cohort.select_role(role))
                .expect("dense role belongs to its exact activation")
        })
        .collect();
    ActivatedModuleLiteralSelection::prepare_same_vm_process_module_literal_batch_import(
        selections, lease,
    )
    .unwrap()
}

fn sealed_two_root_fragment(domain: &FragmentVmDomain) -> SealedUniqueFragment {
    let proof = execution_word_proof();
    let segment = SegmentId::new(1).unwrap();
    let words = vec![
        proof.fragment_header(ObjectKind::Tuple, 1).unwrap(),
        proof.fragment_local(
            dreamvm_term::FragmentReferenceKind::Cons,
            segment,
            WordOffset::new(2).unwrap(),
        ),
        proof.fragment_small(29).unwrap(),
        proof.fragment_nil(),
    ];
    let structural = proof.structural_fragment_segment(
        segment,
        WordCount::new(4).unwrap(),
        words,
        vec![
            proof.fragment_object_start(WordOffset::new(0).unwrap(), FragmentObjectShape::Tuple),
            proof.fragment_object_start(WordOffset::new(2).unwrap(), FragmentObjectShape::Cons),
        ],
    );
    let roots = vec![
        proof.fragment_root_location(
            FragmentRootShape::Boxed,
            segment,
            WordOffset::new(0).unwrap(),
        ),
        proof.fragment_root_location(
            FragmentRootShape::Cons,
            segment,
            WordOffset::new(2).unwrap(),
        ),
    ];
    let (storage, _) = proof
        .fragment_storage_seal_candidate(vec![structural], roots)
        .seal()
        .unwrap()
        .into_parts();
    domain
        .begin_local(storage, domain.empty_local_manifest().unwrap())
        .unwrap()
        .seal()
        .unwrap()
}

fn sealed_io_reply_fragment(
    domain: &FragmentVmDomain,
    io_reply: &AtomIndex,
) -> SealedUniqueFragment {
    let proof = execution_word_proof();
    let segment = SegmentId::new(1).unwrap();
    let words = vec![
        proof.fragment_header(ObjectKind::Tuple, 3).unwrap(),
        proof.fragment_atom(io_reply.index()).unwrap(),
        proof.fragment_local(
            FragmentReferenceKind::Boxed,
            segment,
            WordOffset::new(4).unwrap(),
        ),
        proof.fragment_local(
            FragmentReferenceKind::Cons,
            segment,
            WordOffset::new(8).unwrap(),
        ),
        proof.fragment_header(ObjectKind::Ref, 3).unwrap(),
        proof.fragment_bigint_limb(11),
        proof.fragment_bigint_limb(13),
        proof.fragment_bigint_limb(17),
        proof.fragment_small(29).unwrap(),
        proof.fragment_nil(),
    ];
    let structural = proof.structural_fragment_segment(
        segment,
        WordCount::new(words.len() as u64).unwrap(),
        words,
        vec![
            proof.fragment_object_start(WordOffset::new(0).unwrap(), FragmentObjectShape::Tuple),
            proof.fragment_object_start(WordOffset::new(4).unwrap(), FragmentObjectShape::Ref),
            proof.fragment_object_start(WordOffset::new(8).unwrap(), FragmentObjectShape::Cons),
        ],
    );
    let roots = vec![
        proof.fragment_root_location(
            FragmentRootShape::Boxed,
            segment,
            WordOffset::new(0).unwrap(),
        ),
        proof.fragment_root_location(
            FragmentRootShape::Cons,
            segment,
            WordOffset::new(8).unwrap(),
        ),
    ];
    let (storage, _) = proof
        .fragment_storage_seal_candidate(vec![structural], roots)
        .seal()
        .unwrap()
        .into_parts();
    domain
        .begin_local(storage, domain.empty_local_manifest().unwrap())
        .unwrap()
        .seal()
        .unwrap()
}

fn sealed_inline_io_reply_fragment(
    domain: &FragmentVmDomain,
    io_reply: &AtomIndex,
    reply: &AtomIndex,
) -> SealedUniqueFragment {
    let proof = execution_word_proof();
    let segment = SegmentId::new(1).unwrap();
    let words = vec![
        proof.fragment_header(ObjectKind::Tuple, 3).unwrap(),
        proof.fragment_atom(io_reply.index()).unwrap(),
        proof.fragment_local(
            FragmentReferenceKind::Boxed,
            segment,
            WordOffset::new(4).unwrap(),
        ),
        proof.fragment_atom(reply.index()).unwrap(),
        proof.fragment_header(ObjectKind::Ref, 3).unwrap(),
        proof.fragment_bigint_limb(19),
        proof.fragment_bigint_limb(23),
        proof.fragment_bigint_limb(29),
    ];
    let structural = proof.structural_fragment_segment(
        segment,
        WordCount::new(words.len() as u64).unwrap(),
        words,
        vec![
            proof.fragment_object_start(WordOffset::new(0).unwrap(), FragmentObjectShape::Tuple),
            proof.fragment_object_start(WordOffset::new(4).unwrap(), FragmentObjectShape::Ref),
        ],
    );
    let roots = vec![proof.fragment_root_location(
        FragmentRootShape::Boxed,
        segment,
        WordOffset::new(0).unwrap(),
    )];
    let (storage, _) = proof
        .fragment_storage_seal_candidate(vec![structural], roots)
        .seal()
        .unwrap()
        .into_parts();
    domain
        .begin_local(storage, domain.empty_local_manifest().unwrap())
        .unwrap()
        .seal()
        .unwrap()
}

fn binary_term_build_plan(bytes: Vec<u8>) -> PreparedTermBuildPlan {
    PreparedTermBuildPlan::build(0, |builder, roots| {
        assert!(roots.is_empty());
        let binary = builder.binary(OwnedBinaryBytes::from_vec(bytes))?;
        builder.select_result(binary)
    })
    .unwrap()
}

fn install_resident_binary(
    heap: &mut ProcessHeap,
    lease: &SchedulerTermLease,
    bytes: Vec<u8>,
) -> ExecutionWord {
    let plan = binary_term_build_plan(bytes);
    let commit = heap
        .with_term_scope(|mut scope| {
            scope
                .prepare_term_build(
                    lease,
                    plan,
                    TermBuildRootMap::from_complete_inventory_ordinals(0, Box::new([])).unwrap(),
                    |_| -> Result<AtomIndex, core::convert::Infallible> { unreachable!() },
                    |_admission| Ok::<_, core::convert::Infallible>(Rootset::with_capacity(0)),
                )
                .unwrap()
                .build()
        })
        .unwrap();
    let mut output = heap.with_term_scope(|scope| scope.nil());
    commit.into_parts().0.publish_into(&mut output);
    output
}

#[test]
fn process_heap_region_set_is_joined_to_its_scheduler_term_domain() {
    let runtime = VmIdentityRuntimeOwner::new(VmIdentityDomain::new());
    let (_domain, lease) = runtime.claim_term_domain_owner().unwrap();
    let mut heap = ProcessHeap::new_in_term_domain(&lease).unwrap();
    let immediate = heap.with_term_scope(|scope| scope.small(42).unwrap());
    for kind in [
        RegionSetCollectionKind::Minor,
        RegionSetCollectionKind::Full,
        RegionSetCollectionKind::Hibernate,
    ] {
        let mut heap = ProcessHeap::new_in_term_domain(&lease).unwrap();
        let mut root = immediate;
        let commit = heap
            .collect_with_region_root_inventory(&lease, kind, |admission| {
                admission.admit(root).unwrap();
                let mut roots = Rootset::with_capacity(1);
                roots.push(&mut root);
                Ok::<_, core::convert::Infallible>((roots, ProcessRegionPostCollection::none()))
            })
            .unwrap();
        assert_eq!(commit.stats.total_kept(), 0);
        assert!(!commit.retirement_incident);
        assert_eq!(root, immediate);
        assert_eq!(heap.young_len(), 0);
        assert_eq!(heap.old_len(), 0);
        assert_eq!(heap.bin_vheap(), 0);
        assert_eq!(heap.bin_old_vheap(), 0);
        if kind == RegionSetCollectionKind::Hibernate {
            assert_eq!(heap.young_limit(), INITIAL_HEAP_SIZE);
            assert_eq!(heap.old_limit(), 0);
        }
    }
}

/// The scheduler reads the collection kind from the observation, so the field
/// must be the heap's own escalation predicate.
#[test]
fn observation_publishes_the_minor_escalation_predicate() {
    let runtime = VmIdentityRuntimeOwner::new(VmIdentityDomain::new());
    let (_domain, lease) = runtime.claim_term_domain_owner().unwrap();
    let mut heap = ProcessHeap::new_in_term_domain(&lease).unwrap();
    assert!(!heap.observation().minor_escalates);
    assert!(!heap.minor_escalates_to_major());
    heap.set_max_minor_gcs(0);
    assert!(heap.observation().minor_escalates);
    assert!(heap.minor_escalates_to_major());
}

#[test]
#[allow(
    clippy::result_large_err,
    reason = "the refusal oracle returns the original move-only plan after scope release without adding allocation"
)]
fn scalar_atom_resolution_closing_the_domain_retains_the_unpublished_plan() {
    use core::convert::Infallible;
    use dreamvm_gc::{ProcessRegionTermBuildPreparationFailure, ProcessRegionTermTailBuildFailure};
    use dreamvm_term::TermDomainClockRejection;

    let runtime = VmIdentityRuntimeOwner::new(VmIdentityDomain::new());
    let (domain, lease) = runtime.claim_term_domain_owner().unwrap();
    let mut heap = ProcessHeap::new_in_term_domain(&lease).unwrap();
    let atom = atom_registry::intern("scalar_close_during_resolution");
    let plan = PreparedTermBuildPlan::build(0, |builder, _roots| {
        let value = builder.atom(atom.atom().clone())?;
        builder.select_result(value)
    })
    .unwrap();
    let before = heap.observation();
    let allocation_words = heap.committed_allocation_words();
    let mut resolutions = 0;
    let attempt = heap.with_term_scope(|mut scope| {
        scope.try_term_tail_build(&lease, plan, Vec::new(), |value| {
            resolutions += 1;
            domain.begin_close();
            Ok::<_, Infallible>(atom_registry::intern_atom(&value))
        })
    });
    let retained = match attempt {
        Err(ProcessRegionTermTailBuildFailure::Unprepared {
            plan,
            failure:
                ProcessRegionTermBuildPreparationFailure::TermDomain(TermDomainClockRejection::Closing),
        }) => plan,
        _ => panic!("closing atom resolution must refuse publication"),
    };
    assert_eq!(resolutions, 1);
    assert_eq!(heap.observation(), before);
    assert_eq!(heap.committed_allocation_words(), allocation_words);
    let original_value = retained
        .prepare_rootless_scalar(|value| Ok::<_, Infallible>(atom_registry::intern_atom(&value)))
        .unwrap()
        .expect("the refused scalar plan retains its exact value");
    let proof = execution_word_proof();
    assert_eq!(original_value, proof.atom(atom.index()).unwrap());
}

#[test]
fn selected_collections_settle_all_five_binary_vheap_words_from_physical_totals() {
    let runtime = VmIdentityRuntimeOwner::new(VmIdentityDomain::new());
    let (_domain, lease) = runtime.claim_term_domain_owner().unwrap();
    for kind in [
        RegionSetCollectionKind::Minor,
        RegionSetCollectionKind::Full,
        RegionSetCollectionKind::Hibernate,
    ] {
        let mut heap = ProcessHeap::new_in_term_domain(&lease).unwrap();
        assert_eq!(
            heap.with_term_scope(|mut scope| scope.set_min_bin_vheap_size(75_113)),
            dreamvm_gc::BIN_VH_MIN_SIZE
        );
        let mut root = install_resident_binary(&mut heap, &lease, vec![0x5a; 65]);
        let before = heap.observation();
        assert_eq!(before.bin_vheap, 65 / core::mem::size_of::<usize>());
        assert_eq!(before.bin_old_vheap, 0);
        assert_eq!(before.min_bin_vheap_size, 75_113);

        heap.collect_with_region_root_inventory(&lease, kind, |admission| {
            admission.admit(root).unwrap();
            let mut roots = Rootset::with_capacity(1);
            roots.push(&mut root);
            Ok::<_, core::convert::Infallible>((roots, ProcessRegionPostCollection::none()))
        })
        .unwrap();
        let after = heap.observation();
        assert_eq!(after.cold_allocation_words, 0);
        assert!(!after.cold_allocation_pressure);
        while !heap.observation().cold_allocation_pressure {
            let plan = binary_term_build_plan(vec![0x6b; 65]);
            heap.with_term_scope(|mut scope| {
                scope
                    .prepare_term_build(
                        &lease,
                        plan,
                        TermBuildRootMap::from_complete_inventory_ordinals(1, Box::new([]))
                            .unwrap(),
                        |_| -> Result<AtomIndex, core::convert::Infallible> { unreachable!() },
                        |admission| {
                            admission.admit(root).unwrap();
                            let mut roots = Rootset::with_capacity(1);
                            roots.push(&mut root);
                            Ok::<_, core::convert::Infallible>(roots)
                        },
                    )
                    .unwrap()
                    .build()
            })
            .unwrap();
        }
        let debt = heap.observation().cold_allocation_words;
        assert!(debt > heap.observation().young_limit);
        assert!(debt > 0);
        let refused = heap.collect_with_region_root_inventory(&lease, kind, |_admission| {
            Err::<(Rootset<'_>, ProcessRegionPostCollection<'_>), ()>(())
        });
        assert!(refused.is_err());
        assert_eq!(heap.observation().cold_allocation_words, debt);
        heap.collect_with_region_root_inventory(&lease, kind, |admission| {
            admission.admit(root).unwrap();
            let mut roots = Rootset::with_capacity(1);
            roots.push(&mut root);
            Ok::<_, core::convert::Infallible>((roots, ProcessRegionPostCollection::none()))
        })
        .unwrap();
        assert_eq!(heap.observation().cold_allocation_words, 0);
        assert!(!heap.observation().cold_allocation_pressure);
        let settled = heap.observation();
        assert_eq!(after.min_bin_vheap_size, 75_113);
        assert_eq!(after.bin_vheap_size, 75_113);
        match kind {
            RegionSetCollectionKind::Minor => {
                // A fresh binary above the high-water mark stays young in the
                // first Minor, as in the pinned OTP. That collection establishes
                // the mature prefix; the second Minor promotes the survivor.
                assert_eq!(after.bin_vheap, 65 / core::mem::size_of::<usize>());
                assert_eq!(after.bin_old_vheap, 0);
                assert_eq!(after.bin_old_vheap_size, dreamvm_gc::BIN_VH_MIN_SIZE);
                assert_eq!(settled.bin_vheap, 0);
                assert_eq!(settled.bin_old_vheap, 65 / core::mem::size_of::<usize>());
            }
            RegionSetCollectionKind::Full | RegionSetCollectionKind::Hibernate => {
                assert_eq!(after.bin_vheap, 65 / core::mem::size_of::<usize>());
                assert_eq!(after.bin_old_vheap, 0);
                assert_eq!(after.bin_old_vheap_size, 75_113);
            }
        }
        heap.with_term_scope(|mut scope| {
            scope
                .with_term_ref(root, |term| {
                    assert_eq!(term.as_binary_bytes().unwrap().unwrap().len(), 65)
                })
                .unwrap()
        });
    }
}

#[test]
fn process_term_ref_is_lexical_owner_joined_and_read_only() {
    let runtime = VmIdentityRuntimeOwner::new(VmIdentityDomain::new());
    let (_domain, lease) = runtime.claim_term_domain_owner().unwrap();
    let mut heap = ProcessHeap::new_in_term_domain(&lease).unwrap();
    let atom = dreamvm_term::atom_registry::intern("process_term_ref_atom");
    let (small, atom_word, nil) = heap.with_term_scope(|scope| {
        (
            scope.small(-17).unwrap(),
            scope.atom(&atom).unwrap(),
            scope.nil(),
        )
    });

    heap.with_term_scope(|mut scope| {
        scope
            .with_term_ref(small, |term| {
                assert_eq!(term.as_small(), Some(-17));
                assert!(term.atom_registry_index().is_none());
                assert!(!term.is_nil());
            })
            .unwrap();
        scope
            .with_term_ref(atom_word, |term| {
                assert_eq!(term.atom_registry_index(), Some(atom.index()));
                assert_eq!(term.as_small(), None);
                assert!(!term.is_nil());
            })
            .unwrap();
        scope
            .with_term_ref(nil, |term| {
                assert!(term.is_nil());
                assert_eq!(term.as_small(), None);
                assert!(term.atom_registry_index().is_none());
            })
            .unwrap();
    });
}

#[test]
fn direct_term_builder_commits_complete_inventory_and_unpublished_result_once() {
    let runtime = VmIdentityRuntimeOwner::new(VmIdentityDomain::new());
    let (_domain, lease) = runtime.claim_term_domain_owner().unwrap();
    let mut heap = ProcessHeap::new_in_term_domain(&lease).unwrap();
    let mut first = heap.with_term_scope(|scope| scope.nil());
    let first_plan = PreparedTermBuildPlan::build(0, |builder, roots| {
        assert!(roots.is_empty());
        let value = builder.small(11)?;
        let result = builder.tuple(&[value])?;
        builder.select_result(result)
    })
    .unwrap();
    let first_commit = heap
        .with_term_scope(|mut scope| {
            scope
                .prepare_term_build(
                    &lease,
                    first_plan,
                    TermBuildRootMap::from_complete_inventory_ordinals(0, Box::new([])).unwrap(),
                    |_| -> Result<AtomIndex, core::convert::Infallible> { unreachable!() },
                    |_admission| Ok::<_, core::convert::Infallible>(Rootset::with_capacity(0)),
                )
                .unwrap()
                .build()
        })
        .unwrap();
    first_commit.into_parts().0.publish_into(&mut first);

    let mut second = heap.with_term_scope(|scope| scope.nil());
    let second_plan = PreparedTermBuildPlan::build(1, |builder, roots| {
        let existing = builder.existing(roots.get(0).unwrap())?;
        let nil = builder.nil()?;
        let result = builder.cons(existing, nil)?;
        builder.select_result(result)
    })
    .unwrap();
    let second_commit = heap
        .with_term_scope(|mut scope| {
            scope
                .prepare_term_build(
                    &lease,
                    second_plan,
                    TermBuildRootMap::from_complete_inventory_ordinals(1, Box::new([0])).unwrap(),
                    |_| -> Result<AtomIndex, core::convert::Infallible> { unreachable!() },
                    |admission| {
                        admission.admit(first).unwrap();
                        let mut roots = Rootset::with_capacity(1);
                        roots.push(&mut first);
                        Ok::<_, core::convert::Infallible>(roots)
                    },
                )
                .unwrap()
                .build()
        })
        .unwrap();
    second_commit.into_parts().0.publish_into(&mut second);

    let original_roots = [first, second];
    let policy_before = heap.observation();
    let mut output = heap.with_term_scope(|scope| scope.small(97).unwrap());
    let output_before = output;
    let result_plan = PreparedTermBuildPlan::build(2, |builder, roots| {
        let first = builder.existing(roots.get(0).unwrap())?;
        let second = builder.existing(roots.get(1).unwrap())?;
        let marker = builder.small(29)?;
        let tail = builder.cons(second, marker)?;
        let result = builder.tuple(&[first, tail])?;
        builder.select_result(result)
    })
    .unwrap();
    let commit = heap
        .with_term_scope(|mut scope| {
            scope
                .prepare_term_build(
                    &lease,
                    result_plan,
                    TermBuildRootMap::from_complete_inventory_ordinals(2, Box::new([0, 1]))
                        .unwrap(),
                    |_| -> Result<AtomIndex, core::convert::Infallible> { unreachable!() },
                    |admission| {
                        admission.admit(first).unwrap();
                        admission.admit(second).unwrap();
                        let mut roots = Rootset::with_capacity(2);
                        roots.push(&mut first);
                        roots.push(&mut second);
                        Ok::<_, core::convert::Infallible>(roots)
                    },
                )
                .unwrap()
                .build()
        })
        .unwrap();
    let (built, constructed_objects, constructed_words, retirement_incident) = commit.into_parts();
    built.publish_into(&mut output);
    assert_eq!(constructed_objects, 2);
    assert_eq!(constructed_words, 5);
    assert!(!retirement_incident);
    assert_ne!(output, output_before);
    let policy_after = heap.observation();
    assert_eq!(policy_after.bin_vheap, policy_before.bin_vheap);
    assert_eq!(policy_after.bin_old_vheap, policy_before.bin_old_vheap);
    assert_eq!(policy_after.bin_vheap_size, policy_before.bin_vheap_size);
    assert_eq!(
        policy_after.bin_old_vheap_size,
        policy_before.bin_old_vheap_size
    );
    assert_eq!(
        policy_after.min_bin_vheap_size,
        policy_before.min_bin_vheap_size
    );

    heap.with_term_scope(|mut scope| {
        // Fitting builds retain coordinates; moving builds rewrite the full
        // inventory and reject the old coordinates. Both preserve exact roots.
        for (original, current) in original_roots.into_iter().zip([first, second]) {
            assert_eq!(
                scope.with_term_ref(original, |_| ()).is_ok(),
                original == current,
            );
        }
        for word in [first, second] {
            scope.with_term_ref(word, |_| ()).unwrap();
        }
        scope
            .with_term_ref(output, |tuple| {
                assert_eq!(tuple.tuple_arity().unwrap(), Some(2));
                tuple
                    .with_tuple_element(0, |first| {
                        assert_eq!(first.tuple_arity().unwrap(), Some(1));
                        first
                            .with_tuple_element(0, |value| {
                                assert_eq!(value.as_small(), Some(11));
                            })
                            .unwrap()
                            .unwrap();
                    })
                    .unwrap()
                    .unwrap();
                tuple
                    .with_tuple_element(1, |tail| {
                        tail.with_cons(|second, marker| {
                            second
                                .with_cons(|head, nil| {
                                    assert_eq!(head.tuple_arity().unwrap(), Some(1));
                                    assert!(nil.is_nil());
                                })
                                .unwrap()
                                .unwrap();
                            assert_eq!(marker.as_small(), Some(29));
                        })
                        .unwrap()
                        .unwrap();
                    })
                    .unwrap()
                    .unwrap();
            })
            .unwrap();
    });

    let stable_roots = [first, second];
    let stable_output = output;
    let stable_policy = heap.observation();
    let failure_plan = PreparedTermBuildPlan::build(2, |builder, roots| {
        let first = builder.existing(roots.get(0).unwrap())?;
        builder.select_result(first)
    })
    .unwrap();
    let failure_map = TermBuildRootMap::from_complete_inventory_ordinals(2, Box::new([0])).unwrap();
    let failure = heap.with_term_scope(|mut scope| {
        match scope.prepare_term_build(
            &lease,
            failure_plan,
            failure_map,
            |_| -> Result<AtomIndex, core::convert::Infallible> { unreachable!() },
            |_admission| -> Result<Rootset<'_>, core::convert::Infallible> {
                unreachable!("root-map rejection precedes inventory admission")
            },
        ) {
            Ok(_) => panic!("a plan cannot outnumber its typed local-root map"),
            Err(failure) => failure,
        }
    });
    assert!(matches!(
        failure,
        dreamvm_gc::ProcessRegionTermBuildPreparationFailure::Plan(
            dreamvm_term::TermBuildPlanPreparationRejection::RootMapArity {
                expected: 2,
                observed: 1,
            }
        )
    ));
    assert_eq!([first, second], stable_roots);
    assert_eq!(output, stable_output);
    assert_eq!(heap.observation(), stable_policy);
}

#[test]
fn direct_binary_builder_settles_all_five_vheap_policy_words_once() {
    let runtime = VmIdentityRuntimeOwner::new(VmIdentityDomain::new());
    let (_domain, lease) = runtime.claim_term_domain_owner().unwrap();
    let mut heap = ProcessHeap::new_in_term_domain(&lease).unwrap();
    heap.with_term_scope(|mut scope| scope.set_min_bin_vheap_size(50_000));
    let policy_before = heap.observation();
    let output = install_resident_binary(&mut heap, &lease, vec![0x5a; 65]);

    let policy_after = heap.observation();
    assert_eq!(policy_after.bin_vheap, policy_before.bin_vheap + 65 / 8);
    assert_eq!(policy_after.bin_old_vheap, policy_before.bin_old_vheap);
    assert_eq!(policy_after.bin_vheap_size, policy_before.bin_vheap_size);
    assert_eq!(
        policy_after.bin_old_vheap_size,
        policy_before.bin_old_vheap_size
    );
    assert_eq!(
        policy_after.min_bin_vheap_size,
        policy_before.min_bin_vheap_size
    );
    heap.with_term_scope(|mut scope| scope.with_term_ref(output, |term| assert!(!term.is_nil())))
        .unwrap();
}

#[test]
fn direct_bitstring_builder_rewrites_complete_inventory_and_settles_vheap_policy() {
    let runtime = VmIdentityRuntimeOwner::new(VmIdentityDomain::new());
    let (_domain, lease) = runtime.claim_term_domain_owner().unwrap();
    let mut heap = ProcessHeap::new_in_term_domain(&lease).unwrap();
    heap.with_term_scope(|mut scope| scope.set_min_bin_vheap_size(50_000));

    let mut live = heap.with_term_scope(|scope| scope.nil());
    let seed = PreparedTermBuildPlan::build(0, |builder, roots| {
        assert!(roots.is_empty());
        let marker = builder.small(29)?;
        let tuple = builder.tuple(&[marker])?;
        builder.select_result(tuple)
    })
    .unwrap();
    let seed_commit = heap
        .with_term_scope(|mut scope| {
            scope
                .prepare_term_build(
                    &lease,
                    seed,
                    TermBuildRootMap::from_complete_inventory_ordinals(0, Box::new([])).unwrap(),
                    |_| -> Result<AtomIndex, core::convert::Infallible> { unreachable!() },
                    |_admission| Ok::<_, core::convert::Infallible>(Rootset::with_capacity(0)),
                )
                .unwrap()
                .build()
        })
        .unwrap();
    seed_commit.into_parts().0.publish_into(&mut live);

    let stale = live;
    let policy_before = heap.observation();
    let mut bytes = vec![0x5a; 65];
    *bytes.last_mut().unwrap() = 0x80;
    let payload = OwnedBitstringBytes::try_from_vec(bytes, 513).unwrap();
    let plan = PreparedTermBuildPlan::build(0, |builder, roots| {
        assert!(roots.is_empty());
        let bitstring = builder.bitstring(payload)?;
        builder.select_result(bitstring)
    })
    .unwrap();
    let mut output = heap.with_term_scope(|scope| scope.nil());
    let commit = heap
        .with_term_scope(|mut scope| {
            scope
                .prepare_term_build(
                    &lease,
                    plan,
                    TermBuildRootMap::from_complete_inventory_ordinals(1, Box::new([])).unwrap(),
                    |_| -> Result<AtomIndex, core::convert::Infallible> { unreachable!() },
                    |admission| {
                        admission.admit(live).unwrap();
                        let mut roots = Rootset::with_capacity(1);
                        roots.push(&mut live);
                        Ok::<_, core::convert::Infallible>(roots)
                    },
                )
                .unwrap()
                .build()
        })
        .unwrap();
    commit.into_parts().0.publish_into(&mut output);

    let policy_after = heap.observation();
    assert_eq!(policy_after.bin_vheap, policy_before.bin_vheap + 65 / 8);
    assert_eq!(policy_after.bin_old_vheap, policy_before.bin_old_vheap);
    assert_eq!(policy_after.bin_vheap_size, policy_before.bin_vheap_size);
    assert_eq!(
        policy_after.bin_old_vheap_size,
        policy_before.bin_old_vheap_size
    );
    assert_eq!(
        policy_after.min_bin_vheap_size,
        policy_before.min_bin_vheap_size
    );
    heap.with_term_scope(|mut scope| {
        assert!(scope.with_term_ref(stale, |_| ()).is_err());
        scope
            .with_term_ref(live, |tuple| {
                assert_eq!(tuple.tuple_arity().unwrap(), Some(1));
            })
            .unwrap();
        scope
            .with_term_ref(output, |bitstring| assert!(!bitstring.is_nil()))
            .unwrap();
    });
}

#[test]
fn trap_tuple2_builder_installs_one_owner_joined_semantic_result() {
    let runtime = VmIdentityRuntimeOwner::new(VmIdentityDomain::new());
    let (_domain, lease) = runtime.claim_term_domain_owner().unwrap();
    let ok = atom_registry::intern("ok");
    let closed = atom_registry::intern("closed");
    let detached = lease.build_trap_return_tuple2_atoms(&ok, &closed).unwrap();
    let mut heap = ProcessHeap::new_in_term_domain(&lease).unwrap();
    let mut unpublished = heap.with_term_scope(|scope| scope.nil());

    heap.with_term_scope(|mut scope| {
        scope
            .prepare_fragment_root_install(&lease, |_admission| {
                Ok::<_, core::convert::Infallible>(Rootset::with_capacity(0))
            })
            .unwrap()
            .install_prepared_detached_term(detached, &mut unpublished)
    })
    .unwrap();

    heap.with_term_scope(|mut scope| {
        scope
            .with_term_ref(unpublished, |tuple| {
                assert_eq!(tuple.tuple_arity().unwrap(), Some(2));
                tuple
                    .with_tuple_element(0, |first| {
                        assert_eq!(first.atom_registry_index(), Some(ok.index()));
                    })
                    .unwrap()
                    .expect("the trap return has its first atom field");
                tuple
                    .with_tuple_element(1, |second| {
                        assert_eq!(second.atom_registry_index(), Some(closed.index()));
                    })
                    .unwrap()
                    .expect("the trap return has its second atom field");
            })
            .unwrap();
    });
}

#[test]
fn process_heap_fragment_installer_couples_complete_roots_exports_and_policy() {
    let vm = VmIdentityDomain::new();
    let runtime = VmIdentityRuntimeOwner::new(vm.clone());
    let (_domain, lease) = runtime.claim_term_domain_owner().unwrap();
    let (_manifest_owner, manifest_domain) = ExternalManifestVmOwner::new(vm.clone()).unwrap();
    let (_fragment_owner, fragment_domain) = FragmentVmOwner::new(vm, manifest_domain).unwrap();
    let mut heap = ProcessHeap::new_in_term_domain(&lease).unwrap();
    let mut roots = heap.with_term_scope(|scope| {
        [
            scope.small(11).unwrap(),
            scope.small(22).unwrap(),
            scope.nil(),
        ]
    });
    let roots_before_success = roots;
    let mut exported =
        heap.with_term_scope(|scope| [scope.small(91).unwrap(), scope.small(92).unwrap()]);
    let policy_before = heap.observation();
    let fragment = sealed_two_root_fragment(&fragment_domain);

    let commit = heap
        .with_term_scope(|mut scope| {
            let installer = scope
                .prepare_fragment_root_install(&lease, |admission| {
                    let mut rootset = Rootset::with_capacity(roots.len());
                    for slot in &mut roots {
                        admission.admit(*slot).unwrap();
                        rootset.push(slot);
                    }
                    Ok::<_, core::convert::Infallible>(rootset)
                })
                .unwrap();
            installer.install_prepared_fragment(fragment, &mut exported)
        })
        .unwrap();
    assert_eq!(commit.report.exported_roots, 2);
    assert_eq!(commit.report.replacement_young_binary_words, 0);
    assert_eq!(commit.report.replacement_old_binary_words, 0);
    assert!(!commit.retirement_incident);
    assert_ne!(exported[0], exported[1]);
    assert_eq!(roots, roots_before_success);
    heap.with_term_scope(|mut scope| {
        scope
            .with_term_ref(exported[0], |tuple| {
                assert_eq!(tuple.tuple_arity().unwrap(), Some(1));
                tuple
                    .with_tuple_element(0, |child| {
                        child
                            .with_cons(|head, tail| {
                                assert_eq!(head.as_small(), Some(29));
                                assert!(tail.is_nil());
                            })
                            .unwrap()
                            .expect("the tuple child is a cons");
                    })
                    .unwrap()
                    .expect("the payload root is a one-tuple");
            })
            .unwrap();
    });
    let mut sibling_heap = ProcessHeap::new_in_term_domain(&lease).unwrap();
    let mut foreign_callback_ran = false;
    let foreign = sibling_heap.with_term_scope(|mut scope| {
        scope.with_term_ref(exported[0], |_term| {
            foreign_callback_ran = true;
        })
    });
    assert!(foreign.is_err());
    assert!(!foreign_callback_ran);

    let policy_after = heap.observation();
    assert_eq!(policy_after.bin_vheap, 0);
    assert_eq!(policy_after.bin_old_vheap, 0);
    assert_eq!(policy_after.bin_vheap_size, policy_before.bin_vheap_size);
    assert_eq!(
        policy_after.bin_old_vheap_size,
        policy_before.bin_old_vheap_size
    );
    assert_eq!(
        policy_after.min_bin_vheap_size,
        policy_before.min_bin_vheap_size
    );
    let prepared_but_unconsumed = sealed_two_root_fragment(&fragment_domain);
    let live_before_prepare_failure = fragment_domain.lifecycle_snapshot().live_registrations;
    heap.with_term_scope(|mut scope| {
        let failure = match scope.prepare_fragment_root_install(&lease, |_admission| {
            Err::<Rootset<'_>, _>("injected inventory refusal")
        }) {
            Ok(_) => panic!("injected inventory refusal must reject preparation"),
            Err(failure) => failure,
        };
        assert!(matches!(
            failure,
            dreamvm_gc::ProcessRegionFragmentInstallPreparationFailure::Inventory(
                "injected inventory refusal"
            )
        ));
    });
    assert_eq!(
        fragment_domain.lifecycle_snapshot().live_registrations,
        live_before_prepare_failure,
        "inventory preparation failure must not consume the staged source"
    );

    let roots_before = roots;
    let exported_before = exported;
    let policy_before_mismatch = heap.observation();
    let retirements_before = fragment_domain.lifecycle_snapshot().retirements;
    let mut short_export = [roots[0]];
    let short_export_before = short_export;
    let failure = heap
        .with_term_scope(|mut scope| {
            let installer = scope
                .prepare_fragment_root_install(&lease, |admission| {
                    let mut rootset = Rootset::with_capacity(roots.len() + exported.len());
                    for slot in roots.iter_mut().chain(exported.iter_mut()) {
                        admission.admit(*slot).unwrap();
                        rootset.push(slot);
                    }
                    Ok::<_, core::convert::Infallible>(rootset)
                })
                .unwrap();
            installer.install_prepared_fragment(prepared_but_unconsumed, &mut short_export)
        })
        .unwrap_err();
    assert_eq!(
        failure.rejection,
        RegionSetFragmentInstallRejection::ExportedRootCountMismatch {
            expected: 1,
            observed: 2,
        }
    );
    assert!(!failure.retirement_incident);
    assert_eq!(roots, roots_before);
    assert_eq!(exported, exported_before);
    assert_eq!(short_export, short_export_before);
    assert_eq!(heap.observation(), policy_before_mismatch);
    assert_eq!(
        fragment_domain.lifecycle_snapshot().retirements,
        retirements_before + 1
    );
}

#[test]
fn same_vm_owned_term_install_resolves_atoms_and_preserves_shared_sources() {
    use core::convert::Infallible;

    let vm = VmIdentityDomain::new();
    let runtime = VmIdentityRuntimeOwner::new(vm.clone());
    let (_domain, lease) = runtime.claim_term_domain_owner().unwrap();
    let (_manifest_owner, manifest_domain) = ExternalManifestVmOwner::new(vm.clone()).unwrap();
    let (_fragment_owner, fragment_domain) =
        FragmentVmOwner::new(vm.clone(), manifest_domain).unwrap();

    let mut owned_roots = sealed_two_root_fragment(&fragment_domain)
        .into_owned_roots()
        .unwrap()
        .into_terms();
    let owned_tuple = owned_roots.next().unwrap();
    let owned_cons = owned_roots.next().unwrap();
    assert!(owned_roots.next().is_none());
    let surviving_tuple = owned_tuple.clone();

    let mut destination = ProcessHeap::new_in_term_domain(&lease).unwrap();
    let mut existing = destination.with_term_scope(|scope| [scope.nil(), scope.nil()]);
    destination
        .with_term_scope(|mut scope| {
            let installer = scope
                .prepare_fragment_root_install(&lease, |_admission| {
                    Ok::<_, Infallible>(Rootset::with_capacity(0))
                })
                .unwrap();
            installer.install_prepared_fragment(
                sealed_two_root_fragment(&fragment_domain),
                &mut existing,
            )
        })
        .unwrap();
    let original_existing = existing; // Fitting imports retain these canonical roots.
    let policy_before = destination.observation();
    let mut installed = destination.with_term_scope(|scope| scope.nil());
    let mut shared_resolver_calls = 0_usize;
    let commit = destination
        .with_term_scope(|mut scope| {
            let installer = scope
                .prepare_same_vm_owned_term_install(
                    &lease,
                    owned_tuple,
                    |_| -> Result<AtomIndex, Infallible> {
                        shared_resolver_calls += 1;
                        unreachable!("a shared Fragment root does not resolve an atom")
                    },
                    |admission| {
                        let mut roots = Rootset::with_capacity(existing.len());
                        for root in &mut existing {
                            admission.admit(*root).unwrap();
                            roots.push(root);
                        }
                        Ok::<_, Infallible>(roots)
                    },
                )
                .unwrap();
            installer.install(&mut installed)
        })
        .unwrap();
    assert_eq!(shared_resolver_calls, 0);
    assert_eq!(commit.report.exported_roots, 1);
    assert_eq!(commit.report.imported_young_binary_words, 0);
    assert_eq!(destination.observation().bin_vheap, policy_before.bin_vheap);
    assert_eq!(
        destination.observation().bin_old_vheap,
        policy_before.bin_old_vheap
    );
    assert_eq!(
        destination.observation().bin_vheap_size,
        policy_before.bin_vheap_size
    );
    assert_eq!(
        destination.observation().bin_old_vheap_size,
        policy_before.bin_old_vheap_size
    );
    assert_eq!(
        destination.observation().min_bin_vheap_size,
        policy_before.min_bin_vheap_size
    );
    destination.with_term_scope(|mut scope| {
        assert_eq!(
            existing, original_existing,
            "a fitting import preserves its original owner"
        );
        for original_root in original_existing {
            assert!(scope.with_term_ref(original_root, |_| ()).is_ok());
        }
        scope
            .with_term_ref(installed, |tuple| {
                assert_eq!(tuple.tuple_arity().unwrap(), Some(1));
                tuple
                    .with_tuple_element(0, |child| {
                        child
                            .with_cons(|head, tail| {
                                assert_eq!(head.as_small(), Some(29));
                                assert!(tail.is_nil());
                            })
                            .unwrap()
                            .expect("the installed owned tuple retains its cons child");
                    })
                    .unwrap()
                    .unwrap();
            })
            .unwrap();
    });

    let mut second_destination = ProcessHeap::new_in_term_domain(&lease).unwrap();
    let mut second_slot = second_destination.with_term_scope(|scope| scope.nil());
    second_destination
        .with_term_scope(|mut scope| {
            scope
                .prepare_same_vm_owned_term_install(
                    &lease,
                    surviving_tuple,
                    |_| -> Result<AtomIndex, Infallible> {
                        unreachable!("a shared Fragment root does not resolve an atom")
                    },
                    |_admission| Ok::<_, Infallible>(Rootset::with_capacity(0)),
                )
                .unwrap()
                .install(&mut second_slot)
        })
        .unwrap();
    second_destination.with_term_scope(|mut scope| {
        scope
            .with_term_ref(second_slot, |tuple| {
                assert_eq!(tuple.tuple_arity().unwrap(), Some(1));
            })
            .unwrap();
    });
    drop(owned_cons);

    let destination_atom = AtomIndex::pack("owned_install_atom".parse().unwrap(), 91, 8);
    let canonical = destination_atom.atom().clone();
    let mut atom_slot = destination.with_term_scope(|scope| scope.nil());
    let mut atom_resolver_calls = 0_usize;
    destination
        .with_term_scope(|mut scope| {
            scope
                .prepare_same_vm_owned_term_install(
                    &lease,
                    OwnedTerm::portable_atom(canonical.clone()),
                    |atom| {
                        atom_resolver_calls += 1;
                        assert_eq!(&atom, destination_atom.atom());
                        Ok::<_, Infallible>(destination_atom.clone())
                    },
                    |_admission| Ok::<_, Infallible>(Rootset::with_capacity(0)),
                )
                .unwrap()
                .install(&mut atom_slot)
        })
        .unwrap();
    assert_eq!(atom_resolver_calls, 1);
    destination.with_term_scope(|mut scope| {
        scope
            .with_term_ref(atom_slot, |atom| {
                assert_eq!(atom.atom_registry_index(), Some(destination_atom.index()));
            })
            .unwrap();
    });

    let mut inventory_ran = false;
    let policy_before_resolution_failure = destination.observation();
    let failure = destination.with_term_scope(|mut scope| {
        match scope.prepare_same_vm_owned_term_install(
            &lease,
            OwnedTerm::portable_atom(canonical.clone()),
            |_| Err::<AtomIndex, _>("resolver refused"),
            |_admission| {
                inventory_ran = true;
                Ok::<_, Infallible>(Rootset::with_capacity(0))
            },
        ) {
            Ok(_) => panic!("a failed resolver must not prepare an installer"),
            Err(failure) => failure,
        }
    });
    assert!(matches!(
        failure,
        dreamvm_gc::ProcessRegionOwnedTermInstallPreparationFailure::OwnedTerm(
            OwnedTermInstallPreparationRejection::AtomResolution("resolver refused")
        )
    ));
    assert!(!inventory_ran);
    assert_eq!(destination.observation(), policy_before_resolution_failure);

    let wrong_atom = AtomIndex::pack("wrong_owned_atom".parse().unwrap(), 7, 0);
    let mismatch = destination.with_term_scope(|mut scope| {
        match scope.prepare_same_vm_owned_term_install(
            &lease,
            OwnedTerm::portable_atom(canonical),
            |_| Ok::<_, Infallible>(wrong_atom.clone()),
            |_admission| Ok::<_, Infallible>(Rootset::with_capacity(0)),
        ) {
            Ok(_) => panic!("a mismatched atom identity must not prepare an installer"),
            Err(failure) => failure,
        }
    });
    assert!(matches!(
        mismatch,
        dreamvm_gc::ProcessRegionOwnedTermInstallPreparationFailure::OwnedTerm(
            OwnedTermInstallPreparationRejection::AtomIdentityMismatch
        )
    ));

    for owned in [
        OwnedTerm::portable_small(-9).unwrap(),
        OwnedTerm::portable_nil(),
    ] {
        let mut slot = destination.with_term_scope(|scope| scope.nil());
        destination
            .with_term_scope(|mut scope| {
                scope
                    .prepare_same_vm_owned_term_install(
                        &lease,
                        owned,
                        |_| -> Result<AtomIndex, Infallible> {
                            unreachable!("small and nil do not resolve atoms")
                        },
                        |_admission| Ok::<_, Infallible>(Rootset::with_capacity(0)),
                    )
                    .unwrap()
                    .install(&mut slot)
            })
            .unwrap();
    }

    let foreign_vm = VmIdentityDomain::new();
    let foreign_runtime = VmIdentityRuntimeOwner::new(foreign_vm.clone());
    let (_foreign_term_owner, foreign_lease) = foreign_runtime.claim_term_domain_owner().unwrap();
    let (_foreign_manifest_owner, foreign_manifest_domain) =
        ExternalManifestVmOwner::new(foreign_vm.clone()).unwrap();
    let (_foreign_fragment_owner, foreign_fragment_domain) =
        FragmentVmOwner::new(foreign_vm, foreign_manifest_domain).unwrap();
    let foreign_owned = sealed_two_root_fragment(&foreign_fragment_domain)
        .into_owned_roots()
        .unwrap()
        .into_terms()
        .next()
        .unwrap();
    let foreign_survivor = foreign_owned.clone();
    let foreign_lifecycle_before = foreign_fragment_domain.lifecycle_snapshot();
    let existing_before_foreign = existing;
    let slot_before_foreign = installed;
    let output_before_foreign = atom_slot;
    let policy_before_foreign = destination.observation();
    let foreign_failure = destination
        .with_term_scope(|mut scope| {
            scope
                .prepare_same_vm_owned_term_install(
                    &lease,
                    foreign_owned,
                    |_| -> Result<AtomIndex, Infallible> {
                        unreachable!("a shared Fragment root does not resolve an atom")
                    },
                    |admission| {
                        let mut roots = Rootset::with_capacity(existing.len() + 1);
                        for root in &mut existing {
                            admission.admit(*root).unwrap();
                            roots.push(root);
                        }
                        admission.admit(installed).unwrap();
                        roots.push(&mut installed);
                        Ok::<_, Infallible>(roots)
                    },
                )
                .unwrap()
                .install(&mut atom_slot)
        })
        .unwrap_err();
    assert_eq!(
        foreign_failure.rejection,
        RegionSetFragmentInstallRejection::SourceVmMismatch
    );
    assert_eq!(existing, existing_before_foreign);
    assert_eq!(installed, slot_before_foreign);
    assert_eq!(atom_slot, output_before_foreign);
    assert_eq!(destination.observation(), policy_before_foreign);
    let foreign_lifecycle_rejected = foreign_fragment_domain.lifecycle_snapshot();
    assert_eq!(
        foreign_lifecycle_rejected.admission_attempts,
        foreign_lifecycle_before.admission_attempts + 1
    );
    assert_eq!(
        foreign_lifecycle_rejected.admitted_candidates,
        foreign_lifecycle_before.admitted_candidates
    );
    assert_eq!(
        foreign_lifecycle_rejected.live_registrations,
        foreign_lifecycle_before.live_registrations
    );
    assert_eq!(
        foreign_lifecycle_rejected.retirements,
        foreign_lifecycle_before.retirements
    );
    assert_eq!(
        foreign_lifecycle_rejected.live_backing_requested_bytes,
        foreign_lifecycle_before.live_backing_requested_bytes
    );
    assert_eq!(
        foreign_lifecycle_rejected.live_backing_requested_allocations,
        foreign_lifecycle_before.live_backing_requested_allocations
    );

    let mut foreign_destination = ProcessHeap::new_in_term_domain(&foreign_lease).unwrap();
    let mut foreign_slot = foreign_destination.with_term_scope(|scope| scope.nil());
    foreign_destination
        .with_term_scope(|mut scope| {
            scope
                .prepare_same_vm_owned_term_install(
                    &foreign_lease,
                    foreign_survivor,
                    |_| -> Result<AtomIndex, Infallible> {
                        unreachable!("a shared Fragment root does not resolve an atom")
                    },
                    |_admission| Ok::<_, Infallible>(Rootset::with_capacity(0)),
                )
                .unwrap()
                .install(&mut foreign_slot)
        })
        .unwrap();
    let foreign_lifecycle_after = foreign_fragment_domain.lifecycle_snapshot();
    assert_eq!(
        foreign_lifecycle_after.live_registrations + 1,
        foreign_lifecycle_before.live_registrations
    );
    assert_eq!(
        foreign_lifecycle_after.retirements,
        foreign_lifecycle_before.retirements + 1
    );
    foreign_destination.with_term_scope(|mut scope| {
        scope
            .with_term_ref(foreign_slot, |tuple| {
                assert_eq!(tuple.tuple_arity().unwrap(), Some(1));
            })
            .unwrap();
    });
}

#[test]
fn activated_module_literal_batch_installs_through_complete_process_roots() {
    use core::convert::Infallible;

    let vm = VmIdentityDomain::new();
    let runtime = VmIdentityRuntimeOwner::new(vm.clone());
    let (_domain, lease) = runtime.claim_term_domain_owner().unwrap();
    let (_manifest_owner, manifest_domain) = ExternalManifestVmOwner::new(vm.clone()).unwrap();
    let (_fragment_owner, fragment_domain) =
        FragmentVmOwner::new(vm.clone(), manifest_domain).unwrap();
    let literal = EtfTerm::Map(
        (0_u8..33)
            .rev()
            .map(|key| {
                (
                    EtfTerm::SmallInteger(key),
                    EtfTerm::Tuple(vec![EtfTerm::SmallInteger(key + 1)]),
                )
            })
            .collect(),
    );
    let cohort = lease
        .activate_module_literal_image(
            &[ModuleLiteralInput::etf(&literal)],
            activation(1),
            |atom| Ok::<_, Infallible>(atom_registry::intern_atom(&atom)),
        )
        .unwrap();

    let mut destination = ProcessHeap::new_in_term_domain(&lease).unwrap();
    let mut existing = destination.with_term_scope(|scope| [scope.nil(), scope.nil()]);
    destination
        .with_term_scope(|mut scope| {
            scope
                .prepare_fragment_root_install(&lease, |_admission| {
                    Ok::<_, Infallible>(Rootset::with_capacity(0))
                })
                .unwrap()
                .install_prepared_fragment(
                    sealed_two_root_fragment(&fragment_domain),
                    &mut existing,
                )
        })
        .unwrap();
    let stale_existing = existing;
    let policy_before = destination.observation();
    let prepared = prepare_literal_roles(&cohort, &[0], &lease);
    let commit = destination
        .with_term_scope(|mut scope| {
            let installer = scope
                .prepare_same_vm_module_literal_batch_install(&lease, prepared, |admission| {
                    let mut roots = Rootset::with_capacity(existing.len());
                    for root in &mut existing {
                        admission.admit(*root).unwrap();
                        roots.push(root);
                    }
                    Ok::<_, Infallible>(roots)
                })
                .unwrap();
            installer.install()
        })
        .unwrap();
    let (built, report, retirement_incident) = commit.into_parts();
    assert!(!retirement_incident);
    assert_eq!(report.exported_roots, 1);
    assert_eq!(report.imported_young_binary_words, 0);
    assert_eq!(report.imported_young_binary_leases, 0);
    let mut output = destination.with_term_scope(|scope| scope.nil());
    built
        .into_values()
        .next()
        .unwrap()
        .publish_into(&mut output);
    let policy_after = destination.observation();
    assert_eq!(policy_after.bin_vheap, policy_before.bin_vheap);
    assert_eq!(policy_after.bin_old_vheap, policy_before.bin_old_vheap);
    assert_eq!(policy_after.bin_vheap_size, policy_before.bin_vheap_size);
    assert_eq!(
        policy_after.bin_old_vheap_size,
        policy_before.bin_old_vheap_size
    );
    assert_eq!(
        policy_after.min_bin_vheap_size,
        policy_before.min_bin_vheap_size
    );
    destination.with_term_scope(|mut scope| {
        for stale in stale_existing {
            assert!(scope.with_term_ref(stale, |_| ()).is_err());
        }
        for rewritten in existing {
            scope.with_term_ref(rewritten, |_| ()).unwrap();
        }
        scope.with_term_ref(output, |_| ()).unwrap();
    });

    let mut second_destination = ProcessHeap::new_in_term_domain(&lease).unwrap();
    let mut second_output = second_destination.with_term_scope(|scope| scope.nil());
    let surviving_source = prepare_literal_roles(&cohort, &[0], &lease);
    second_destination.with_term_scope(|mut scope| {
        let commit = scope
            .prepare_same_vm_module_literal_batch_install(&lease, surviving_source, |_admission| {
                Ok::<_, Infallible>(Rootset::with_capacity(0))
            })
            .unwrap()
            .install()
            .unwrap();
        commit
            .into_parts()
            .0
            .into_values()
            .next()
            .unwrap()
            .publish_into(&mut second_output);
    });
    second_destination.with_term_scope(|mut scope| {
        scope.with_term_ref(second_output, |_| ()).unwrap();
    });

    let foreign_vm = VmIdentityDomain::new();
    let foreign_runtime = VmIdentityRuntimeOwner::new(foreign_vm);
    let (_foreign_domain, foreign_lease) = foreign_runtime.claim_term_domain_owner().unwrap();
    let foreign_destination = ProcessHeap::new_in_term_domain(&foreign_lease).unwrap();
    let foreign_before = foreign_destination.observation();
    let source_role = cohort.roles().first().unwrap();
    let failure =
        match ActivatedModuleLiteralSelection::prepare_same_vm_process_module_literal_batch_import(
            vec![cohort.select_role(source_role).unwrap()],
            &foreign_lease,
        ) {
            Ok(_) => panic!("a foreign activated literal must not prepare"),
            Err(failure) => failure,
        };
    assert_eq!(
        failure,
        ModuleLiteralValueBatchPreparationRejection::SourceVmMismatch
    );
    assert_eq!(foreign_destination.observation(), foreign_before);
}

#[test]
fn activated_module_literal_batch_preserves_alias_locus_and_hamt_roles() {
    use core::convert::Infallible;

    let vm = VmIdentityDomain::new();
    let runtime = VmIdentityRuntimeOwner::new(vm.clone());
    let (_domain, lease) = runtime.claim_term_domain_owner().unwrap();
    let (_manifest_owner, manifest_domain) = ExternalManifestVmOwner::new(vm.clone()).unwrap();
    let (_fragment_owner, fragment_domain) = FragmentVmOwner::new(vm, manifest_domain).unwrap();
    let first_equal = EtfTerm::Tuple(vec![EtfTerm::SmallInteger(29)]);
    let second_equal = first_equal.clone();
    let hamt = EtfTerm::Map(
        (0_u8..33)
            .rev()
            .map(|key| {
                (
                    EtfTerm::SmallInteger(key),
                    EtfTerm::Tuple(vec![EtfTerm::SmallInteger(key + 1)]),
                )
            })
            .collect(),
    );
    let tuple_cohort = lease
        .activate_module_literal_image(
            &[
                ModuleLiteralInput::etf(&first_equal),
                ModuleLiteralInput::etf(&second_equal),
            ],
            activation(2),
            |atom| Ok::<_, Infallible>(atom_registry::intern_atom(&atom)),
        )
        .unwrap();
    let hamt_cohort = lease
        .activate_module_literal_image(&[ModuleLiteralInput::etf(&hamt)], activation(3), |atom| {
            Ok::<_, Infallible>(atom_registry::intern_atom(&atom))
        })
        .unwrap();
    let tuple_roles = tuple_cohort.roles();
    let hamt_roles = hamt_cohort.roles();
    let prepared =
        ActivatedModuleLiteralSelection::prepare_same_vm_process_module_literal_batch_import(
            vec![
                tuple_cohort.select_role(&tuple_roles[0]).unwrap(),
                tuple_cohort.select_role(&tuple_roles[0]).unwrap(),
                tuple_cohort.select_role(&tuple_roles[1]).unwrap(),
                hamt_cohort.select_role(&hamt_roles[0]).unwrap(),
            ],
            &lease,
        )
        .unwrap();

    let mut heap = ProcessHeap::new_in_term_domain(&lease).unwrap();
    let mut existing = heap.with_term_scope(|scope| [scope.nil(), scope.nil()]);
    heap.with_term_scope(|mut scope| {
        scope
            .prepare_fragment_root_install(&lease, |_admission| {
                Ok::<_, Infallible>(Rootset::with_capacity(0))
            })
            .unwrap()
            .install_prepared_fragment(sealed_two_root_fragment(&fragment_domain), &mut existing)
    })
    .unwrap();
    let stale_existing = existing;
    let policy_before = heap.observation();
    let commit = heap
        .with_term_scope(|mut scope| {
            scope
                .prepare_same_vm_module_literal_batch_install(&lease, prepared, |admission| {
                    let mut roots = Rootset::with_capacity(existing.len());
                    for root in &mut existing {
                        admission.admit(*root).unwrap();
                        roots.push(root);
                    }
                    Ok::<_, Infallible>(roots)
                })
                .unwrap()
                .install()
        })
        .unwrap();
    let (built, report, retirement_incident) = commit.into_parts();
    assert!(!retirement_incident);
    assert_eq!(built.len(), 4);
    assert_eq!(report.exported_roots, 3);
    assert_eq!(report.imported_young_binary_words, 0);
    assert_eq!(report.imported_young_binary_leases, 0);
    let policy_after = heap.observation();
    assert_eq!(policy_after.bin_vheap, policy_before.bin_vheap);
    assert_eq!(policy_after.bin_vheap_size, policy_before.bin_vheap_size);
    assert_eq!(policy_after.bin_old_vheap, policy_before.bin_old_vheap);
    assert_eq!(
        policy_after.bin_old_vheap_size,
        policy_before.bin_old_vheap_size
    );
    assert_eq!(
        policy_after.min_bin_vheap_size,
        policy_before.min_bin_vheap_size
    );

    let mut outputs = heap.with_term_scope(|scope| [scope.nil(); 4]);
    for (built, slot) in built.into_values().zip(outputs.iter_mut()) {
        built.publish_into(slot);
    }
    assert_eq!(outputs[0], outputs[1], "repeated roles preserve one alias");
    assert_ne!(
        outputs[0], outputs[2],
        "equal values at distinct image loci remain distinct"
    );
    heap.with_term_scope(|mut scope| {
        for stale in stale_existing {
            assert!(scope.with_term_ref(stale, |_| ()).is_err());
        }
        for rewritten in existing {
            scope.with_term_ref(rewritten, |_| ()).unwrap();
        }
        scope
            .with_term_ref_pair(outputs[0], outputs[2], |left, right| {
                assert_eq!(left.tuple_arity().unwrap(), Some(1));
                assert_eq!(right.tuple_arity().unwrap(), Some(1));
                left.with_tuple_element(0, |value| assert_eq!(value.as_small(), Some(29)))
                    .unwrap()
                    .unwrap();
                right
                    .with_tuple_element(0, |value| assert_eq!(value.as_small(), Some(29)))
                    .unwrap()
                    .unwrap();
            })
            .unwrap();
        scope.with_term_ref(outputs[3], |_| ()).unwrap();
    });
}

#[test]
fn activated_module_literal_batch_foreign_vm_rejects_before_inventory() {
    use core::convert::Infallible;

    let source_vm = VmIdentityDomain::new();
    let source_runtime = VmIdentityRuntimeOwner::new(source_vm.clone());
    let (_source_domain, source_lease) = source_runtime.claim_term_domain_owner().unwrap();
    let literal = EtfTerm::Tuple(vec![EtfTerm::SmallInteger(41)]);
    let source_cohort = source_lease
        .activate_module_literal_image(
            &[ModuleLiteralInput::etf(&literal)],
            activation(4),
            |atom| Ok::<_, Infallible>(atom_registry::intern_atom(&atom)),
        )
        .unwrap();
    let destination_vm = VmIdentityDomain::new();
    let destination_runtime = VmIdentityRuntimeOwner::new(destination_vm);
    let (_destination_domain, destination_lease) =
        destination_runtime.claim_term_domain_owner().unwrap();
    let destination = ProcessHeap::new_in_term_domain(&destination_lease).unwrap();
    let policy_before = destination.observation();
    let source_role = source_cohort.roles().first().unwrap();
    let failure =
        match ActivatedModuleLiteralSelection::prepare_same_vm_process_module_literal_batch_import(
            vec![source_cohort.select_role(source_role).unwrap()],
            &destination_lease,
        ) {
            Ok(_) => panic!("a foreign activated batch must not prepare"),
            Err(failure) => failure,
        };
    assert_eq!(
        failure,
        ModuleLiteralValueBatchPreparationRejection::SourceVmMismatch
    );
    assert_eq!(destination.observation(), policy_before);

    let mut source_heap = ProcessHeap::new_in_term_domain(&source_lease).unwrap();
    let surviving_source = prepare_literal_roles(&source_cohort, &[0], &source_lease);
    let committed = source_heap
        .with_term_scope(|mut scope| {
            scope
                .prepare_same_vm_module_literal_batch_install(
                    &source_lease,
                    surviving_source,
                    |_admission| Ok::<_, Infallible>(Rootset::with_capacity(0)),
                )
                .unwrap()
                .install()
        })
        .unwrap();
    let (built, _, _) = committed.into_parts();
    let mut output = source_heap.with_term_scope(|scope| scope.nil());
    built
        .into_values()
        .next()
        .unwrap()
        .publish_into(&mut output);
    source_heap.with_term_scope(|mut scope| {
        scope
            .with_term_ref(output, |term| {
                assert_eq!(term.tuple_arity().unwrap(), Some(1));
            })
            .unwrap();
    });
}

#[test]
fn same_vm_owned_term_cohort_installs_aliases_and_immediates_atomically() {
    use core::convert::Infallible;

    let vm = VmIdentityDomain::new();
    let runtime = VmIdentityRuntimeOwner::new(vm.clone());
    let (_domain, lease) = runtime.claim_term_domain_owner().unwrap();
    let (_manifest_owner, manifest_domain) = ExternalManifestVmOwner::new(vm.clone()).unwrap();
    let (_fragment_owner, fragment_domain) = FragmentVmOwner::new(vm, manifest_domain).unwrap();

    let mut owned = sealed_two_root_fragment(&fragment_domain)
        .into_owned_roots()
        .unwrap()
        .into_terms();
    let tuple = owned.next().unwrap();
    let cons = owned.next().unwrap();
    assert!(owned.next().is_none());
    let ok = AtomIndex::pack("ok".parse().unwrap(), 117, 9);

    let mut heap = ProcessHeap::new_in_term_domain(&lease).unwrap();
    let mut existing = heap.with_term_scope(|scope| [scope.nil(), scope.nil()]);
    heap.with_term_scope(|mut scope| {
        scope
            .prepare_fragment_root_install(&lease, |_admission| {
                Ok::<_, Infallible>(Rootset::with_capacity(0))
            })
            .unwrap()
            .install_prepared_fragment(sealed_two_root_fragment(&fragment_domain), &mut existing)
    })
    .unwrap();
    let original_existing = existing; // Fitting imports retain these canonical roots.
    let policy_before = heap.observation();
    let mut outputs =
        heap.with_term_scope(|scope| [scope.nil(), scope.nil(), scope.nil(), scope.nil()]);
    let mut resolver_calls = 0_usize;
    let commit = heap
        .with_term_scope(|mut scope| {
            scope
                .prepare_same_vm_owned_term_cohort_install(
                    &lease,
                    OwnedTermCohort::new(vec![
                        tuple,
                        cons,
                        OwnedTerm::portable_atom(ok.atom().clone()),
                        OwnedTerm::portable_nil(),
                    ])
                    .unwrap(),
                    |atom| {
                        resolver_calls += 1;
                        assert_eq!(&atom, ok.atom());
                        Ok::<_, Infallible>(ok.clone())
                    },
                    &mut outputs,
                    |admission| {
                        let mut roots = Rootset::with_capacity(existing.len());
                        for root in &mut existing {
                            admission.admit(*root).unwrap();
                            roots.push(root);
                        }
                        Ok::<_, Infallible>(roots)
                    },
                )
                .unwrap()
                .install()
        })
        .unwrap();

    assert_eq!(resolver_calls, 1);
    assert_eq!(commit.report.exported_roots, 2);
    let policy_after = heap.observation();
    assert_eq!(policy_after.young_len, policy_before.young_len + 4);
    assert_eq!(policy_after.bin_vheap, policy_before.bin_vheap);
    assert_eq!(policy_after.bin_old_vheap, policy_before.bin_old_vheap);
    assert_eq!(policy_after.bin_vheap_size, policy_before.bin_vheap_size);
    assert_eq!(
        policy_after.bin_old_vheap_size,
        policy_before.bin_old_vheap_size
    );
    assert_eq!(
        policy_after.min_bin_vheap_size,
        policy_before.min_bin_vheap_size
    );
    heap.with_term_scope(|mut scope| {
        assert_eq!(
            existing, original_existing,
            "a fitting import preserves its original owner"
        );
        for original_root in original_existing {
            assert!(scope.with_term_ref(original_root, |_| ()).is_ok());
        }
        scope
            .with_term_ref_pair(outputs[0], outputs[1], |tuple, cons| {
                assert_eq!(tuple.tuple_arity().unwrap(), Some(1));
                tuple
                    .with_tuple_element(0, |child| {
                        child
                            .with_cons(|head, tail| {
                                assert_eq!(head.as_small(), Some(29));
                                assert!(tail.is_nil());
                            })
                            .unwrap()
                            .expect("the tuple child remains the shared cons");
                    })
                    .unwrap()
                    .unwrap();
                cons.with_cons(|head, tail| {
                    assert_eq!(head.as_small(), Some(29));
                    assert!(tail.is_nil());
                })
                .unwrap()
                .expect("the separately exported alias remains a cons");
            })
            .unwrap();
        scope
            .with_term_ref_pair(outputs[2], outputs[3], |atom, nil| {
                assert_eq!(atom.atom_registry_index(), Some(ok.index()));
                assert!(nil.is_nil());
            })
            .unwrap();
    });

    let first_backing = sealed_two_root_fragment(&fragment_domain)
        .into_owned_roots()
        .unwrap()
        .into_terms()
        .next()
        .unwrap();
    let second_backing = sealed_two_root_fragment(&fragment_domain)
        .into_owned_roots()
        .unwrap()
        .into_terms()
        .next()
        .unwrap();
    assert!(matches!(
        OwnedTermCohort::new(vec![first_backing, second_backing]),
        Err(OwnedTermCohortRejection::MultipleFragmentBackings)
    ));

    let foreign_vm = VmIdentityDomain::new();
    let foreign_runtime = VmIdentityRuntimeOwner::new(foreign_vm.clone());
    let (_foreign_term_owner, foreign_lease) = foreign_runtime.claim_term_domain_owner().unwrap();
    let (_foreign_manifest_owner, foreign_manifest_domain) =
        ExternalManifestVmOwner::new(foreign_vm.clone()).unwrap();
    let (_foreign_fragment_owner, foreign_fragment_domain) =
        FragmentVmOwner::new(foreign_vm, foreign_manifest_domain).unwrap();
    let mut foreign_terms = sealed_two_root_fragment(&foreign_fragment_domain)
        .into_owned_roots()
        .unwrap()
        .into_terms();
    let foreign_first = foreign_terms.next().unwrap();
    let foreign_survivor = foreign_first.clone();
    let foreign_cohort =
        OwnedTermCohort::new(vec![foreign_first, foreign_terms.next().unwrap()]).unwrap();
    assert!(foreign_terms.next().is_none());
    let foreign_lifecycle_before = foreign_fragment_domain.lifecycle_snapshot();
    let existing_before_foreign = existing;
    let outputs_before_foreign = outputs;
    let policy_before_foreign = heap.observation();
    let mut rejected_outputs = heap.with_term_scope(|scope| [scope.nil(), scope.nil()]);
    let rejected_outputs_before = rejected_outputs;
    let failure = heap
        .with_term_scope(|mut scope| {
            scope
                .prepare_same_vm_owned_term_cohort_install(
                    &lease,
                    foreign_cohort,
                    |_| -> Result<AtomIndex, Infallible> {
                        unreachable!("compound values do not resolve atoms")
                    },
                    &mut rejected_outputs,
                    |admission| {
                        let mut roots = Rootset::with_capacity(existing.len() + outputs.len());
                        for root in existing.iter_mut().chain(outputs.iter_mut()) {
                            admission.admit(*root).unwrap();
                            roots.push(root);
                        }
                        Ok::<_, Infallible>(roots)
                    },
                )
                .unwrap()
                .install()
        })
        .unwrap_err();
    assert_eq!(
        failure.rejection,
        RegionSetFragmentInstallRejection::SourceVmMismatch
    );
    assert_eq!(existing, existing_before_foreign);
    assert_eq!(outputs, outputs_before_foreign);
    assert_eq!(rejected_outputs, rejected_outputs_before);
    assert_eq!(heap.observation(), policy_before_foreign);
    let foreign_lifecycle_rejected = foreign_fragment_domain.lifecycle_snapshot();
    assert_eq!(
        foreign_lifecycle_rejected.admission_attempts,
        foreign_lifecycle_before.admission_attempts + 1
    );
    assert_eq!(
        foreign_lifecycle_rejected.admitted_candidates,
        foreign_lifecycle_before.admitted_candidates
    );
    assert_eq!(
        foreign_lifecycle_rejected.live_registrations,
        foreign_lifecycle_before.live_registrations
    );
    assert_eq!(
        foreign_lifecycle_rejected.retirements,
        foreign_lifecycle_before.retirements
    );

    let mut foreign_destination = ProcessHeap::new_in_term_domain(&foreign_lease).unwrap();
    let mut foreign_output = foreign_destination.with_term_scope(|scope| scope.nil());
    foreign_destination
        .with_term_scope(|mut scope| {
            scope
                .prepare_same_vm_owned_term_install(
                    &foreign_lease,
                    foreign_survivor,
                    |_| -> Result<AtomIndex, Infallible> {
                        unreachable!("compound values do not resolve atoms")
                    },
                    |_admission| Ok::<_, Infallible>(Rootset::with_capacity(0)),
                )
                .unwrap()
                .install(&mut foreign_output)
        })
        .unwrap();
    foreign_destination.with_term_scope(|mut scope| {
        scope
            .with_term_ref(foreign_output, |tuple| {
                assert_eq!(tuple.tuple_arity().unwrap(), Some(1));
            })
            .unwrap();
    });
    let foreign_lifecycle_after = foreign_fragment_domain.lifecycle_snapshot();
    assert_eq!(
        foreign_lifecycle_after.live_registrations + 1,
        foreign_lifecycle_before.live_registrations
    );
    assert_eq!(
        foreign_lifecycle_after.retirements,
        foreign_lifecycle_before.retirements + 1
    );
}

#[test]
fn same_vm_owned_term_import_batch_commits_distinct_sources_once() {
    use core::convert::Infallible;

    let vm = VmIdentityDomain::new();
    let runtime = VmIdentityRuntimeOwner::new(vm.clone());
    let (_domain, lease) = runtime.claim_term_domain_owner().unwrap();
    let (_manifest_owner, manifest_domain) = ExternalManifestVmOwner::new(vm.clone()).unwrap();
    let (_fragment_owner, fragment_domain) =
        FragmentVmOwner::new(vm.clone(), manifest_domain).unwrap();

    let mut first_roots = sealed_two_root_fragment(&fragment_domain)
        .into_owned_roots()
        .unwrap()
        .into_terms();
    let first_tuple = first_roots.next().unwrap();
    let first_cons = first_roots.next().unwrap();
    assert!(first_roots.next().is_none());
    let first_alias = first_tuple.clone();
    let first_survivor = first_tuple.clone();

    let mut second_roots = sealed_two_root_fragment(&fragment_domain)
        .into_owned_roots()
        .unwrap()
        .into_terms();
    let second_tuple = second_roots.next().unwrap();
    let second_cons = second_roots.next().unwrap();
    assert!(second_roots.next().is_none());
    let destination_atom = AtomIndex::pack("batch_atom".parse().unwrap(), 233, 4);

    let mut heap = ProcessHeap::new_in_term_domain(&lease).unwrap();
    let mut existing = heap.with_term_scope(|scope| [scope.nil(), scope.nil()]);
    heap.with_term_scope(|mut scope| {
        scope
            .prepare_fragment_root_install(&lease, |_admission| {
                Ok::<_, Infallible>(Rootset::with_capacity(0))
            })
            .unwrap()
            .install_prepared_fragment(sealed_two_root_fragment(&fragment_domain), &mut existing)
    })
    .unwrap();
    let original_existing = existing; // Fitting imports retain these canonical roots.
    let policy_before = heap.observation();
    let mut outputs = heap.with_term_scope(|scope| {
        [
            scope.nil(),
            scope.nil(),
            scope.nil(),
            scope.nil(),
            scope.nil(),
        ]
    });
    let mut guarded_batch = Some(vec![
        first_tuple,
        first_alias,
        second_tuple,
        OwnedTerm::portable_atom(destination_atom.atom().clone()),
        OwnedTerm::portable_nil(),
    ]);
    let original_batch_allocation = guarded_batch.as_ref().unwrap().as_ptr();
    let mut resolver_calls = 0_usize;
    let commit = heap
        .with_term_scope(|mut scope| {
            scope
                .prepare_guarded_owned_term_import_batch_install(
                    &lease,
                    &mut guarded_batch,
                    |atom| {
                        resolver_calls += 1;
                        assert_eq!(&atom, destination_atom.atom());
                        Ok::<_, Infallible>(destination_atom.clone())
                    },
                    &mut outputs,
                    |admission| {
                        let mut roots = Rootset::with_capacity(existing.len());
                        for root in &mut existing {
                            admission.admit(*root).unwrap();
                            roots.push(root);
                        }
                        Ok::<_, Infallible>(roots)
                    },
                )
                .unwrap()
                .install_import_batch()
        })
        .unwrap();

    {
        let retained_batch = guarded_batch
            .as_ref()
            .expect("the borrowed producer batch remains through publication");
        assert_eq!(retained_batch.len(), 5);
        assert_eq!(retained_batch.as_ptr(), original_batch_allocation);
    }
    let originals = guarded_batch
        .take()
        .expect("the caller retires producer terms after successful publication");
    assert_eq!(originals.as_ptr(), original_batch_allocation);
    drop(originals);
    assert_eq!(resolver_calls, 1);
    assert_eq!(commit.report.exported_roots, 3);
    assert_eq!(commit.report.imported_young_binary_words, 0);
    assert_eq!(
        commit.report.replacement_old_binary_words,
        policy_before.bin_old_vheap
    );
    assert_eq!(outputs[0], outputs[1]);
    assert_ne!(outputs[0], outputs[2]);
    let policy_after = heap.observation();
    assert_eq!(policy_after.bin_vheap, policy_before.bin_vheap);
    assert_eq!(policy_after.bin_old_vheap, policy_before.bin_old_vheap);
    assert_eq!(policy_after.bin_vheap_size, policy_before.bin_vheap_size);
    assert_eq!(
        policy_after.bin_old_vheap_size,
        policy_before.bin_old_vheap_size
    );
    assert_eq!(
        policy_after.min_bin_vheap_size,
        policy_before.min_bin_vheap_size
    );
    heap.with_term_scope(|mut scope| {
        assert_eq!(
            existing, original_existing,
            "a fitting import preserves its original owner"
        );
        for original_root in original_existing {
            assert!(scope.with_term_ref(original_root, |_| ()).is_ok());
        }
        for rewritten in existing {
            scope.with_term_ref(rewritten, |_| ()).unwrap();
        }
        scope
            .with_term_ref_pair(outputs[0], outputs[2], |first, second| {
                for tuple in [first, second] {
                    assert_eq!(tuple.tuple_arity().unwrap(), Some(1));
                    tuple
                        .with_tuple_element(0, |child| {
                            child
                                .with_cons(|head, tail| {
                                    assert_eq!(head.as_small(), Some(29));
                                    assert!(tail.is_nil());
                                })
                                .unwrap()
                                .expect("the imported tuple retains its cons child");
                        })
                        .unwrap()
                        .unwrap();
                }
            })
            .unwrap();
        scope
            .with_term_ref_pair(outputs[3], outputs[4], |atom, nil| {
                assert_eq!(atom.atom_registry_index(), Some(destination_atom.index()));
                assert!(nil.is_nil());
            })
            .unwrap();
    });
    drop((first_cons, second_cons));

    let mut survivor_heap = ProcessHeap::new_in_term_domain(&lease).unwrap();
    let mut survivor_slot = survivor_heap.with_term_scope(|scope| scope.nil());
    survivor_heap
        .with_term_scope(|mut scope| {
            scope
                .prepare_same_vm_owned_term_install(
                    &lease,
                    first_survivor,
                    |_| -> Result<AtomIndex, Infallible> {
                        unreachable!("a shared Fragment root does not resolve an atom")
                    },
                    |_admission| Ok::<_, Infallible>(Rootset::with_capacity(0)),
                )
                .unwrap()
                .install(&mut survivor_slot)
        })
        .unwrap();
    survivor_heap.with_term_scope(|mut scope| {
        scope
            .with_term_ref(survivor_slot, |tuple| {
                assert_eq!(tuple.tuple_arity().unwrap(), Some(1));
            })
            .unwrap();
    });

    let outputs_before_failure = outputs;
    let existing_before_failure = existing;
    let policy_before_failure = heap.observation();
    let mut inventory_ran = false;
    let resolution_failure = heap.with_term_scope(|mut scope| {
        match scope.prepare_same_vm_owned_term_import_batch_install(
            &lease,
            vec![OwnedTerm::portable_atom(destination_atom.atom().clone())],
            |_| Err::<AtomIndex, _>("resolver refused"),
            &mut outputs[..1],
            |_admission| {
                inventory_ran = true;
                Ok::<_, Infallible>(Rootset::with_capacity(0))
            },
        ) {
            Ok(_) => panic!("a failed atom resolver must not prepare an installer"),
            Err(failure) => failure,
        }
    });
    assert!(matches!(
        resolution_failure,
        dreamvm_gc::ProcessRegionOwnedTermImportBatchInstallPreparationFailure::OwnedTerm(
            OwnedTermImportBatchPreparationRejection::AtomResolution("resolver refused")
        )
    ));
    assert!(!inventory_ran);
    assert_eq!(outputs, outputs_before_failure);
    assert_eq!(existing, existing_before_failure);
    assert_eq!(heap.observation(), policy_before_failure);

    let foreign_vm = VmIdentityDomain::new();
    let foreign_runtime = VmIdentityRuntimeOwner::new(foreign_vm.clone());
    let (_foreign_term_owner, foreign_lease) = foreign_runtime.claim_term_domain_owner().unwrap();
    let (_foreign_manifest_owner, foreign_manifest_domain) =
        ExternalManifestVmOwner::new(foreign_vm.clone()).unwrap();
    let (_foreign_fragment_owner, foreign_fragment_domain) =
        FragmentVmOwner::new(foreign_vm, foreign_manifest_domain).unwrap();
    let foreign = sealed_two_root_fragment(&foreign_fragment_domain)
        .into_owned_roots()
        .unwrap()
        .into_terms()
        .next()
        .unwrap();
    let foreign_survivor = foreign.clone();
    let mut rejected_output = outputs[0];
    let rejected_output_before = rejected_output;
    let foreign_failure = heap
        .with_term_scope(|mut scope| {
            scope
                .prepare_same_vm_owned_term_import_batch_install(
                    &lease,
                    vec![foreign],
                    |_| -> Result<AtomIndex, Infallible> {
                        unreachable!("a shared Fragment root does not resolve an atom")
                    },
                    core::slice::from_mut(&mut rejected_output),
                    |admission| {
                        let mut roots = Rootset::with_capacity(existing.len() + outputs.len());
                        for root in existing.iter_mut().chain(outputs.iter_mut()) {
                            admission.admit(*root).unwrap();
                            roots.push(root);
                        }
                        Ok::<_, Infallible>(roots)
                    },
                )
                .unwrap()
                .install_import_batch()
        })
        .unwrap_err();
    assert_eq!(
        foreign_failure.rejection,
        RegionSetFragmentInstallRejection::SourceVmMismatch
    );
    assert_eq!(rejected_output, rejected_output_before);
    assert_eq!(outputs, outputs_before_failure);
    assert_eq!(existing, existing_before_failure);
    assert_eq!(heap.observation(), policy_before_failure);

    let mut foreign_heap = ProcessHeap::new_in_term_domain(&foreign_lease).unwrap();
    let mut foreign_slot = foreign_heap.with_term_scope(|scope| scope.nil());
    foreign_heap
        .with_term_scope(|mut scope| {
            scope
                .prepare_same_vm_owned_term_install(
                    &foreign_lease,
                    foreign_survivor,
                    |_| -> Result<AtomIndex, Infallible> {
                        unreachable!("a shared Fragment root does not resolve an atom")
                    },
                    |_admission| Ok::<_, Infallible>(Rootset::with_capacity(0)),
                )
                .unwrap()
                .install(&mut foreign_slot)
        })
        .unwrap();
}

#[test]
fn detached_selected_fragment_root_installs_only_the_reply_body() {
    let vm = VmIdentityDomain::new();
    let runtime = VmIdentityRuntimeOwner::new(vm.clone());
    let (_domain, lease) = runtime.claim_term_domain_owner().unwrap();
    let (_manifest_owner, manifest_domain) = ExternalManifestVmOwner::new(vm.clone()).unwrap();
    let (_fragment_owner, fragment_domain) = FragmentVmOwner::new(vm, manifest_domain).unwrap();
    let io_reply = atom_registry::intern("io_reply");

    let detach_source = || {
        let mut source = ProcessHeap::new_in_term_domain(&lease).unwrap();
        let mut roots = source.with_term_scope(|scope| [scope.nil(), scope.nil()]);
        source
            .with_term_scope(|mut scope| {
                let installer = scope
                    .prepare_fragment_root_install(&lease, |_admission| {
                        Ok::<_, core::convert::Infallible>(Rootset::with_capacity(0))
                    })
                    .unwrap();
                installer.install_prepared_fragment(
                    sealed_io_reply_fragment(&fragment_domain, &io_reply),
                    &mut roots,
                )
            })
            .unwrap();
        let batch = with_detach_scope(&mut source, |mut scope, retirement| {
            scope.detach_message_root_batch(
                &lease,
                roots[0],
                Some(roots[1]),
                &io_reply,
                retirement,
            )
        })
            .result
            .unwrap();
        batch
            .io_reply_as()
            .expect("the exact local io reply is classified")
            .with_erly_parts(|_, _, ids| assert_eq!(ids, &[11, 13, 17]));
        source
            .collect_with_region_root_inventory(
                &lease,
                RegionSetCollectionKind::Full,
                |admission| {
                    let mut inventory = Rootset::with_capacity(roots.len());
                    for root in &mut roots {
                        admission.admit(*root).unwrap();
                        inventory.push(root);
                    }
                    Ok::<_, core::convert::Infallible>((
                        inventory,
                        ProcessRegionPostCollection::none(),
                    ))
                },
            )
            .unwrap();
        drop(source);
        batch
    };

    let (_, detached, shape, detach_report) = detach_source().into_selected_reply().unwrap();
    assert_eq!(shape, dreamvm_gc::ProcessDetachedIoReplyShape::Other);
    assert_eq!(detach_report.unwrap().copied_objects, 3);
    let mut destination = ProcessHeap::new_in_term_domain(&lease).unwrap();
    let mut existing = destination.with_term_scope(|scope| [scope.nil(), scope.nil()]);
    destination
        .with_term_scope(|mut scope| {
            let installer = scope
                .prepare_fragment_root_install(&lease, |_admission| {
                    Ok::<_, core::convert::Infallible>(Rootset::with_capacity(0))
                })
                .unwrap();
            installer.install_prepared_fragment(
                sealed_two_root_fragment(&fragment_domain),
                &mut existing,
            )
        })
        .unwrap();
    let original_existing = existing; // Fitting imports retain these canonical roots.
    let mut installed = destination.with_term_scope(|scope| scope.nil());
    destination
        .with_term_scope(|mut scope| {
            let installer = scope
                .prepare_fragment_root_install(&lease, |admission| {
                    let mut roots = Rootset::with_capacity(existing.len());
                    for root in &mut existing {
                        admission.admit(*root).unwrap();
                        roots.push(root);
                    }
                    Ok::<_, core::convert::Infallible>(roots)
                })
                .unwrap();
            installer.install_prepared_detached_term(detached, &mut installed)
        })
        .unwrap();
    assert_eq!(
        existing, original_existing,
        "a fitting import preserves its original owner"
    );
    destination.with_term_scope(|mut scope| {
        for original_root in original_existing {
            assert!(scope.with_term_ref(original_root, |_| ()).is_ok());
        }
        scope
            .with_term_ref_pair(existing[0], existing[1], |tuple, cons| {
                assert_eq!(tuple.tuple_arity().unwrap(), Some(1));
                cons.with_cons(|head, tail| {
                    assert_eq!(head.as_small(), Some(29));
                    assert!(tail.is_nil());
                })
                .unwrap()
                .expect("the rewritten second root remains a cons");
            })
            .unwrap();
        scope
            .with_term_ref(installed, |reply| {
                reply
                    .with_cons(|head, tail| {
                        assert_eq!(head.as_small(), Some(29));
                        assert!(tail.is_nil());
                    })
                    .unwrap()
                    .expect("the selected reply body remains a cons");
            })
            .unwrap();
    });

    let mailbox = detach_source().into_mailbox();
    let mut payload = destination.with_term_scope(|scope| scope.nil());
    let mut label = destination.with_term_scope(|scope| scope.nil());
    let original_before_mailbox = existing;
    destination
        .with_term_scope(|mut scope| {
            let installer = scope
                .prepare_fragment_root_install(&lease, |admission| {
                    let mut roots = Rootset::with_capacity(existing.len() + 1);
                    for root in &mut existing {
                        admission.admit(*root).unwrap();
                        roots.push(root);
                    }
                    admission.admit(installed).unwrap();
                    roots.push(&mut installed);
                    Ok::<_, core::convert::Infallible>(roots)
                })
                .unwrap();
            installer.install_prepared_mailbox_cohort(mailbox, &mut payload, Some(&mut label))
        })
        .unwrap();
    destination.with_term_scope(|mut scope| {
        // A fitting Ref import retains the owner; an actual miss replaces it.
        // Each original root remains valid exactly when it was not rewritten.
        for (original_root, current_root) in original_before_mailbox.into_iter().zip(existing) {
            assert_eq!(
                scope.with_term_ref(original_root, |_| ()).is_ok(),
                original_root == current_root
            );
            scope.with_term_ref(current_root, |_| ()).unwrap();
        }
        scope
            .with_term_ref_pair(existing[0], existing[1], |tuple, cons| {
                assert_eq!(tuple.tuple_arity().unwrap(), Some(1));
                cons.with_cons(|head, tail| {
                    assert_eq!(head.as_small(), Some(29));
                    assert!(tail.is_nil());
                })
                .unwrap()
                .expect("the second destination root is rewritten");
            })
            .unwrap();
        scope
            .with_term_ref_pair(payload, label, |message, label| {
                assert_eq!(message.tuple_arity().unwrap(), Some(3));
                message
                    .with_tuple_element(0, |tag| {
                        assert_eq!(tag.atom_registry_index(), Some(io_reply.index()));
                    })
                    .unwrap()
                    .unwrap();
                message
                    .with_tuple_element(1, |reply_as| {
                        reply_as
                            .with_ordinary_ref(|reference| {
                                reference.with_erly_parts(|_, _, ids| {
                                    assert_eq!(ids, &[11, 13, 17]);
                                });
                            })
                            .unwrap()
                            .expect("ReplyAs remains an ordinary Ref");
                    })
                    .unwrap()
                    .unwrap();
                message
                    .with_tuple_element(2, |body| {
                        body.with_cons(|head, tail| {
                            assert_eq!(head.as_small(), Some(29));
                            assert!(tail.is_nil());
                        })
                        .unwrap()
                        .expect("reply body remains a cons");
                    })
                    .unwrap()
                    .unwrap();
                label
                    .with_cons(|head, tail| {
                        assert_eq!(head.as_small(), Some(29));
                        assert!(tail.is_nil());
                    })
                    .unwrap()
                    .expect("live label remains the shared cons");
            })
            .unwrap();
    });
}

#[test]
fn detached_mailbox_cohort_installs_inline_and_mixed_roles_atomically() {
    let vm = VmIdentityDomain::new();
    let runtime = VmIdentityRuntimeOwner::new(vm.clone());
    let (_domain, lease) = runtime.claim_term_domain_owner().unwrap();
    let (_manifest_owner, manifest_domain) = ExternalManifestVmOwner::new(vm.clone()).unwrap();
    let (_fragment_owner, fragment_domain) = FragmentVmOwner::new(vm, manifest_domain).unwrap();
    let io_reply = atom_registry::intern("io_reply");
    let label_atom = atom_registry::intern("mailbox_role_label");

    let mut all_inline_source = ProcessHeap::new_in_term_domain(&lease).unwrap();
    let (inline_payload, inline_label) = all_inline_source
        .with_term_scope(|scope| (scope.small(41).unwrap(), scope.atom(&label_atom).unwrap()));
    let lifecycle_before_inline = fragment_domain.lifecycle_snapshot();
    let all_inline = with_detach_scope(&mut all_inline_source, |mut scope, retirement| {
        scope.detach_message_root_batch(
            &lease,
            inline_payload,
            Some(inline_label),
            &io_reply,
            retirement,
        )
    })
        .result
        .unwrap()
        .into_mailbox();
    assert_eq!(
        fragment_domain.lifecycle_snapshot(),
        lifecycle_before_inline
    );
    drop(all_inline_source);

    let mut all_inline_destination = ProcessHeap::new_in_term_domain(&lease).unwrap();
    let policy_before_inline = all_inline_destination.observation();
    let mut installed_payload = all_inline_destination.with_term_scope(|scope| scope.nil());
    let mut installed_label = all_inline_destination.with_term_scope(|scope| scope.nil());
    let inline_commit = all_inline_destination
        .with_term_scope(|mut scope| {
            let installer = scope
                .prepare_fragment_root_install(&lease, |_admission| {
                    Ok::<_, core::convert::Infallible>(Rootset::with_capacity(0))
                })
                .unwrap();
            installer.install_prepared_mailbox_cohort(
                all_inline,
                &mut installed_payload,
                Some(&mut installed_label),
            )
        })
        .unwrap();
    assert_eq!(inline_commit.report.exported_roots, 0);
    assert_eq!(all_inline_destination.observation(), policy_before_inline);
    all_inline_destination.with_term_scope(|mut scope| {
        scope
            .with_term_ref_pair(installed_payload, installed_label, |payload, label| {
                assert_eq!(payload.as_small(), Some(41));
                assert_eq!(label.atom_registry_index(), Some(label_atom.index()));
            })
            .unwrap();
    });

    let detach_mixed = |compound_payload: bool| {
        let mut source = ProcessHeap::new_in_term_domain(&lease).unwrap();
        let mut roots = source.with_term_scope(|scope| [scope.nil(), scope.nil()]);
        source
            .with_term_scope(|mut scope| {
                let installer = scope
                    .prepare_fragment_root_install(&lease, |_admission| {
                        Ok::<_, core::convert::Infallible>(Rootset::with_capacity(0))
                    })
                    .unwrap();
                installer.install_prepared_fragment(
                    sealed_two_root_fragment(&fragment_domain),
                    &mut roots,
                )
            })
            .unwrap();
        let inline = source.with_term_scope(|scope| scope.small(73).unwrap());
        let batch = with_detach_scope(&mut source, |mut scope, retirement| {
                let (payload, label) = if compound_payload {
                    (roots[0], inline)
                } else {
                    (inline, roots[1])
                };
                scope.detach_message_root_batch(
                    &lease,
                    payload,
                    Some(label),
                    &io_reply,
                    retirement,
                )
            })
            .result
            .unwrap();
        source
            .collect_with_region_root_inventory(
                &lease,
                RegionSetCollectionKind::Full,
                |admission| {
                    let mut inventory = Rootset::with_capacity(roots.len());
                    for root in &mut roots {
                        admission.admit(*root).unwrap();
                        inventory.push(root);
                    }
                    Ok::<_, core::convert::Infallible>((
                        inventory,
                        ProcessRegionPostCollection::none(),
                    ))
                },
            )
            .unwrap();
        drop(source);
        batch.into_mailbox()
    };

    for compound_payload in [true, false] {
        let cohort = detach_mixed(compound_payload);
        let mut destination = ProcessHeap::new_in_term_domain(&lease).unwrap();
        let mut existing = destination.with_term_scope(|scope| [scope.nil(), scope.nil()]);
        destination
            .with_term_scope(|mut scope| {
                let installer = scope
                    .prepare_fragment_root_install(&lease, |_admission| {
                        Ok::<_, core::convert::Infallible>(Rootset::with_capacity(0))
                    })
                    .unwrap();
                installer.install_prepared_fragment(
                    sealed_two_root_fragment(&fragment_domain),
                    &mut existing,
                )
            })
            .unwrap();
        let original_existing = existing;
        let mut payload = destination.with_term_scope(|scope| scope.nil());
        let mut label = destination.with_term_scope(|scope| scope.nil());
        let commit = destination
            .with_term_scope(|mut scope| {
                let installer = scope
                    .prepare_fragment_root_install(&lease, |admission| {
                        let mut roots = Rootset::with_capacity(existing.len());
                        for root in &mut existing {
                            admission.admit(*root).unwrap();
                            roots.push(root);
                        }
                        Ok::<_, core::convert::Infallible>(roots)
                    })
                    .unwrap();
                installer.install_prepared_mailbox_cohort(cohort, &mut payload, Some(&mut label))
            })
            .unwrap();
        assert_eq!(commit.report.exported_roots, 1);
        assert_eq!(
            existing, original_existing,
            "a fitting import preserves its original owner"
        );
        destination.with_term_scope(|mut scope| {
            for original_root in original_existing {
                assert!(scope.with_term_ref(original_root, |_| ()).is_ok());
            }
            scope
                .with_term_ref_pair(payload, label, |payload, label| {
                    let (compound, inline) = if compound_payload {
                        (payload, label)
                    } else {
                        (label, payload)
                    };
                    assert_eq!(inline.as_small(), Some(73));
                    if compound_payload {
                        assert_eq!(compound.tuple_arity().unwrap(), Some(1));
                    } else {
                        compound
                            .with_cons(|head, tail| {
                                assert_eq!(head.as_small(), Some(29));
                                assert!(tail.is_nil());
                            })
                            .unwrap()
                            .expect("the compound live label remains a cons");
                    }
                })
                .unwrap();
        });
    }
}

#[test]
fn detached_io_reply_inline_atom_preserves_exact_registry_identity() {
    let vm = VmIdentityDomain::new();
    let runtime = VmIdentityRuntimeOwner::new(vm.clone());
    let (_domain, lease) = runtime.claim_term_domain_owner().unwrap();
    let (_manifest_owner, manifest_domain) = ExternalManifestVmOwner::new(vm.clone()).unwrap();
    let (_fragment_owner, fragment_domain) = FragmentVmOwner::new(vm, manifest_domain).unwrap();
    let io_reply = atom_registry::intern("io_reply");
    let ok = atom_registry::intern("ok");

    let mut source = ProcessHeap::new_in_term_domain(&lease).unwrap();
    let mut payload = source.with_term_scope(|scope| scope.nil());
    source
        .with_term_scope(|mut scope| {
            let installer = scope
                .prepare_fragment_root_install(&lease, |_admission| {
                    Ok::<_, core::convert::Infallible>(Rootset::with_capacity(0))
                })
                .unwrap();
            installer.install_prepared_fragment(
                sealed_inline_io_reply_fragment(&fragment_domain, &io_reply, &ok),
                core::slice::from_mut(&mut payload),
            )
        })
        .unwrap();
    let detached = with_detach_scope(&mut source, |mut scope, retirement| {
        scope.detach_message_root_batch(&lease, payload, None, &io_reply, retirement)
    })
        .result
        .unwrap();
    detached
        .io_reply_as()
        .expect("the same-VM Internal ReplyAs is classified")
        .with_erly_parts(|_, _, ids| assert_eq!(ids, &[19, 23, 29]));
    source
        .collect_with_region_root_inventory(&lease, RegionSetCollectionKind::Full, |admission| {
            let mut inventory = Rootset::with_capacity(1);
            admission.admit(payload).unwrap();
            inventory.push(&mut payload);
            Ok::<_, core::convert::Infallible>((inventory, ProcessRegionPostCollection::none()))
        })
        .unwrap();
    drop(source);
    let (_, detached_reply, shape, report) = detached.into_selected_reply().unwrap();
    assert_eq!(shape, dreamvm_gc::ProcessDetachedIoReplyShape::Other);
    assert_eq!(report.unwrap().copied_objects, 2);

    let mut destination = ProcessHeap::new_in_term_domain(&lease).unwrap();
    let policy_before = destination.observation();
    let mut installed = destination.with_term_scope(|scope| scope.nil());
    let commit = destination
        .with_term_scope(|mut scope| {
            let installer = scope
                .prepare_fragment_root_install(&lease, |_admission| {
                    Ok::<_, core::convert::Infallible>(Rootset::with_capacity(0))
                })
                .unwrap();
            installer.install_prepared_detached_term(detached_reply, &mut installed)
        })
        .unwrap();
    assert_eq!(commit.report.exported_roots, 1);
    assert_eq!(destination.observation(), policy_before);
    destination.with_term_scope(|mut scope| {
        scope
            .with_term_ref(installed, |reply| {
                assert_eq!(reply.atom_registry_index(), Some(ok.index()));
                assert_eq!(
                    atom_registry::resolve(reply.atom_registry_index().unwrap())
                        .unwrap()
                        .atom_index(),
                    &ok
                );
            })
            .unwrap();
    });
}
