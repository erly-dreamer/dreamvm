//! Imported term build tests.

use super::*;
use crate::vm_identity::LocalIdentityMaterialization;
use core::convert::Infallible;

pub(super) fn checked_map_root_kind(
    owner: &RegionSetOwner,
    root: ExecutionWord,
) -> DirectMapAllocationKind {
    let source = LiveB5Source::open(owner).unwrap();
    let location = RelocationWordLocation::Root(0);
    match root.decode().unwrap() {
        DecodedExecutionWord::Direct(reference) => {
            let (space, index, _) = source.direct_coordinate(reference, location).unwrap();
            super::map_allocation::DirectMapAllocationView::at(&source, space, index)
                .unwrap()
                .expect("a resident map head uses the checked direct map format")
                .kind()
        }
        DecodedExecutionWord::External(reference) => {
            let (_, area) = source.literal_area_binding(reference, location).unwrap();
            let coordinate = area
                .resolve_external_root(reference)
                .expect("the process word names one exact literal-area object");
            assert!(area.contains_public_root(coordinate));
            let kind = super::map_allocation::LiteralAreaMapAllocationView::public_root_kind(
                &source, reference, location,
            )
            .unwrap()
            .expect("the literal-area root uses the checked direct map format");
            let view = super::map_allocation::LiteralAreaMapAllocationView::at(
                &source, reference, kind, location,
            )
            .unwrap();
            assert_eq!(view.reference(), reference);
            assert_eq!(view.binding_slot(), reference.owner_slot());
            view.kind()
        }
        _ => panic!("a selected map root is a checked direct or literal-area object"),
    }
}

#[test]
fn fused_owned_build_publishes_source_free_cohort_in_order() {
    let domain = Domain::new();
    let plan = PreparedTermBuildCohortPlan::build(0, |builder, _| {
        let seven = builder.small(7)?;
        let nine = builder.small(9)?;
        let first = builder.tuple(&[seven])?;
        let second = builder.tuple(&[nine])?;
        builder.select_cohort_results(&[first, second, first])
    })
    .unwrap()
    .into_transaction_plan()
    .prepare_same_vm_owned_term_term_build_recoverable(
        Vec::new(),
        |_| -> Result<AtomIndex, Infallible> {
            unreachable!("the source-free cohort contains no atoms")
        },
    )
    .unwrap();
    let (plan, retained_owned, retained_plan) = plan.into_parts();
    let mut owner = RegionSetOwner::build_empty(&domain.lease).unwrap();
    let commit = owner
        .install_prepared_same_vm_owned_term_term_build(
            &domain.lease,
            Box::new([]),
            plan,
            RegionSetFragmentInstallVHeapBase::default(),
        )
        .unwrap();
    let outputs = commit.cohort_outputs.unwrap();
    assert_eq!(outputs.len(), 3);
    assert_eq!(commit.exported_root, outputs[0]);
    assert_eq!(outputs[0], outputs[2]);
    assert_ne!(outputs[0], outputs[1]);
    for (word, expected) in outputs[..2].iter().copied().zip([7, 9]) {
        owner
            .with_owner_term_ref(word, |tuple| {
                tuple
                    .with_tuple_element(0, |value| assert_eq!(value.as_small(), Some(expected)))
                    .unwrap()
                    .unwrap();
            })
            .unwrap();
    }
    drop((retained_owned, retained_plan));
    owner.close();
}

#[test]
fn fused_owned_build_publishes_inherited_cohort_after_atomic_refusal() {
    let domain = Domain::new();
    let fragments = HamtFragmentDomain::new(&domain.vm);
    let inherited = fragments
        .sealed_tuple(&[31])
        .0
        .into_owned_roots()
        .unwrap()
        .into_terms()
        .next()
        .unwrap();
    let plan = || {
        PreparedTermBuildCohortPlan::build(1, |builder, roots| {
            let inherited = builder.existing(roots.first().unwrap())?;
            let head = builder.small(47)?;
            let list = builder.cons(head, inherited)?;
            let pair = builder.tuple(&[inherited, list])?;
            builder.select_cohort_results(&[list, pair, inherited, list])
        })
        .unwrap()
        .into_transaction_plan()
        .prepare_same_vm_owned_term_term_build_recoverable(
            vec![inherited.clone()],
            |_| -> Result<AtomIndex, Infallible> {
                unreachable!("the inherited cohort contains no atoms")
            },
        )
        .unwrap()
    };
    let mut owner = RegionSetOwner::build_empty(&domain.lease).unwrap();
    let before = owner_projection_state(&owner);
    let (prepared, retry_owned, retry_plan) = plan().into_parts();
    let refusal = owner
        .install_prepared_same_vm_owned_term_term_build_with_fault(
            &domain.lease,
            Box::new([]),
            prepared,
            RegionSetFragmentInstallVHeapBase::default(),
            OwnedTermImportBatchFaultPoint::Copy(FragmentHeapCopyFaultPoint::BeforeSwap),
        )
        .unwrap_err();
    assert_eq!(
        refusal.rejection,
        RegionSetFragmentInstallRejection::PreparationPanicked
    );
    assert_eq!(owner_projection_state(&owner), before);
    let recoverable = retry_plan
        .prepare_same_vm_owned_term_term_build_recoverable(
            retry_owned,
            |_| -> Result<AtomIndex, Infallible> {
                unreachable!("the inherited cohort contains no atoms")
            },
        )
        .unwrap();
    let (prepared, retained_owned, retained_plan) = recoverable.into_parts();
    let commit = owner
        .install_prepared_same_vm_owned_term_term_build(
            &domain.lease,
            Box::new([]),
            prepared,
            RegionSetFragmentInstallVHeapBase::default(),
        )
        .unwrap();
    let outputs = commit.cohort_outputs.unwrap();
    assert_eq!(outputs.len(), 4);
    assert_eq!(commit.exported_root, outputs[0]);
    assert_eq!(outputs[0], outputs[3]);
    owner
        .with_owner_term_ref(outputs[0], |list| {
            list.with_cons(|head, tail| {
                assert_eq!(head.as_small(), Some(47));
                assert_eq!(tail.word, outputs[2]);
            })
            .unwrap()
            .unwrap();
        })
        .unwrap();
    owner
        .with_owner_term_ref(outputs[1], |pair| {
            assert_eq!(pair.tuple_element_word(0).unwrap(), Some(outputs[2]));
            assert_eq!(pair.tuple_element_word(1).unwrap(), Some(outputs[0]));
        })
        .unwrap();
    owner
        .with_owner_term_ref(outputs[2], |tuple| {
            tuple
                .with_tuple_element(0, |value| assert_eq!(value.as_small(), Some(31)))
                .unwrap()
                .unwrap();
        })
        .unwrap();
    drop((retained_owned, retained_plan));
    owner.close();
}

#[test]
fn fused_module_literal_preparation_is_move_only_and_thread_bound() {
    let _ = <PhantomData<PreparedModuleLiteralTermBuild> as AmbiguousIfClone<_>>::proof;
    let _ = <PhantomData<PreparedModuleLiteralTermBuild> as AmbiguousIfSend<_>>::proof;
    let _ = <PhantomData<PreparedModuleLiteralTermBuild> as AmbiguousIfSync<_>>::proof;
}

#[test]
fn fused_tuple_update_charges_only_new_binary_descriptors() {
    for build_binary in [false, true] {
        let domain = Domain::new();
        let fixture = binary_graph_fixture(&domain);
        let mut owner = fixture.owner;
        let mut roots = fixture.roots;
        if !build_binary {
            let descriptor = LiveB5Source::open(&owner).unwrap().descriptor;
            let grown = match owner.grow_stopped(
                roots,
                B5Growth {
                    young_capacity: descriptor.young_len + 16,
                    old_capacity: descriptor.old_capacity,
                    cold_capacity: descriptor.cold_capacity,
                },
            ) {
                Ok(grown) => grown,
                Err(failure) => panic!("fixture growth refused: {:?}", failure.rejection),
            };
            owner = grown.owner;
            roots = grown.roots;
        }
        let before = owner_projection_state(&owner);
        let base = owner.scan_binary_vheap(&roots).unwrap();
        assert_eq!(base.young_words, 128);
        assert_eq!(base.old_words, 128);
        let make_plan = |local: bool| {
            PreparedTermBuildPlan::build(2, |builder, roots| {
                let source = builder.existing(roots.get(0).unwrap())?;
                let old_binary = builder.existing(roots.get(1).unwrap())?;
                let updated = builder.tuple_update(source, 4, &[(3, old_binary)])?;
                let result = if build_binary {
                    let binary = builder.binary(OwnedBinaryBytes::from_vec(vec![0x73; 128]))?;
                    builder.tuple(&[updated, binary])?
                } else {
                    updated
                };
                builder.select_result(result)
            })
            .unwrap()
            .prepare_same_vm_native_record_term_build(
                crate::PreparedModuleLiteralValueBatch::empty(),
                |_| -> Result<AtomIndex, core::convert::Infallible> { unreachable!() },
                TermBuildRootMap::from_complete_inventory_ordinals(
                    if local { 2 } else { roots.len() },
                    if local {
                        Box::new([0, 1])
                    } else {
                        Box::new([0, 3])
                    },
                )
                .unwrap(),
            )
            .unwrap()
        };
        if !build_binary {
            for fault in [
                OwnedTermImportBatchFaultPoint::BeforeOutputScratch,
                OwnedTermImportBatchFaultPoint::BeforeSourceTransitScratch,
                OwnedTermImportBatchFaultPoint::AfterCumulativeLayout,
                OwnedTermImportBatchFaultPoint::Copy(
                    FragmentHeapCopyFaultPoint::AfterCandidateValidation,
                ),
                OwnedTermImportBatchFaultPoint::Copy(FragmentHeapCopyFaultPoint::BeforeFinalMatch),
                OwnedTermImportBatchFaultPoint::Copy(FragmentHeapCopyFaultPoint::BeforeSwap),
            ] {
                let refused = owner.install_prepared_same_vm_module_literal_term_build_with_fault(
                    &domain.lease,
                    roots.clone(),
                    make_plan(false),
                    RegionSetFragmentInstallVHeapBase {
                        young_binary_words: base.young_words,
                        old_binary_words: base.old_words,
                    },
                    fault,
                );
                assert!(
                    refused.is_err(),
                    "fitting transaction must refuse at {fault:?}"
                );
                assert_eq!(owner_projection_state(&owner), before);
                assert_eq!(owner.scan_binary_vheap(&roots).unwrap(), base);
            }
        }
        let prepared = if build_binary {
            let local = [roots[0], roots[3]];
            let mut pending = match owner.try_install_prepared_record_build(
                &domain.lease,
                &local,
                make_plan(true),
                RegionSetFragmentInstallVHeapBase {
                    young_binary_words: base.young_words,
                    old_binary_words: base.old_words,
                },
                |_| {},
            ) {
                Ok(Err(pending)) => pending,
                Ok(Ok(_)) => panic!("a new binary must retain the record cohort for inventory"),
                Err((_, rejection)) => panic!("local record attempt refused: {rejection:?}"),
            };
            assert_eq!(owner_projection_state(&owner), before);
            assert!(matches!(
                pending.rebind_record_roots(
                    &local,
                    &roots,
                    TermBuildRootMap::from_complete_inventory_ordinals(roots.len(), Box::new([0]),)
                        .unwrap(),
                ),
                Err(RegionSetTermBuildRejection::InvalidBuiltTerm)
            ));
            let mut wrong = roots.to_vec();
            wrong[3] = ExecutionWord::small(97).unwrap();
            assert!(matches!(
                pending.rebind_record_roots(
                    &local,
                    &wrong,
                    TermBuildRootMap::from_complete_inventory_ordinals(
                        roots.len(),
                        Box::new([0, 3]),
                    )
                    .unwrap(),
                ),
                Err(RegionSetTermBuildRejection::InvalidBuiltTerm)
            ));
            assert_eq!(owner_projection_state(&owner), before);
            assert_eq!(owner.scan_binary_vheap(&roots).unwrap(), base);
            pending
                .rebind_record_roots(
                    &local,
                    &roots,
                    TermBuildRootMap::from_complete_inventory_ordinals(
                        roots.len(),
                        Box::new([0, 3]),
                    )
                    .unwrap(),
                )
                .unwrap();
            pending
        } else {
            make_plan(false)
        };
        let commit = owner
            .install_prepared_same_vm_module_literal_term_build(
                &domain.lease,
                roots.clone(),
                prepared,
                RegionSetFragmentInstallVHeapBase {
                    young_binary_words: base.young_words,
                    old_binary_words: base.old_words,
                },
            )
            .unwrap();
        if !build_binary {
            let after = owner_projection_state(&owner);
            assert_eq!(after.base_address, before.base_address);
            assert_eq!(after.requested_bytes, before.requested_bytes);
            assert_eq!(after.descriptors, before.descriptors);
            assert_eq!(after.descriptor.cold_len, before.descriptor.cold_len);
            assert_eq!(after.descriptor.young_len, before.descriptor.young_len + 5);
            assert_eq!(commit.rewritten_existing_roots, roots);
        } else {
            assert_ne!(
                owner_projection_state(&owner).base_address,
                before.base_address
            );
        }
        let added = if build_binary { 16 } else { 0 };
        assert_eq!(
            commit.report.replacement_young_binary_words,
            base.young_words + added
        );
        assert_eq!(commit.report.replacement_old_binary_words, base.old_words);
        assert_eq!(commit.report.imported_young_binary_words, 0);
        let reachable = owner.scan_binary_vheap(&[commit.exported_root]).unwrap();
        assert_eq!(reachable.young_words, base.young_words + added);
        assert_eq!(reachable.old_words, base.old_words);
        assert_eq!(reachable.young_leases, 1 + usize::from(build_binary));
        assert_eq!(reachable.old_leases, 1);
        owner
            .with_owner_term_ref(commit.exported_root, |result| {
                if build_binary {
                    result
                        .with_tuple_element(1, |binary| {
                            assert_eq!(
                                binary.copy_aligned_bitstring_bytes().unwrap().unwrap(),
                                vec![0x73; 128]
                            );
                        })
                        .unwrap()
                        .unwrap();
                } else {
                    assert_eq!(result.tuple_arity().unwrap(), Some(4));
                    result
                        .with_tuple_element(0, |binary| {
                            assert_eq!(
                                binary.copy_aligned_bitstring_bytes().unwrap().unwrap(),
                                vec![0x5a; 128]
                            );
                        })
                        .unwrap()
                        .unwrap();
                    result
                        .with_tuple_element(3, |binary| {
                            assert_eq!(
                                binary.copy_aligned_bitstring_bytes().unwrap().unwrap(),
                                vec![0x5a; 256]
                            );
                        })
                        .unwrap()
                        .unwrap();
                }
            })
            .unwrap();
        if !build_binary {
            let local = [roots[0], roots[3]];
            let before_append = owner_projection_state(&owner);
            let appended = match owner.try_install_prepared_record_build(
                &domain.lease,
                &local,
                make_plan(true),
                RegionSetFragmentInstallVHeapBase {
                    young_binary_words: base.young_words,
                    old_binary_words: base.old_words,
                },
                |_| {},
            ) {
                Ok(Ok(commit)) => commit,
                Ok(Err(_)) => panic!("the fitting local record must append"),
                Err((_, rejection)) => panic!("local record append refused: {rejection:?}"),
            };
            let after_append = owner_projection_state(&owner);
            assert_eq!(after_append.base_address, before_append.base_address);
            assert_eq!(after_append.requested_bytes, before_append.requested_bytes);
            assert_eq!(
                after_append.descriptor.cold_len,
                before_append.descriptor.cold_len
            );
            assert!(appended.rewritten_existing_roots.is_none());
            assert_eq!(appended.replacement_young_binary_words, base.young_words);
            assert_eq!(appended.replacement_old_binary_words, base.old_words);
            let mut alias = ExecutionWord::nil();
            owner
                .project_owner_tuple_element_into(appended.exported_root, 3, &mut alias)
                .unwrap();
            assert_eq!(
                alias, local[1],
                "the old binary stays an exact physical alias"
            );
            assert_eq!(owner.scan_binary_vheap(&roots).unwrap(), base);
        }
        owner.close();
    }
}

#[test]
fn native_record_term_build_publishes_metadata_and_fields_together() {
    let domain = Domain::new();
    let mut owner = RegionSetOwner::build_empty(&domain.lease).unwrap();
    let plan = PreparedTermBuildPlan::build(0, |builder, _roots| {
        let module = builder.atom(Atom::known("record_builder_module"))?;
        let name = builder.atom(Atom::known("record_builder_name"))?;
        let field_name = builder.atom(Atom::known("record_builder_field"))?;
        let field_value = builder.small(29)?;
        let record = builder.native_record(module, name, true, &[(field_name, field_value)])?;
        builder.select_result(record)
    })
    .unwrap();
    let root_map = TermBuildRootMap::from_complete_inventory_ordinals(0, Box::new([])).unwrap();
    let prepared = plan
        .prepare_same_vm_native_record_term_build(
            crate::PreparedModuleLiteralValueBatch::empty(),
            |atom| Ok::<_, core::convert::Infallible>(atom_registry::intern_atom(&atom)),
            root_map,
        )
        .unwrap();
    let commit = owner
        .install_prepared_same_vm_module_literal_term_build(
            &domain.lease,
            Box::new([]),
            prepared,
            RegionSetFragmentInstallVHeapBase::default(),
        )
        .unwrap();
    let DecodedExecutionWord::External(reference) = commit.exported_root.decode().unwrap() else {
        panic!("a native record term build publishes one cold descriptor");
    };
    let descriptor = owner
        .descriptor_reference(NonZeroU32::new(reference.owner_slot()).unwrap())
        .unwrap();
    let ResidentDescriptorView::NativeRecord(record) =
        owner.project_descriptor(descriptor).unwrap()
    else {
        panic!("the published descriptor retains native-record kind");
    };
    with_native_record_definition(&owner, record, |definition| {
        assert_eq!(definition.module().atom().as_str(), "record_builder_module");
        assert_eq!(definition.name().atom().as_str(), "record_builder_name");
        assert!(definition.is_exported());
        assert_eq!(
            definition.field_name(0).unwrap().atom().as_str(),
            "record_builder_field"
        );
        assert_eq!(record.values(), [ExecutionWord::small(29).unwrap()]);
    });
    let lexical = RegionSetTermRef {
        owner: &owner,
        word: commit.exported_root,
        source: None,
        _thread_bound: PhantomData,
    };
    assert_eq!(
        lexical
            .with_native_record_field(&Atom::known("record_builder_field"), |field| {
                field.as_small()
            })
            .unwrap(),
        Some(Some(29))
    );
    assert!(
        lexical
            .with_native_record_field(&Atom::known("missing"), |_| ())
            .unwrap()
            .is_none()
    );
    owner.close();
}

#[test]
fn native_record_resident_definition_validates_large_permutations_and_boundaries() {
    const COUNT: usize = 8192;
    let domain = Domain::new();
    for final_ordinal in [0, 1, COUNT as i64, -1] {
        let mut owner = RegionSetOwner::build_empty(&domain.lease).unwrap();
        let plan = PreparedTermBuildPlan::build(0, |builder, _| {
            let mut order = Vec::new();
            for index in 0..COUNT {
                let ordinal = if index + 1 == COUNT {
                    final_ordinal
                } else {
                    (COUNT - 1 - index) as i64
                };
                order.push(builder.small(ordinal)?);
            }
            let order = builder.tuple(&order)?;
            let hash = builder.small(0)?;
            let module = builder.atom(Atom::known("resident_permutation_module"))?;
            let name = builder.atom(Atom::known("resident_permutation_name"))?;
            let exported = builder.atom(Atom::known("false"))?;
            let key = builder.atom(Atom::known("resident_permutation_field"))?;
            let mut definition = vec![order, hash, module, name, exported];
            definition.resize(COUNT + 5, key);
            let definition = builder.tuple(&definition)?;
            builder.select_result(definition)
        })
        .unwrap()
        .prepare_same_vm_process_term_build(
            |atom| Ok::<_, core::convert::Infallible>(atom_registry::intern_atom(&atom)),
            TermBuildRootMap::from_complete_inventory_ordinals(0, Box::new([])).unwrap(),
        )
        .unwrap();
        let root = owner
            .install_prepared_term_build(
                &domain.lease,
                Box::new([]),
                RegionSetFragmentInstallVHeapBase::default(),
                plan,
            )
            .unwrap()
            .exported_root;
        let source = LiveB5Source::open(&owner).unwrap();
        let definition = ResidentNativeRecordDefinition::new(
            NativeRecordDefinitionSource::Live(&source),
            root,
            COUNT,
        )
        .unwrap();
        assert_eq!(
            definition.validate_fields(COUNT).is_ok(),
            final_ordinal == 0
        );
        owner.close();
    }
}

#[test]
fn native_record_incoming_recipe_remaps_only_canonical_edges() {
    let domain = Domain::new();
    let first = atom_registry::intern_atom(&Atom::known("incoming_native_first"));
    let second = atom_registry::intern_atom(&Atom::known("incoming_native_second"));
    let (low, high) = if first.index() < second.index() {
        (first, second)
    } else {
        (second, first)
    };
    let recipe = PreparedTermBuildPlan::build(0, |builder, _| {
        let module = builder.atom(Atom::known("incoming_native_module"))?;
        let name = builder.atom(Atom::known("incoming_native_name"))?;
        let high_key = builder.atom(high.atom().clone())?;
        let low_key = builder.atom(low.atom().clone())?;
        let high_value = builder.small(71)?;
        let low_value = builder.small(29)?;
        let record = builder.native_record(
            module,
            name,
            true,
            &[(high_key, high_value), (low_key, low_value)],
        )?;
        builder.select_result(record)
    })
    .unwrap();
    let (expanded, roles) = recipe.prepare_incoming_message_copy(&[]).unwrap();
    assert!(roles.is_empty());
    let prepared = expanded
        .prepare_same_vm_owned_term_term_build(roles, |atom| {
            Ok::<_, core::convert::Infallible>(atom_registry::intern_atom(&atom))
        })
        .unwrap();
    let mut receiver = RegionSetOwner::build_empty(&domain.lease).unwrap();
    let commit = receiver
        .install_prepared_same_vm_owned_term_term_build(
            &domain.lease,
            Box::new([]),
            prepared,
            RegionSetFragmentInstallVHeapBase::default(),
        )
        .unwrap();
    receiver
        .with_term_ref(&domain.lease, commit.exported_root, |record| {
            assert_eq!(
                record
                    .with_native_record_field(high.atom(), |value| value.as_small())
                    .unwrap(),
                Some(Some(71))
            );
            assert_eq!(
                record
                    .with_native_record_field(low.atom(), |value| value.as_small())
                    .unwrap(),
                Some(Some(29))
            );
        })
        .unwrap();
    receiver.close();
}

fn native_record_definition_graph_words(field_count: usize) -> (u64, usize) {
    let domain = Domain::new();
    let mut owner = RegionSetOwner::build_empty(&domain.lease).unwrap();
    let plan = PreparedTermBuildPlan::build(0, |builder, _| {
        let module = builder.atom(Atom::known("record_geometry_module"))?;
        let name = builder.atom(Atom::known("record_geometry_name"))?;
        let mut fields = Vec::new();
        for index in 0..field_count {
            let key = builder.atom(Atom::known(&format!("record_geometry_field_{index}")))?;
            let value = builder.small(index as i64)?;
            fields.push((key, value));
        }
        let record = builder.native_record(module, name, false, &fields)?;
        builder.select_result(record)
    })
    .unwrap()
    .prepare_same_vm_process_term_build(
        |atom| Ok::<_, core::convert::Infallible>(atom_registry::intern_atom(&atom)),
        TermBuildRootMap::from_complete_inventory_ordinals(0, Box::new([])).unwrap(),
    )
    .unwrap();
    let root = owner
        .install_prepared_term_build(
            &domain.lease,
            Box::new([]),
            RegionSetFragmentInstallVHeapBase::default(),
            plan,
        )
        .unwrap()
        .exported_root;
    let words = owner
        .with_term_ref(&domain.lease, root, |term| term.shared_copy_words())
        .unwrap()
        .unwrap();
    let source = LiveB5Source::open(&owner).unwrap();
    let physical_words = source.descriptor.young_len + source.descriptor.old_len + field_count + 2;
    owner.close();
    (words, physical_words)
}

#[test]
fn native_record_nonempty_definition_graph_matches_otp_geometry() {
    // OTP instance n+2, definition n+6, and nonempty order tuple n+1.
    assert_eq!(native_record_definition_graph_words(1), (12, 12));
    assert_eq!(native_record_definition_graph_words(3), (18, 18));
}

#[test]
fn native_record_empty_definition_graph_requires_canonical_empty_order() {
    // OTP uses its canonical zero-word empty tuple for field order.
    // The committed definition and canonical order must occupy exactly eight words.
    assert_eq!(native_record_definition_graph_words(0), (8, 8));
}

#[test]
fn fitting_float_term_tail_preserves_aliases_and_capacity_miss() {
    let domain = Domain::new();
    let make_plan = || {
        PreparedTermBuildPlan::build(0, |builder, _| {
            let float = builder.float(-1.25)?;
            let tuple = builder.tuple(&[float, float])?;
            builder.select_result(tuple)
        })
        .unwrap()
        .prepare_same_vm_process_term_build(
            |_| -> Result<AtomIndex, core::convert::Infallible> { unreachable!() },
            TermBuildRootMap::from_complete_inventory_ordinals(0, Box::new([])).unwrap(),
        )
        .unwrap()
    };
    for value in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
        assert!(matches!(
            PreparedTermBuildPlan::build(0, |builder, _| {
                let float = builder.float(value)?;
                builder.select_result(float)
            }),
            Err(RegionSetTermBuildRejection::Capacity)
        ));
    }
    let mut owner = RegionSetOwner::build_empty(&domain.lease).unwrap();
    let before = owner_projection_state(&owner);
    let plan = match owner.try_install_prepared_term_tail_build(
        &domain.lease,
        &[],
        make_plan(),
        RegionSetFragmentInstallVHeapBase::default(),
    ) {
        Ok(Err(plan)) => plan,
        Ok(Ok(_)) => panic!("an empty owner cannot append the compound float"),
        Err((_, rejection)) => panic!("float append refusal: {rejection:?}"),
    };
    assert_eq!(owner_projection_state(&owner), before);
    let grown = owner
        .grow_stopped_inner(
            Some(&domain.lease),
            Box::new([]),
            B5Growth {
                young_capacity: 16,
                old_capacity: 0,
                cold_capacity: 2,
            },
            RelocationFaultSelector::default(),
        )
        .unwrap_or_else(|failure| panic!("float reserve: {:?}", failure.rejection));
    owner = grown.owner;
    let before = owner_projection_state(&owner);
    let commit = match owner.try_install_prepared_term_tail_build(
        &domain.lease,
        &[],
        plan,
        RegionSetFragmentInstallVHeapBase::default(),
    ) {
        Ok(Ok(commit)) => commit,
        Ok(Err(_)) => panic!("reserved float and tuple must append"),
        Err((_, rejection)) => panic!("reserved float refusal: {rejection:?}"),
    };
    assert!(commit.rewritten_existing_roots.is_none());
    assert_eq!(
        owner_projection_state(&owner).base_address,
        before.base_address
    );
    owner
        .with_owner_term_ref(commit.exported_root, |term| {
            let first = term
                .with_tuple_element(0, |field| {
                    assert_eq!(field.exact_f64().unwrap(), Some(-1.25));
                    field.word
                })
                .unwrap()
                .unwrap();
            let second = term
                .with_tuple_element(1, |field| {
                    assert_eq!(field.exact_f64().unwrap(), Some(-1.25));
                    field.word
                })
                .unwrap()
                .unwrap();
            assert_eq!(first, second);
        })
        .unwrap();
    owner.close();
}

#[test]
fn fitting_native_record_term_tail_preserves_roots_and_field_aliases() {
    let domain = Domain::new();
    let mut owner = RegionSetOwner::build_empty(&domain.lease).unwrap();
    let seed = PreparedTermBuildPlan::build(0, |builder, _| {
        let value = builder.small(29)?;
        let tuple = builder.tuple(&[value])?;
        builder.select_result(tuple)
    })
    .unwrap()
    .prepare_same_vm_process_term_build(
        |_| -> Result<AtomIndex, core::convert::Infallible> { unreachable!() },
        TermBuildRootMap::from_complete_inventory_ordinals(0, Box::new([])).unwrap(),
    )
    .unwrap();
    let seed = owner
        .install_prepared_term_build(
            &domain.lease,
            Box::new([]),
            RegionSetFragmentInstallVHeapBase::default(),
            seed,
        )
        .unwrap();
    let mut roots = vec![seed.exported_root];
    let make_plan = |mixed| {
        PreparedTermBuildPlan::build(1, |builder, local| {
            let module = builder.atom(Atom::known("record_builder_module"))?;
            let name = builder.atom(Atom::known("record_builder_name"))?;
            let field = builder.atom(Atom::known("record_builder_field"))?;
            let nested_field = builder.atom(Atom::known("record_builder_nested"))?;
            let alias = builder.existing(local.get(0).unwrap())?;
            let nested = if mixed {
                builder.tuple(&[alias])?
            } else {
                alias
            };
            let record = builder.native_record(
                module,
                name,
                true,
                &[(field, alias), (nested_field, nested)],
            )?;
            builder.select_result(record)
        })
        .unwrap()
        .prepare_same_vm_process_term_build(
            |atom: Atom| -> Result<AtomIndex, core::convert::Infallible> {
                Ok(crate::atom_registry::intern_atom(&atom))
            },
            TermBuildRootMap::from_complete_inventory_ordinals(1, Box::new([0])).unwrap(),
        )
        .unwrap()
    };
    // The third ordinary record grows the exhausted directory to four
    // slots and backs its remaining slot with typed record space.
    for _ in 0..3 {
        let commit = owner
            .install_prepared_term_build(
                &domain.lease,
                roots.clone().into_boxed_slice(),
                RegionSetFragmentInstallVHeapBase::default(),
                make_plan(false),
            )
            .unwrap();
        if let Some(rewritten) = commit.rewritten_existing_roots {
            roots = rewritten.into_vec();
        }
        roots.push(commit.exported_root);
    }
    let before = owner_projection_state(&owner);
    assert_eq!(before.descriptor.cold_len, 3);
    assert_eq!(before.descriptor.cold_capacity, 4);
    let original_roots = roots.clone();
    let commit = owner
        .install_prepared_term_build(
            &domain.lease,
            roots.into_boxed_slice(),
            RegionSetFragmentInstallVHeapBase::default(),
            make_plan(true),
        )
        .unwrap();
    let after = owner_projection_state(&owner);
    assert_eq!(after.base_address, before.base_address);
    assert_eq!(after.requested_bytes, before.requested_bytes);
    assert_eq!(
        after.requested_bytes,
        super::b5_families::physical_requested_bytes(&owner)
    );
    assert!(commit.rewritten_existing_roots.is_none());
    assert_eq!(after.descriptor.cold_len, 4);
    let DecodedExecutionWord::External(reference) = commit.exported_root.decode().unwrap() else {
        panic!("a native record retains its cold descriptor");
    };
    let descriptor = owner
        .descriptor_reference(NonZeroU32::new(reference.owner_slot()).unwrap())
        .unwrap();
    let ResidentDescriptorView::NativeRecord(record) =
        owner.project_descriptor(descriptor).unwrap()
    else {
        panic!("the fitting build retains native-record metadata");
    };
    with_native_record_definition(&owner, record, |definition| {
        assert_eq!(definition.module().atom().as_str(), "record_builder_module");
        assert_eq!(definition.name().atom().as_str(), "record_builder_name");
        assert!(definition.is_exported());
        assert_eq!(
            definition.field_name(0).unwrap().atom().as_str(),
            "record_builder_field"
        );
        assert_eq!(
            definition.field_name(1).unwrap().atom().as_str(),
            "record_builder_nested"
        );
        assert_eq!(
            record.values()[definition.value_index(0).unwrap()],
            original_roots[0]
        );
        let nested = record.values()[definition.value_index(1).unwrap()];
        let mut alias = ExecutionWord::nil();
        owner
            .project_owner_tuple_element_into(nested, 0, &mut alias)
            .unwrap();
        assert_eq!(alias, original_roots[0]);
    });
    for root in original_roots {
        owner.with_owner_term_ref(root, |_| ()).unwrap();
    }
    owner.close();
}

#[test]
fn native_record_field_batch_projection_is_atomic_and_ordered() {
    let domain = Domain::new();
    let mut owner = RegionSetOwner::build_empty(&domain.lease).unwrap();
    let plan = PreparedTermBuildPlan::build(0, |builder, _roots| {
        let module = builder.atom(Atom::known("record_projection_module"))?;
        let name = builder.atom(Atom::known("record_projection_name"))?;
        let left = builder.atom(Atom::known("left"))?;
        let right = builder.atom(Atom::known("right"))?;
        let first = builder.small(11)?;
        let second = builder.small(29)?;
        let record =
            builder.native_record(module, name, false, &[(left, first), (right, second)])?;
        builder.select_result(record)
    })
    .unwrap();
    let prepared = plan
        .prepare_same_vm_native_record_term_build(
            crate::PreparedModuleLiteralValueBatch::empty(),
            |atom| Ok::<_, core::convert::Infallible>(atom_registry::intern_atom(&atom)),
            TermBuildRootMap::from_complete_inventory_ordinals(0, Box::new([])).unwrap(),
        )
        .unwrap();
    let commit = owner
        .install_prepared_same_vm_module_literal_term_build(
            &domain.lease,
            Box::new([]),
            prepared,
            RegionSetFragmentInstallVHeapBase::default(),
        )
        .unwrap();
    let left = atom_registry::intern_atom(&Atom::known("left"));
    let right = atom_registry::intern_atom(&Atom::known("right"));
    let missing = atom_registry::intern_atom(&Atom::known("missing"));
    let mut outputs = [
        ExecutionWord::small(71).unwrap(),
        ExecutionWord::small(73).unwrap(),
    ];
    assert!(
        owner
            .project_owner_native_record_fields_into(
                commit.exported_root,
                &[right.clone(), left.clone()],
                &mut outputs,
            )
            .unwrap()
    );
    assert_eq!(
        outputs,
        [
            ExecutionWord::small(29).unwrap(),
            ExecutionWord::small(11).unwrap(),
        ]
    );

    let unchanged = [
        ExecutionWord::small(79).unwrap(),
        ExecutionWord::small(83).unwrap(),
    ];
    outputs = unchanged;
    assert!(
        !owner
            .project_owner_native_record_fields_into(
                commit.exported_root,
                &[left.clone(), missing.clone()],
                &mut outputs,
            )
            .unwrap()
    );
    assert_eq!(outputs, unchanged);

    let mut field_output = ExecutionWord::small(89).unwrap();
    assert_eq!(
        owner
            .project_owner_native_record_field_into(
                commit.exported_root,
                &RegionSetNativeRecordFieldIdentity::Local(atom_registry::intern_atom(
                    &Atom::known("record_projection_name"),
                )),
                &left,
                &mut field_output,
            )
            .unwrap(),
        RegionSetNativeRecordFieldProjection::Matched,
    );
    assert_eq!(field_output, ExecutionWord::small(11).unwrap());

    field_output = ExecutionWord::small(97).unwrap();
    assert_eq!(
        owner
            .project_owner_native_record_field_into(
                commit.exported_root,
                &RegionSetNativeRecordFieldIdentity::Any,
                &missing,
                &mut field_output,
            )
            .unwrap(),
        RegionSetNativeRecordFieldProjection::Missing {
            module: atom_registry::intern_atom(&Atom::known("record_projection_module")),
            name: atom_registry::intern_atom(&Atom::known("record_projection_name")),
        },
    );
    assert_eq!(field_output, ExecutionWord::small(97).unwrap());

    assert_eq!(
        owner
            .project_owner_native_record_field_into(
                commit.exported_root,
                &RegionSetNativeRecordFieldIdentity::External {
                    module: atom_registry::intern_atom(&Atom::known("record_projection_module",)),
                    name: atom_registry::intern_atom(&Atom::known("record_projection_name")),
                },
                &right,
                &mut field_output,
            )
            .unwrap(),
        RegionSetNativeRecordFieldProjection::BadRecord,
    );
    assert_eq!(field_output, ExecutionWord::small(97).unwrap());
    owner.close();
}

#[test]
fn native_record_update_retains_definition_and_applies_final_field_value() {
    let domain = Domain::new();
    let mut owner = RegionSetOwner::build_empty(&domain.lease).unwrap();
    let create = PreparedTermBuildPlan::build(0, |builder, _roots| {
        let module = builder.atom(Atom::known("record_update_module"))?;
        let name = builder.atom(Atom::known("record_update_name"))?;
        let left = builder.atom(Atom::known("left"))?;
        let right = builder.atom(Atom::known("right"))?;
        let first = builder.small(1)?;
        let second = builder.small(2)?;
        let record =
            builder.native_record(module, name, true, &[(left, first), (right, second)])?;
        builder.select_result(record)
    })
    .unwrap()
    .prepare_same_vm_process_term_build(
        |atom| Ok::<_, core::convert::Infallible>(atom_registry::intern_atom(&atom)),
        TermBuildRootMap::from_complete_inventory_ordinals(0, Box::new([])).unwrap(),
    )
    .unwrap();
    let created = owner
        .install_prepared_term_build(
            &domain.lease,
            Box::new([]),
            RegionSetFragmentInstallVHeapBase::default(),
            create,
        )
        .unwrap();
    let source = created.exported_root;
    let roots = Box::new([
        source,
        ExecutionWord::small(17).unwrap(),
        ExecutionWord::small(29).unwrap(),
    ]);
    let update = PreparedTermBuildPlan::build(3, |builder, roots| {
        let source = builder.existing(roots.get(0).unwrap())?;
        let first = builder.existing(roots.get(1).unwrap())?;
        let final_value = builder.existing(roots.get(2).unwrap())?;
        let record = builder.native_record_update(
            source,
            Atom::known("record_update_module"),
            Atom::known("record_update_name"),
            true,
            2,
            &[(0, first), (0, final_value)],
        )?;
        builder.select_result(record)
    })
    .unwrap()
    .prepare_same_vm_process_term_build(
        |atom| Ok::<_, core::convert::Infallible>(atom_registry::intern_atom(&atom)),
        TermBuildRootMap::from_complete_inventory_ordinals(3, Box::new([0, 1, 2])).unwrap(),
    )
    .unwrap();
    let commit = owner
        .install_prepared_term_build(
            &domain.lease,
            roots,
            RegionSetFragmentInstallVHeapBase::default(),
            update,
        )
        .unwrap();
    owner
        .with_owner_term_ref(commit.exported_root, |record| {
            record
                .with_native_record(|record| {
                    assert_eq!(record.module().as_str(), "record_update_module");
                    assert_eq!(record.name().as_str(), "record_update_name");
                    assert!(record.is_exported());
                    assert_eq!(record.field_count(), 2);
                    assert_eq!(record.field_name(0).map(Atom::as_str), Some("left"));
                    assert_eq!(record.field_name(1).map(Atom::as_str), Some("right"));
                    assert_eq!(record.field_name(2), None);
                    assert_eq!(record.field_index(&Atom::known("left")), Some(0));
                    assert_eq!(record.field_index(&Atom::known("right")), Some(1));
                })
                .unwrap()
                .unwrap();
        })
        .unwrap();
    let DecodedExecutionWord::External(reference) = commit.exported_root.decode().unwrap() else {
        panic!("a native-record update publishes one cold descriptor");
    };
    let descriptor = owner
        .descriptor_reference(NonZeroU32::new(reference.owner_slot()).unwrap())
        .unwrap();
    let ResidentDescriptorView::NativeRecord(record) =
        owner.project_descriptor(descriptor).unwrap()
    else {
        panic!("the updated descriptor retains native-record kind");
    };
    let updated_definition = record.definition();
    with_native_record_definition(&owner, record, |definition| {
        assert_eq!(
            (0..record.field_count())
                .map(|index| record.values()[definition.value_index(index).unwrap()])
                .collect::<Vec<_>>(),
            [
                ExecutionWord::small(29).unwrap(),
                ExecutionWord::small(2).unwrap()
            ]
        );
    });
    let rewritten = commit.rewritten_existing_roots.unwrap();
    let DecodedExecutionWord::External(reference) = rewritten[0].decode().unwrap() else {
        panic!("the source remains a native-record descriptor");
    };
    let descriptor = owner
        .descriptor_reference(NonZeroU32::new(reference.owner_slot()).unwrap())
        .unwrap();
    let ResidentDescriptorView::NativeRecord(record) =
        owner.project_descriptor(descriptor).unwrap()
    else {
        panic!("the source retains native-record kind");
    };
    assert_eq!(record.definition(), updated_definition);
    with_native_record_definition(&owner, record, |definition| {
        assert_eq!(
            (0..record.field_count())
                .map(|index| record.values()[definition.value_index(index).unwrap()])
                .collect::<Vec<_>>(),
            [
                ExecutionWord::small(1).unwrap(),
                ExecutionWord::small(2).unwrap()
            ]
        );
    });
    owner.close();
}

#[test]
fn fused_module_empty_tuple_update_constructs_no_object_or_words() {
    let domain = Domain::new();
    let literal = EtfTerm::Tuple(vec![]);
    let cohort = domain
        .lease
        .activate_module_literal_image(
            &[ModuleLiteralInput::etf(&literal)],
            module_literal_activation_identity(),
            |atom| Ok::<_, core::convert::Infallible>(atom_registry::intern_atom(&atom)),
        )
        .unwrap();
    let plan = PreparedTermBuildPlan::build(1, |builder, roots| {
        let source = builder.existing(roots.get(0).unwrap())?;
        let result = builder.tuple_update(source, 0, &[])?;
        builder.select_result(result)
    })
    .unwrap()
    .prepare_same_vm_module_literal_term_build(
        prepare_module_literal_batch(&cohort, &[0], &domain.lease),
        |_| -> Result<AtomIndex, core::convert::Infallible> { unreachable!() },
    )
    .unwrap();
    let mut owner = RegionSetOwner::build_empty(&domain.lease).unwrap();
    let commit = owner
        .install_prepared_same_vm_module_literal_term_build(
            &domain.lease,
            Box::new([]),
            plan,
            RegionSetFragmentInstallVHeapBase::default(),
        )
        .unwrap();
    assert_eq!(commit.exported_root, ExecutionWord::empty_tuple());
    assert_eq!(
        (
            commit.constructed_objects,
            commit.constructed_words,
            commit.allocation_words
        ),
        (0, 0, 0)
    );
    assert_eq!(owner.generation_word_lens(), (0, 0));
    owner.close();
}

#[test]
fn fused_module_literal_area_tuple_update_rewrites_unchanged_local_children() {
    let domain = Domain::new();
    let tuple = EtfTerm::Tuple(vec![
        EtfTerm::Tuple(vec![EtfTerm::SmallInteger(71)]),
        EtfTerm::SmallInteger(23),
    ]);
    let binary = EtfTerm::Binary(vec![0x65, 0x66]);
    let cohort = domain
        .lease
        .activate_module_literal_image(
            &[
                ModuleLiteralInput::etf(&tuple),
                ModuleLiteralInput::etf(&binary),
            ],
            module_literal_activation_identity(),
            |atom| Ok::<_, Infallible>(atom_registry::intern_atom(&atom)),
        )
        .unwrap();
    cohort.enable_literal_area_admission_for_test();

    let mut owner = RegionSetOwner::build(
        &domain.lease,
        FreshB5Input {
            young: direct_input_with_capacity(0, 16, DirectStartShape::Boxed),
            old: FreshDirectInput::empty(),
            resident_descriptors: Box::new([]),
            descriptor_capacity: 4,
        },
    )
    .unwrap();
    let literals = owner
        .install_prepared_same_vm_module_literal_batch(
            &domain.lease,
            Box::new([]),
            prepare_module_literal_batch(&cohort, &[0, 1], &domain.lease),
            RegionSetFragmentInstallVHeapBase::default(),
        )
        .unwrap();
    assert_eq!(literals.literal_area_admissions.len(), 1);
    let tuple_root = literals.exported_roots[0];
    let binary_root = literals.exported_roots[1];
    let _literal_area_admissions = literals.literal_area_admissions;
    let source = LiveB5Source::open(&owner).unwrap();
    let DecodedExecutionWord::External(tuple_reference) = tuple_root.decode().unwrap() else {
        panic!("the activated tuple must use its literal-area root");
    };
    let tuple_view =
        LiteralAreaObjectView::at(&source, tuple_reference, RelocationWordLocation::Root(0))
            .unwrap();
    assert_eq!(tuple_view.shape(), FragmentObjectShape::Tuple);
    let DecodedExecutionWord::External(binary_reference) = binary_root.decode().unwrap() else {
        panic!("the activated binary must use its literal-area root");
    };
    let binary_view =
        LiteralAreaObjectView::at(&source, binary_reference, RelocationWordLocation::Root(1))
            .unwrap();
    assert_eq!(binary_view.shape(), FragmentObjectShape::Binary);
    let prepare_update = |source_ordinal| {
        PreparedTermBuildPlan::build(3, |builder, roots| {
            let source = builder.existing(roots.get(source_ordinal).unwrap())?;
            let replacement = builder.existing(roots.get(2).unwrap())?;
            let updated = builder.tuple_update(source, 2, &[(1, replacement)])?;
            builder.select_result(updated)
        })
        .unwrap()
        .prepare_same_vm_native_record_term_build(
            crate::PreparedModuleLiteralValueBatch::empty(),
            |_| -> Result<AtomIndex, Infallible> { unreachable!() },
            TermBuildRootMap::from_complete_inventory_ordinals(3, Box::new([0, 1, 2])).unwrap(),
        )
        .unwrap()
    };

    let updated = owner
        .install_prepared_same_vm_module_literal_term_build(
            &domain.lease,
            Box::new([tuple_root, binary_root, ExecutionWord::small(91).unwrap()]),
            prepare_update(0),
            RegionSetFragmentInstallVHeapBase::default(),
        )
        .unwrap();
    let child = owner
        .with_owner_term_ref(updated.exported_root, |term| {
            assert_eq!(term.tuple_arity().unwrap(), Some(2));
            term.with_tuple_element(1, |value| {
                assert_eq!(value.as_small(), Some(91));
            })
            .unwrap()
            .unwrap();
            term.tuple_element_word(0).unwrap().unwrap()
        })
        .unwrap();
    owner
        .with_owner_term_ref(child, |term| {
            assert_eq!(term.tuple_arity().unwrap(), Some(1));
            term.with_tuple_element(0, |value| {
                assert_eq!(value.as_small(), Some(71));
            })
            .unwrap()
            .unwrap();
        })
        .unwrap();

    let current_roots = updated.rewritten_existing_roots.as_ref();
    let before = owner_projection_state(&owner);
    let refusal = owner
        .install_prepared_same_vm_module_literal_term_build(
            &domain.lease,
            Box::new([current_roots[0], current_roots[1], current_roots[2]]),
            prepare_update(1),
            RegionSetFragmentInstallVHeapBase::default(),
        )
        .unwrap_err();
    assert_eq!(
        refusal.rejection,
        RegionSetFragmentInstallRejection::InvalidSource
    );
    assert!(!refusal.retirement_incident);
    assert_eq!(owner_projection_state(&owner), before);
    owner.close();
}

#[test]
fn fused_module_literal_build_supports_zero_and_one_role_with_root_relocation() {
    let domain = Domain::new();
    let mut empty = RegionSetOwner::build_empty(&domain.lease).unwrap();
    let zero = module_literal_enclosing_tuple_plan(0)
        .prepare_same_vm_module_literal_term_build(
            crate::PreparedModuleLiteralValueBatch::empty(),
            |_| -> Result<AtomIndex, core::convert::Infallible> { unreachable!() },
        )
        .unwrap();
    let zero_commit = empty
        .install_prepared_same_vm_module_literal_term_build(
            &domain.lease,
            Box::new([]),
            zero,
            RegionSetFragmentInstallVHeapBase {
                young_binary_words: 7,
                old_binary_words: 11,
            },
        )
        .unwrap();
    assert_eq!(zero_commit.rewritten_existing_roots.len(), 0);
    assert_eq!(zero_commit.report.exported_roots, 0);
    assert_eq!(zero_commit.report.replacement_young_binary_words, 7);
    assert_eq!(zero_commit.report.replacement_old_binary_words, 11);
    empty
        .with_owner_term_ref(zero_commit.exported_root, |result| {
            assert_eq!(result.tuple_arity().unwrap(), Some(1));
            result
                .with_tuple_element(0, |tag| assert_eq!(tag.as_small(), Some(83)))
                .unwrap()
                .unwrap();
        })
        .unwrap();
    empty.close();

    let literal = EtfTerm::Tuple(vec![EtfTerm::SmallInteger(29)]);
    let cohort = domain
        .lease
        .activate_module_literal_image(
            &[ModuleLiteralInput::etf(&literal)],
            module_literal_activation_identity(),
            |atom| Ok::<_, core::convert::Infallible>(atom_registry::intern_atom(&atom)),
        )
        .unwrap();
    let mut owner = RegionSetOwner::build(&domain.lease, inhabited_input()).unwrap();
    let stale = owner
        .direct_execution_word_for_test(DirectSpace::Young, 0, DirectKind::Boxed)
        .unwrap();
    let one = module_literal_enclosing_tuple_plan(1)
        .prepare_same_vm_module_literal_term_build(
            prepare_module_literal_batch(&cohort, &[0], &domain.lease),
            |_| -> Result<AtomIndex, core::convert::Infallible> { unreachable!() },
        )
        .unwrap();
    let one_commit = owner
        .install_prepared_same_vm_module_literal_term_build(
            &domain.lease,
            Box::new([stale]),
            one,
            RegionSetFragmentInstallVHeapBase::default(),
        )
        .unwrap();
    assert_eq!(one_commit.report.exported_roots, 1);
    assert_eq!(
        one_commit.report.imported_allocation_words, 2,
        "the one-element tuple occupies two source words in its literal area"
    );
    assert_eq!(one_commit.rewritten_existing_roots.len(), 1);
    let identity = owner.root_scan_identity(&domain.lease).unwrap();
    assert!(owner.shallow_validate_root_word(&identity, stale).is_err());
    owner
        .shallow_validate_root_word(&identity, one_commit.rewritten_existing_roots[0])
        .unwrap();
    owner
        .with_owner_term_ref(one_commit.exported_root, |result| {
            assert_eq!(result.tuple_arity().unwrap(), Some(2));
            result
                .with_tuple_element(0, |imported| {
                    assert_eq!(imported.tuple_arity().unwrap(), Some(1));
                    imported
                        .with_tuple_element(0, |value| {
                            assert_eq!(value.as_small(), Some(29));
                        })
                        .unwrap()
                        .unwrap();
                })
                .unwrap()
                .unwrap();
        })
        .unwrap();
    owner.close();
}

#[test]
fn projected_tuple_fields_preserve_order_aliases_and_single_projection() {
    struct Field<'build> {
        built: BuiltTerm<'build>,
        ordinal: usize,
    }
    for count in [0, 1, 32, 1024] {
        let mut builder = TermBuilder::new(0);
        let originals = [builder.small(17).unwrap(), builder.small(29).unwrap()];
        let fields = (0..count)
            .map(|ordinal| Field {
                built: originals[ordinal % originals.len()],
                ordinal,
            })
            .collect::<Vec<_>>();
        let projected = std::cell::Cell::new(0);
        let tuple = builder
            .tuple_projected(&fields, |field| {
                assert_eq!(field.ordinal, projected.get());
                projected.set(projected.get() + 1);
                field.built
            })
            .unwrap();
        assert_eq!(projected.get(), count);
        assert_eq!(builder_counts(&builder).1, usize::from(count != 0));
        if count == 0 {
            assert!(matches!(
                builder_graph(&builder).values[tuple.value],
                TermBuildValue::EmptyTuple
            ));
            continue;
        }
        let TermBuildValue::Node(node) = &builder_graph(&builder).values[tuple.value] else {
            panic!("projected tuple retains the ordinary node recipe");
        };
        let TermBuildNode::Tuple { fields: stored } = &builder_graph(&builder).nodes[*node] else {
            panic!("tuple node");
        };
        assert_eq!(
            stored.as_ref(),
            fields
                .iter()
                .map(|field| field.built.value)
                .collect::<Vec<_>>()
                .as_slice()
        );
    }
}

#[test]
fn projected_map_checks_fixed_keys_before_values_and_preserves_refusal_order() {
    struct Value<'build> {
        built: BuiltTerm<'build>,
        ordinal: usize,
    }
    for count in [0, 1, 32, 1024] {
        let mut builder = TermBuilder::new(0);
        let original = builder.small(17).unwrap();
        let pairs = (0..count)
            .map(|ordinal| {
                (
                    Atom::from_utf8(format!("projected_key_{ordinal:04}").as_bytes()).unwrap(),
                    Value {
                        built: original,
                        ordinal,
                    },
                )
            })
            .collect::<Vec<_>>();
        let projected = std::cell::Cell::new(0);
        let map = builder
            .ordered_atom_map_projected(&pairs, |value| {
                assert_eq!(value.ordinal, projected.get());
                projected.set(projected.get() + 1);
                value.built
            })
            .unwrap();
        assert_eq!(projected.get(), count);
        assert_eq!(builder_counts(&builder).1, 1);
        let TermBuildValue::Node(node) = &builder_graph(&builder).values[map.value] else {
            panic!("projected map retains the ordinary node recipe");
        };
        let children = match &builder_graph(&builder).nodes[*node] {
            TermBuildNode::FlatMap {
                pair_count,
                children,
            } => {
                assert!(count <= PERSISTENT_FLAT_MAP_LIMIT);
                assert_eq!(*pair_count, count);
                children
            }
            TermBuildNode::HamtMap { children, .. } => {
                assert!(count > PERSISTENT_FLAT_MAP_LIMIT);
                children
            }
            _ => panic!("a projected map retains its canonical map node"),
        };
        assert_eq!(children.len(), count * 2);
        for (pair, stored) in pairs.iter().zip(children.as_chunks::<2>().0) {
            let TermBuildValue::Atom(key) = &builder_graph(&builder).values[stored[0]] else {
                panic!("original fixed atom key");
            };
            assert_eq!(key, &pair.0);
            assert_eq!(stored[1], original.value);
        }
    }

    for keys in [["b", "b"], ["b", "a"]] {
        let mut builder = TermBuilder::new(0);
        let original = builder.small(17).unwrap();
        let before = (builder_counts(&builder).0, builder_counts(&builder).1);
        let pairs = keys.map(|key| {
            (
                Atom::known(key),
                Value {
                    built: original,
                    ordinal: 0,
                },
            )
        });
        let projected = std::cell::Cell::new(0);
        let rejection = builder
            .ordered_atom_map_projected(&pairs, |value| {
                projected.set(projected.get() + 1);
                value.built
            })
            .err()
            .expect("noncanonical keys must refuse");
        assert_eq!(rejection, RegionSetTermBuildRejection::FlatMapKeyOrder);
        assert_eq!(projected.get(), 0);
        assert_eq!(
            (builder_counts(&builder).0, builder_counts(&builder).1),
            before
        );
    }

    // Malformed private ordinals exercise handle validation, without
    // fabricating a VM root or claiming allocator-fault coverage.
    let mut builder = TermBuilder::new(0);
    let original = builder.small(17).unwrap();
    let mut invalid = original;
    invalid.value = usize::MAX;
    assert_eq!(
        builder
            .tuple_projected(&[original, invalid], |value| *value)
            .err()
            .expect("invalid field must refuse"),
        RegionSetTermBuildRejection::InvalidBuiltTerm
    );
    assert_eq!(builder_counts(&builder).0, 1);
    assert!(builder_counts(&builder).1 == 0);
    let pairs = [(Atom::known("a"), original), (Atom::known("b"), invalid)];
    let projected = std::cell::Cell::new(0);
    assert_eq!(
        builder
            .ordered_atom_map_projected(&pairs, |value| {
                projected.set(projected.get() + 1);
                *value
            })
            .err()
            .expect("invalid map value must refuse"),
        RegionSetTermBuildRejection::InvalidBuiltTerm
    );
    assert_eq!(projected.get(), 2);
    assert_eq!(
        builder_counts(&builder).0,
        2,
        "first valid key is staged before second value refuses"
    );
    assert!(
        matches!(&builder_graph(&builder).values[1], TermBuildValue::Atom(key) if key == &pairs[0].0)
    );
    assert!(
        builder_counts(&builder).1 == 0,
        "no map node publishes after value refusal"
    );
}

#[test]
fn native_ordered_atom_map_equals_its_detached_import_in_registry_order() {
    let domain = Domain::new();
    let low_name = Atom::known("native_ordered_map_regression_a");
    let high_name = Atom::known("native_ordered_map_regression_z");
    let high = atom_registry::intern_atom(&high_name);
    let low = atom_registry::intern_atom(&low_name);
    assert!(
        high.index() < low.index(),
        "registry order deliberately opposes lexical order"
    );
    let plan = PreparedTermBuildPlan::build(0, |builder, roots| {
        assert!(roots.is_empty());
        let low_value = builder.small(11)?;
        let high_value = builder.small(29)?;
        let map = builder.ordered_atom_map(&[
            (low_name.clone(), low_value),
            (high_name.clone(), high_value),
        ])?;
        builder.select_result(map)
    })
    .unwrap()
    .prepare_same_vm_process_term_build(
        |atom| Ok::<_, core::convert::Infallible>(atom_registry::intern_atom(&atom)),
        TermBuildRootMap::from_complete_inventory_ordinals(0, Box::new([])).unwrap(),
    )
    .unwrap();
    let mut owner = RegionSetOwner::build_empty(&domain.lease).unwrap();
    let commit = owner
        .install_prepared_term_build(
            &domain.lease,
            Box::new([]),
            RegionSetFragmentInstallVHeapBase::default(),
            plan,
        )
        .unwrap();
    let mut retirement = None;
    let detached = owner
        .detach_term(&domain.lease, commit.exported_root, &mut retirement)
        .result
        .unwrap();
    if let Some(cancellation) = retirement
        && let Err(payload) = cancellation.retire()
    {
        std::panic::resume_unwind(payload);
    }
    let imported = owner
        .install_detached_term(
            &domain.lease,
            Box::new([commit.exported_root]),
            detached,
            RegionSetFragmentInstallVHeapBase::default(),
        )
        .unwrap();
    let original = imported.rewritten_existing_roots.as_ref().unwrap()[0];
    owner
        .with_owner_term_ref(original, |left| {
            owner
                .with_owner_term_ref(imported.exported_root, |right| {
                    assert!(left.exact_equal(&right).unwrap());
                    assert!(left.equivalent_equal(&right).unwrap());
                })
                .unwrap();
        })
        .unwrap();
    for root in [original, imported.exported_root] {
        owner
            .with_owner_term_ref(root, |map| {
                let source = map.semantic_source().unwrap();
                let SemanticValue::Object(LiveSemanticObject::Resident(
                    object @ LiveResidentSemanticObject::Direct { space, start },
                )) = source.root_value().unwrap()
                else {
                    panic!("native maps retain their direct Flat allocation");
                };
                assert_eq!(
                    DirectMapAllocationView::at(&source.source, space, start)
                        .unwrap()
                        .unwrap()
                        .kind(),
                    DirectMapAllocationKind::FlatMap { pair_count: 2 },
                );
                for (field, expected) in [
                    (0, ExecutionWord::atom(high.index()).unwrap()),
                    (1, ExecutionWord::atom(low.index()).unwrap()),
                    (2, ExecutionWord::small(29).unwrap()),
                    (3, ExecutionWord::small(11).unwrap()),
                ] {
                    assert_eq!(
                        source.resident_loader_field_word(object, field).unwrap(),
                        expected
                    );
                }
            })
            .unwrap();
    }
    owner.close();
}

#[test]
fn fused_ordered_atom_map_retains_imported_value_and_canonical_key_order() {
    let domain = Domain::new();
    let literal = EtfTerm::Tuple(vec![EtfTerm::SmallInteger(29)]);
    let cohort = domain
        .lease
        .activate_module_literal_image(
            &[ModuleLiteralInput::etf(&literal)],
            module_literal_activation_identity(),
            |atom| Ok::<_, core::convert::Infallible>(atom_registry::intern_atom(&atom)),
        )
        .unwrap();
    let prepared = PreparedTermBuildPlan::build(1, |builder, roots| {
        let addr = builder.existing(roots.get(0).unwrap())?;
        let family = builder.atom(Atom::known("inet"))?;
        let map = builder
            .ordered_atom_map(&[(Atom::known("addr"), addr), (Atom::known("family"), family)])?;
        builder.select_result(map)
    })
    .unwrap()
    .prepare_same_vm_module_literal_term_build(
        prepare_module_literal_batch(&cohort, &[0], &domain.lease),
        |atom| Ok::<_, core::convert::Infallible>(atom_registry::intern_atom(&atom)),
    )
    .unwrap();
    let mut owner = RegionSetOwner::build_empty(&domain.lease).unwrap();
    let commit = owner
        .install_prepared_same_vm_module_literal_term_build(
            &domain.lease,
            Box::new([]),
            prepared,
            RegionSetFragmentInstallVHeapBase::default(),
        )
        .unwrap();
    let pairs = resident_map_pairs(&owner, commit.exported_root);
    assert_eq!(pairs.len(), 2);
    for (index, name) in ["addr", "family"].into_iter().enumerate() {
        assert_eq!(
            pairs[index].0.decode().unwrap(),
            DecodedExecutionWord::Atom(atom_registry::intern_atom(&Atom::known(name)).index()),
        );
    }
    owner
        .with_owner_term_ref(pairs[0].1, |addr| {
            assert_eq!(addr.tuple_arity().unwrap(), Some(1));
            addr.with_tuple_element(0, |value| {
                assert_eq!(value.as_small(), Some(29));
            })
            .unwrap()
            .unwrap();
        })
        .unwrap();
    owner.close();
}

#[test]
fn fused_module_literal_build_preserves_alias_and_distinct_image_loci() {
    let domain = Domain::new();
    let equal = EtfTerm::Tuple(vec![EtfTerm::SmallInteger(41)]);
    let cohort = domain
        .lease
        .activate_module_literal_image(
            &[
                ModuleLiteralInput::etf(&equal),
                ModuleLiteralInput::etf(&equal),
            ],
            module_literal_activation_identity(),
            |atom| Ok::<_, core::convert::Infallible>(atom_registry::intern_atom(&atom)),
        )
        .unwrap();
    let alias = module_literal_enclosing_tuple_plan(2)
        .prepare_same_vm_module_literal_term_build(
            prepare_module_literal_batch(&cohort, &[0, 0], &domain.lease),
            |_| -> Result<AtomIndex, core::convert::Infallible> { unreachable!() },
        )
        .unwrap();
    let mut alias_owner = RegionSetOwner::build_empty(&domain.lease).unwrap();
    let alias_commit = alias_owner
        .install_prepared_same_vm_module_literal_term_build(
            &domain.lease,
            Box::new([]),
            alias,
            RegionSetFragmentInstallVHeapBase::default(),
        )
        .unwrap();
    let mut alias_left = ExecutionWord::nil();
    let mut alias_right = ExecutionWord::nil();
    assert!(
        alias_owner
            .project_owner_tuple_element_into(alias_commit.exported_root, 0, &mut alias_left,)
            .unwrap()
    );
    assert!(
        alias_owner
            .project_owner_tuple_element_into(alias_commit.exported_root, 1, &mut alias_right,)
            .unwrap()
    );
    assert_eq!(alias_left, alias_right);
    alias_owner.close();

    let distinct = module_literal_enclosing_tuple_plan(2)
        .prepare_same_vm_module_literal_term_build(
            prepare_module_literal_batch(&cohort, &[0, 1], &domain.lease),
            |_| -> Result<AtomIndex, core::convert::Infallible> { unreachable!() },
        )
        .unwrap();
    let mut distinct_owner = RegionSetOwner::build_empty(&domain.lease).unwrap();
    let distinct_commit = distinct_owner
        .install_prepared_same_vm_module_literal_term_build(
            &domain.lease,
            Box::new([]),
            distinct,
            RegionSetFragmentInstallVHeapBase::default(),
        )
        .unwrap();
    let mut distinct_left = ExecutionWord::nil();
    let mut distinct_right = ExecutionWord::nil();
    assert!(
        distinct_owner
            .project_owner_tuple_element_into(distinct_commit.exported_root, 0, &mut distinct_left,)
            .unwrap()
    );
    assert!(
            distinct_owner
                .project_owner_tuple_element_into(
                    distinct_commit.exported_root,
                    1,
                    &mut distinct_right,
                )
                .unwrap()
        );
    assert_ne!(distinct_left, distinct_right);
    distinct_owner
        .with_owner_term_ref_pair(distinct_left, distinct_right, |left, right| {
            assert!(left.exact_equal(&right).unwrap());
        })
        .unwrap();
    distinct_owner.close();
}

#[test]
fn module_literal_import_reuses_one_area_binding_across_transactions() {
    let domain = Domain::new();
    let first = EtfTerm::Tuple(vec![EtfTerm::Tuple(vec![EtfTerm::SmallInteger(41)])]);
    let second = EtfTerm::List {
        elements: vec![EtfTerm::SmallInteger(42)],
        tail: Box::new(EtfTerm::Nil),
    };
    let cohort = domain
        .lease
        .activate_module_literal_image(
            &[
                ModuleLiteralInput::etf(&first),
                ModuleLiteralInput::etf(&second),
            ],
            module_literal_activation_identity(),
            |atom| Ok::<_, core::convert::Infallible>(atom_registry::intern_atom(&atom)),
        )
        .unwrap();
    cohort.enable_literal_area_admission_for_test();
    let mut owner = RegionSetOwner::build_empty(&domain.lease).unwrap();
    let first_commit = owner
        .install_prepared_same_vm_module_literal_batch(
            &domain.lease,
            Box::new([]),
            prepare_module_literal_batch(&cohort, &[0], &domain.lease),
            RegionSetFragmentInstallVHeapBase::default(),
        )
        .unwrap();
    assert_eq!(first_commit.literal_area_admissions.len(), 1);
    let first_root = first_commit.exported_roots[0];
    let first_source = LiveB5Source::open(&owner).unwrap();
    assert_eq!(
        (0..first_source.descriptor.cold_len)
            .filter(|index| {
                first_source
                    .record_pointer(*index)
                    .is_ok_and(|(_, plan, _)| {
                        plan.kind == DescriptorRecordKind::ResidentLiteralArea
                    })
            })
            .count(),
        1,
        "the first import installs the area's only cold binding"
    );

    let second_commit = owner
        .install_prepared_same_vm_module_literal_batch(
            &domain.lease,
            Box::new([first_root]),
            prepare_module_literal_batch(&cohort, &[1], &domain.lease),
            RegionSetFragmentInstallVHeapBase::default(),
        )
        .unwrap();
    assert_eq!(second_commit.literal_area_admissions.len(), 1);
    let second_root = second_commit.exported_roots[0];
    let first_root = second_commit
        .rewritten_existing_roots
        .as_ref()
        .map_or(first_root, |roots| roots[0]);
    let source = LiveB5Source::open(&owner).unwrap();
    let area_bindings = (0..source.descriptor.cold_len)
        .filter(|index| {
            source
                .record_pointer(*index)
                .is_ok_and(|(_, plan, _)| plan.kind == DescriptorRecordKind::ResidentLiteralArea)
        })
        .count();
    assert_eq!(
        area_bindings, 1,
        "the second root reuses the live area slot"
    );
    let decode_area_reference = |word: ExecutionWord| match word.decode().unwrap() {
        DecodedExecutionWord::External(reference) => reference,
        _ => panic!("an imported module literal root keeps its area reference"),
    };
    let first_reference = decode_area_reference(first_root);
    let second_reference = decode_area_reference(second_root);
    assert_eq!(first_reference.kind(), ExternalKind::Boxed);
    assert_eq!(second_reference.kind(), ExternalKind::Cons);
    assert_eq!(first_reference.owner_slot(), second_reference.owner_slot());
    assert_ne!(
        first_reference.word_offset(),
        second_reference.word_offset()
    );
    owner
        .with_term_ref(&domain.lease, first_root, |term| {
            assert_eq!(term.tuple_arity().unwrap(), Some(1));
            term.with_tuple_element(0, |child| {
                assert_eq!(child.tuple_arity().unwrap(), Some(1));
                child
                    .with_tuple_element(0, |value| assert_eq!(value.as_small(), Some(41)))
                    .unwrap()
                    .unwrap();
            })
            .unwrap()
            .unwrap();
        })
        .unwrap();
    owner
        .with_term_ref(&domain.lease, second_root, |term| {
            term.with_cons(|head, tail| {
                assert_eq!(head.as_small(), Some(42));
                assert!(tail.is_nil());
            })
            .unwrap()
            .unwrap();
        })
        .unwrap();
    owner.close();
}

#[test]
fn fused_module_literal_build_rejects_foreign_vm_and_excess_roles() {
    let source = Domain::new();
    let literal = EtfTerm::Tuple(vec![EtfTerm::SmallInteger(47)]);
    let cohort = source
        .lease
        .activate_module_literal_image(
            &[ModuleLiteralInput::etf(&literal)],
            module_literal_activation_identity(),
            |atom| Ok::<_, core::convert::Infallible>(atom_registry::intern_atom(&atom)),
        )
        .unwrap();
    let destination = Domain::new();
    let foreign = cohort
        .select_role(&cohort.roles()[0])
        .expect("the role belongs to its activated cohort");
    let rejection = match crate::ActivatedModuleLiteralSelection::
            prepare_same_vm_process_module_literal_batch_import(
                vec![foreign],
                &destination.lease,
            )
        {
            Ok(_) => panic!("a foreign module literal must not prepare"),
            Err(rejection) => rejection,
        };
    assert!(matches!(
        rejection,
        ModuleLiteralValueBatchPreparationRejection::SourceVmMismatch
    ));

    let inline_cohort = destination
        .lease
        .activate_module_literal_image(
            &[
                ModuleLiteralInput::etf(&EtfTerm::SmallInteger(1)),
                ModuleLiteralInput::etf(&EtfTerm::SmallInteger(2)),
                ModuleLiteralInput::etf(&EtfTerm::SmallInteger(3)),
            ],
            module_literal_activation_identity(),
            |atom| Ok::<_, core::convert::Infallible>(atom_registry::intern_atom(&atom)),
        )
        .unwrap();
    let rejection = match module_literal_enclosing_tuple_plan(3)
        .prepare_same_vm_module_literal_term_build(
            prepare_module_literal_batch(&inline_cohort, &[0, 1, 2], &destination.lease),
            |_| -> Result<AtomIndex, core::convert::Infallible> { unreachable!() },
        ) {
        Ok(_) => panic!("three module-literal roles must not prepare"),
        Err(rejection) => rejection,
    };
    assert!(matches!(
        rejection,
        ModuleLiteralTermBuildPreparationRejection::LiteralRoleArity {
            maximum: 2,
            observed: 3,
        }
    ));
}

#[test]
fn fused_module_literal_build_faults_preserve_owner_roots_and_source() {
    for fault in [
        OwnedTermImportBatchFaultPoint::BeforeOutputScratch,
        OwnedTermImportBatchFaultPoint::BeforeSourceTransitScratch,
        OwnedTermImportBatchFaultPoint::BeforeSourceAdmission(1),
        OwnedTermImportBatchFaultPoint::AfterSourcePlan(1),
        OwnedTermImportBatchFaultPoint::AfterCumulativeLayout,
        OwnedTermImportBatchFaultPoint::Copy(FragmentHeapCopyFaultPoint::AfterCandidateValidation),
        OwnedTermImportBatchFaultPoint::Copy(FragmentHeapCopyFaultPoint::BeforeSwap),
    ] {
        let domain = Domain::new();
        let literal = EtfTerm::Tuple(vec![EtfTerm::SmallInteger(53)]);
        let cohort = domain
            .lease
            .activate_module_literal_image(
                &[ModuleLiteralInput::etf(&literal)],
                module_literal_activation_identity(),
                |atom| Ok::<_, core::convert::Infallible>(atom_registry::intern_atom(&atom)),
            )
            .unwrap();
        let expected_pid = domain.vm.mint_pid(101, 3).unwrap();
        let expected_ref = domain.vm.mint_ref_words(&[103, 107]).unwrap();
        let expected_port = domain.vm.mint_port((1_u64 << 60) - 1).unwrap();
        let (expected_resource, close_calls, drops) = resource_fixture(None);
        let resource_survivor = expected_resource.clone();
        let prepared = module_literal_identity_enclosing_tuple_plan(
            expected_pid.clone(),
            expected_ref.clone(),
            expected_port.clone(),
            expected_resource,
        )
        .prepare_same_vm_module_literal_term_build(
            prepare_module_literal_batch(&cohort, &[0], &domain.lease),
            |_| -> Result<AtomIndex, core::convert::Infallible> { unreachable!() },
        )
        .unwrap();
        let mut owner = RegionSetOwner::build(&domain.lease, inhabited_input()).unwrap();
        let existing = owner
            .direct_execution_word_for_test(DirectSpace::Young, 0, DirectKind::Boxed)
            .unwrap();
        let before = owner_projection_state(&owner);
        let failure = owner
            .install_prepared_same_vm_module_literal_term_build_with_fault(
                &domain.lease,
                Box::new([existing]),
                prepared,
                RegionSetFragmentInstallVHeapBase {
                    young_binary_words: 13,
                    old_binary_words: 17,
                },
                fault,
            )
            .unwrap_err();
        assert!(!failure.retirement_incident);
        assert_eq!(owner_projection_state(&owner), before);
        let identity = owner.root_scan_identity(&domain.lease).unwrap();
        owner
            .shallow_validate_root_word(&identity, existing)
            .unwrap();

        let survivor = module_literal_identity_enclosing_tuple_plan(
            expected_pid.clone(),
            expected_ref.clone(),
            expected_port.clone(),
            resource_survivor.clone(),
        )
        .prepare_same_vm_module_literal_term_build(
            prepare_module_literal_batch(&cohort, &[0], &domain.lease),
            |_| -> Result<AtomIndex, core::convert::Infallible> { unreachable!() },
        )
        .unwrap();
        let committed = owner
            .install_prepared_same_vm_module_literal_term_build(
                &domain.lease,
                Box::new([existing]),
                survivor,
                RegionSetFragmentInstallVHeapBase {
                    young_binary_words: 13,
                    old_binary_words: 17,
                },
            )
            .unwrap();
        assert_eq!(committed.report.replacement_young_binary_words, 13);
        assert_eq!(committed.report.replacement_old_binary_words, 17);
        let mut imported_pid = ExecutionWord::nil();
        assert!(
            owner
                .project_owner_tuple_element_into(committed.exported_root, 1, &mut imported_pid,)
                .unwrap()
        );
        assert_resident_pid(&owner, imported_pid, &expected_pid);
        let mut imported_ref = ExecutionWord::nil();
        let mut imported_port = ExecutionWord::nil();
        let mut imported_resource = ExecutionWord::nil();
        owner
            .project_owner_tuple_element_into(committed.exported_root, 2, &mut imported_ref)
            .unwrap();
        owner
            .project_owner_tuple_element_into(committed.exported_root, 3, &mut imported_port)
            .unwrap();
        owner
            .project_owner_tuple_element_into(committed.exported_root, 4, &mut imported_resource)
            .unwrap();
        assert_resident_ref(&owner, imported_ref, &expected_ref);
        assert_resident_port(&owner, imported_port, &expected_port);
        assert_resident_resource(&owner, imported_resource, &resource_survivor);
        assert_eq!(close_calls.load(Ordering::SeqCst), 0);
        assert_eq!(drops.load(Ordering::SeqCst), 0);
        owner.close();
        assert_eq!(close_calls.load(Ordering::SeqCst), 0);
        assert_eq!(drops.load(Ordering::SeqCst), 0);
        drop(resource_survivor);
        assert_eq!(drops.load(Ordering::SeqCst), 1);
    }
}

#[test]
fn fitting_cold_literal_cohort_uses_vacancies_and_preserves_compound_aliases() {
    use core::convert::Infallible;

    let domain = Domain::new();
    let literal = EtfTerm::Tuple(vec![
        EtfTerm::Float(erly_etf::EtfFloat::try_from(1.25).unwrap()),
        EtfTerm::BigInt(erly_etf::BigInt {
            sign: erly_etf::Sign::Positive,
            digits: vec![0x17; 16],
        }),
        EtfTerm::Map(vec![(EtfTerm::SmallInteger(5), EtfTerm::SmallInteger(7))]),
    ]);
    let cohort = domain
        .lease
        .activate_module_literal_image(
            &[ModuleLiteralInput::etf(&literal)],
            module_literal_activation_identity(),
            |atom| Ok::<_, Infallible>(atom_registry::intern_atom(&atom)),
        )
        .unwrap();
    let mut sender = RegionSetOwner::build_empty(&domain.lease).unwrap();
    let imported = sender
        .install_prepared_same_vm_module_literal_batch(
            &domain.lease,
            Box::new([]),
            prepare_module_literal_batch(&cohort, &[0], &domain.lease),
            RegionSetFragmentInstallVHeapBase::default(),
        )
        .unwrap();
    let parent = imported.exported_roots[0];
    let mut scalar = ExecutionWord::nil();
    sender
        .project_owner_tuple_element_into(parent, 0, &mut scalar)
        .unwrap();
    // New persistent values use the owning-copy purpose so these independent
    // roots do not carry the module literal's source identity.
    let mut sources = Vec::new();
    for root in [scalar, parent] {
        let mut session = sender
            .start_persistent_term_root_batch_detach(&domain.lease, vec![root])
            .unwrap();
        while step_fragment_detach_session_for_test(&sender, &domain.lease, &mut session) {}
        let detached = sender
            .finish_fragment_root_batch_detach(&domain.lease, &mut session)
            .result
            .unwrap();
        assert_eq!(
            detached
                .report
                .literal_origin_metadata_requested_allocations,
            0
        );
        sources.push(
            detached
                .fragment
                .into_owned_roots()
                .unwrap()
                .into_terms()
                .next()
                .unwrap(),
        );
    }
    sender.close();
    let owner = RegionSetOwner::build(
        &domain.lease,
        FreshB5Input {
            young: direct_input_with_capacity(2, 128, DirectStartShape::Cons),
            old: FreshDirectInput::empty(),
            resident_descriptors: vec![
                Some(cold_integer(2)),
                Some(cold_integer(3)),
                Some(cold_integer(4)),
            ]
            .into_boxed_slice(),
            descriptor_capacity: 3,
        },
    )
    .unwrap();
    let retained = owner
        .direct_execution_word_for_test(DirectSpace::Young, 0, DirectKind::Cons)
        .unwrap();
    let collected = owner
        .collect_stopped_for(
            &domain.lease,
            Box::new([retained]),
            B5CollectionMode::Minor,
            None,
        )
        .ok()
        .unwrap();
    let mut owner = collected.owner;
    let retained = collected.roots[0];
    assert_eq!(
        LiveB5Source::open(&owner)
            .unwrap()
            .core
            .free_cold_slots
            .len(),
        3
    );
    let backing_state = owner_projection_state(&owner);
    let backing = backing_state.backing_identity;
    let mut results = vec![retained];
    let young_words_before = owner.heap_word_observation().young_words;
    let prepared = PreparedTermBuildPlan::build(2, |builder, roots| {
        let scalar = builder.existing(roots.get(0).unwrap())?;
        let parent = builder.existing(roots.get(1).unwrap())?;
        let result = builder.tuple(&[scalar, parent])?;
        builder.select_result(result)
    })
    .unwrap()
    .prepare_same_vm_owned_term_term_build(sources.clone(), |atom| {
        Ok::<_, Infallible>(atom_registry::intern_atom(&atom))
    })
    .unwrap();
    let commit = owner
        .install_prepared_same_vm_owned_term_term_build(
            &domain.lease,
            results.clone().into_boxed_slice(),
            prepared,
            RegionSetFragmentInstallVHeapBase::default(),
        )
        .unwrap();
    let after_state = owner_projection_state(&owner);
    assert_eq!(
        b5_families::physical_identity(&owner),
        backing,
        "the reserved cold cohort fits without moving its B5 backing; requested bytes {} -> {}",
        backing_state.requested_bytes,
        after_state.requested_bytes
    );
    assert_eq!(commit.rewritten_existing_roots.as_ref(), results.as_slice());
    let mut selected_scalar = ExecutionWord::nil();
    let mut selected_parent = ExecutionWord::nil();
    owner
        .project_owner_tuple_element_into(commit.exported_root, 0, &mut selected_scalar)
        .unwrap();
    owner
        .project_owner_tuple_element_into(commit.exported_root, 1, &mut selected_parent)
        .unwrap();
    let mut child = ExecutionWord::nil();
    owner
        .project_owner_tuple_element_into(selected_parent, 0, &mut child)
        .unwrap();
    assert_ne!(selected_scalar, child);
    owner
        .with_owner_term_ref(selected_scalar, |term| {
            assert_eq!(term.exact_f64().unwrap(), Some(1.25))
        })
        .unwrap();
    owner
        .with_owner_term_ref(child, |term| {
            assert_eq!(term.exact_f64().unwrap(), Some(1.25))
        })
        .unwrap();
    let nested_map = owner
        .with_owner_term_ref(selected_parent, |parent| {
            parent.tuple_element_word(2).unwrap().unwrap()
        })
        .unwrap();
    assert!(matches!(
        checked_map_root_kind(&owner, nested_map),
        DirectMapAllocationKind::FlatMap { pair_count: 1 }
    ));
    let header = owner.live_header().unwrap();
    assert_eq!(header.descriptor.cold_len, 3);
    assert_eq!(header.free_cold_slots.len(), 3);
    results.push(commit.exported_root);
    assert_heap_stock_matches_census(&owner);
    // The two separately detached float roots each contribute two
    // semantic words, and the 16-byte magnitude occupies two limbs plus
    // its header. The import receipt includes these numeric leaves alongside
    // the four-word parent tuple and six-word single-entry map.
    let imported_numeric_semantic_words =
        2 * super::FLOAT_HEAP_WORDS + super::normalized_bigint_heap_words(2).unwrap();
    assert_eq!(imported_numeric_semantic_words, 7);
    assert_eq!(
        commit.report.imported_allocation_words,
        4 + 6 + imported_numeric_semantic_words,
        "the import receipt includes each numeric leaf exactly once"
    );
    assert_eq!(
        owner.heap_word_observation().young_words,
        young_words_before + commit.report.imported_allocation_words + commit.constructed_words,
        "the owner census includes imported numeric semantic words"
    );
    let collected = owner
        .collect_stopped(results.into_boxed_slice())
        .ok()
        .unwrap();
    assert_heap_stock_matches_census(&collected.owner);
    collected.owner.close();
}

#[test]
fn fitting_ets_row_build_reuses_vacant_imported_and_generated_cold_slots() {
    use core::convert::Infallible;

    let domain = Domain::new();
    let base = RegionSetFragmentInstallVHeapBase {
        young_binary_words: 11,
        old_binary_words: 13,
    };
    let pid = Pid::external(erly_symbols::Pid::new(
        Atom::known("imported-cold@copy.test"),
        17,
        19,
        31,
    ));
    let integer = (NumBigInt::from(1_u8) << 100_u32) + NumBigInt::from(23_u8);
    let mut sender = RegionSetOwner::build_empty(&domain.lease).unwrap();
    let row = PreparedTermBuildPlan::build(0, |builder, _| {
        let pid = builder.pid(pid.clone())?;
        let float = builder.float(-1.25)?;
        let integer = builder.bigint(integer.clone())?;
        let row = builder.tuple(&[pid, float, integer, integer])?;
        builder.select_result(row)
    })
    .unwrap()
    .prepare_same_vm_process_term_build(
        |_| -> Result<AtomIndex, Infallible> { unreachable!() },
        TermBuildRootMap::from_complete_inventory_ordinals(0, Box::new([])).unwrap(),
    )
    .unwrap();
    let row = sender
        .install_prepared_term_build(&domain.lease, Box::new([]), base, row)
        .unwrap()
        .exported_root;
    let row = sender
        .detach_fragment_root_batch_for_test(&domain.lease, &[row])
        .result
        .unwrap()
        .fragment
        .into_owned_roots()
        .unwrap()
        .into_terms()
        .next()
        .unwrap();

    let generated_pid = Pid::external(erly_symbols::Pid::new(
        Atom::known("generated-cold@copy.test"),
        71,
        3,
        31,
    ));
    for generated_pid_present in [false, true] {
        let owner = RegionSetOwner::build(
            &domain.lease,
            FreshB5Input {
                young: direct_input_with_capacity(2, 128, DirectStartShape::Cons),
                old: FreshDirectInput::empty(),
                resident_descriptors: vec![
                    Some(cold_integer(1)),
                    Some(cold_integer(2)),
                    Some(cold_integer(3)),
                ]
                .into_boxed_slice(),
                descriptor_capacity: 4,
            },
        )
        .unwrap();
        let retained = owner
            .direct_execution_word_for_test(DirectSpace::Young, 0, DirectKind::Cons)
            .unwrap();
        let stale = owner
            .descriptor_reference(NonZeroU32::new(1).unwrap())
            .unwrap();
        let collected = owner
            .collect_stopped_for(
                &domain.lease,
                Box::new([retained]),
                B5CollectionMode::Minor,
                None,
            )
            .ok()
            .unwrap();
        let mut owner = collected.owner;
        let retained = collected.roots[0];
        let before_backing = b5_families::physical_identity(&owner);
        let before_identity = owner.owner_identity().unwrap();
        let before_descriptor = LiveB5Source::open(&owner).unwrap().descriptor;
        assert_eq!(
            LiveB5Source::open(&owner)
                .unwrap()
                .core
                .free_cold_slots
                .len(),
            3
        );
        let scalar = PreparedTermBuildPlan::build(1, |builder, roots| {
            let value = builder.existing(roots.get(0).unwrap())?;
            builder.select_result(value)
        })
        .unwrap()
        .prepare_same_vm_owned_term_term_build(
            vec![OwnedTerm::portable_small(31).unwrap()],
            |_| -> Result<AtomIndex, Infallible> { unreachable!() },
        )
        .unwrap();
        let scalar = owner
            .install_prepared_same_vm_owned_term_term_build(
                &domain.lease,
                Box::new([retained]),
                scalar,
                base,
            )
            .unwrap();
        assert_eq!(scalar.exported_root, ExecutionWord::small(31).unwrap());
        assert_eq!(b5_families::physical_identity(&owner), before_backing);
        assert_eq!(owner.owner_identity().unwrap(), before_identity);
        assert_eq!(
            LiveB5Source::open(&owner).unwrap().descriptor,
            before_descriptor
        );
        let prepared = PreparedTermBuildPlan::build(1, |builder, roots| {
            let row = builder.existing(roots.get(0).unwrap())?;
            let item = if generated_pid_present {
                let value = builder.pid(generated_pid.clone())?;
                builder.tuple(&[row, value])?
            } else {
                row
            };
            let nil = builder.nil()?;
            let result = builder.cons(item, nil)?;
            builder.select_result(result)
        })
        .unwrap()
        .prepare_same_vm_owned_term_term_build(vec![row.clone()], |atom| {
            Ok::<_, Infallible>(atom_registry::intern_atom(&atom))
        })
        .unwrap();
        let commit = owner
            .install_prepared_same_vm_owned_term_term_build(
                &domain.lease,
                Box::new([retained]),
                prepared,
                base,
            )
            .unwrap();
        let after = owner_projection_state(&owner);
        assert_eq!(b5_families::physical_identity(&owner), before_backing);
        assert_eq!(owner.owner_identity().unwrap(), before_identity);
        assert_eq!(commit.rewritten_existing_roots.as_ref(), &[retained]);
        assert_eq!(commit.report.replacement_young_binary_words, 11);
        assert_eq!(commit.report.replacement_old_binary_words, 13);
        assert_eq!(
            LiveB5Source::open(&owner)
                .unwrap()
                .core
                .free_cold_slots
                .len(),
            2 - usize::from(generated_pid_present)
        );
        assert_eq!(after.descriptor.cold_len, 3);
        assert!(matches!(
            owner.project_descriptor(stale),
            Err(B5ProjectionRejection::SlotGenerationMismatch { .. }
                | B5ProjectionRejection::ScopeEpochMismatch { .. })
        ));
        let mut cursor = commit.exported_root;
        let mut item = ExecutionWord::nil();
        assert_eq!(
            owner
                .project_owner_list_cell_into(&mut cursor, &mut item)
                .unwrap(),
            RegionSetResidentListCell::Cons
        );
        assert_eq!(cursor, ExecutionWord::nil());
        if generated_pid_present {
            let mut value = ExecutionWord::nil();
            owner
                .project_owner_tuple_element_into(item, 1, &mut value)
                .unwrap();
            owner
                .with_owner_term_ref(value, |term| {
                    assert_eq!(
                        term.with_pid(Clone::clone).unwrap(),
                        Some(generated_pid.clone())
                    )
                })
                .unwrap();
            let mut row = ExecutionWord::nil();
            owner
                .project_owner_tuple_element_into(item, 0, &mut row)
                .unwrap();
            item = row;
        }
        let mut fields = [ExecutionWord::nil(); 4];
        for (index, field) in fields.iter_mut().enumerate() {
            owner
                .project_owner_tuple_element_into(item, index, field)
                .unwrap();
        }
        assert_eq!(fields[2], fields[3]);
        owner
            .with_owner_term_ref(fields[0], |term| {
                assert_eq!(term.with_pid(Clone::clone).unwrap(), Some(pid.clone()))
            })
            .unwrap();
        owner
            .with_owner_term_ref(fields[1], |term| {
                assert_eq!(term.exact_f64().unwrap(), Some(-1.25))
            })
            .unwrap();
        owner
            .with_owner_term_ref(fields[2], |term| {
                assert_exact_integer(term, integer.clone())
            })
            .unwrap();
        assert_heap_stock_matches_census(&owner);
        owner.close();
    }
    sender.close();
}

#[test]
fn fused_flat_map_remaps_generated_key_and_value_into_reused_cold_slots() {
    use core::convert::Infallible;

    let domain = Domain::new();
    let mut sender = RegionSetOwner::build_empty(&domain.lease).unwrap();
    let imported_plan = PreparedTermBuildPlan::build(0, |builder, _| {
        let imported = builder.pid(Pid::external(erly_symbols::Pid::new(
            Atom::known("imported-cold@copy.test"),
            1,
            0,
            31,
        )))?;
        builder.select_result(imported)
    })
    .unwrap()
    .prepare_same_vm_process_term_build(
        |_| -> Result<AtomIndex, Infallible> { unreachable!() },
        TermBuildRootMap::from_complete_inventory_ordinals(0, Box::new([])).unwrap(),
    )
    .unwrap();
    let imported = sender
        .install_prepared_term_build(
            &domain.lease,
            Box::new([]),
            RegionSetFragmentInstallVHeapBase::default(),
            imported_plan,
        )
        .unwrap()
        .exported_root;
    let imported = sender
        .detach_fragment_root_batch_for_test(&domain.lease, &[imported])
        .result
        .unwrap()
        .fragment
        .into_owned_roots()
        .unwrap()
        .into_terms()
        .next()
        .unwrap();

    let owner = RegionSetOwner::build(
        &domain.lease,
        FreshB5Input {
            young: direct_input_with_capacity(2, 128, DirectStartShape::Cons),
            old: FreshDirectInput::empty(),
            resident_descriptors: vec![
                Some(cold_integer(1)),
                Some(cold_integer(2)),
                Some(cold_integer(3)),
            ]
            .into_boxed_slice(),
            descriptor_capacity: 4,
        },
    )
    .unwrap();
    let retained = owner
        .direct_execution_word_for_test(DirectSpace::Young, 0, DirectKind::Cons)
        .unwrap();
    let collected = owner
        .collect_stopped_for(
            &domain.lease,
            Box::new([retained]),
            B5CollectionMode::Minor,
            None,
        )
        .ok()
        .unwrap();
    let mut owner = collected.owner;
    let retained = collected.roots[0];
    assert_eq!(owner.live_header().unwrap().free_cold_slots.len(), 3);
    let before_identity = owner.owner_identity().unwrap();

    let key_pid = Pid::external(erly_symbols::Pid::new(
        Atom::known("generated-cold@copy.test"),
        7,
        0,
        31,
    ));
    let value_pid = Pid::external(erly_symbols::Pid::new(
        Atom::known("generated-cold@copy.test"),
        8,
        0,
        31,
    ));
    let plan = PreparedTermBuildPlan::build(1, |builder, roots| {
        let imported = builder.existing(roots.get(0).unwrap())?;
        let key = builder.pid(key_pid.clone())?;
        let value = builder.pid(value_pid.clone())?;
        let map = builder.singleton_map(key, value)?;
        let result = builder.tuple(&[imported, map])?;
        builder.select_result(result)
    })
    .unwrap()
    .prepare_same_vm_owned_term_term_build(vec![imported], |atom| {
        Ok::<_, Infallible>(atom_registry::intern_atom(&atom))
    })
    .unwrap();
    let commit = owner
        .install_prepared_same_vm_owned_term_term_build(
            &domain.lease,
            Box::new([retained]),
            plan,
            RegionSetFragmentInstallVHeapBase::default(),
        )
        .unwrap();
    assert_eq!(owner.owner_identity().unwrap(), before_identity);
    assert_eq!(owner.live_header().unwrap().descriptor.cold_len, 3);
    assert!(owner.live_header().unwrap().free_cold_slots.is_empty());
    let mut map = ExecutionWord::nil();
    owner
        .project_owner_tuple_element_into(commit.exported_root, 1, &mut map)
        .unwrap();
    assert_eq!(
        checked_map_root_kind(&owner, map),
        DirectMapAllocationKind::FlatMap { pair_count: 1 }
    );
    owner
        .with_owner_term_ref(map, |term| {
            assert_eq!(
                term.visit_map_entries(|key, value| {
                    assert_eq!(key.with_pid(Clone::clone).unwrap(), Some(key_pid.clone()));
                    assert_eq!(
                        value.with_pid(Clone::clone).unwrap(),
                        Some(value_pid.clone())
                    );
                    true
                })
                .unwrap(),
                Some(1)
            );
        })
        .unwrap();
    let collected = owner
        .collect_stopped_for(
            &domain.lease,
            Box::new([commit.exported_root]),
            B5CollectionMode::Minor,
            None,
        )
        .ok()
        .unwrap();
    let owner = collected.owner;
    assert_heap_stock_matches_census(&owner);
    owner.close();
    sender.close();
}

#[test]
fn fitting_imported_term_build_preserves_owner_and_compound_aliases() {
    use core::convert::Infallible;
    let domain = Domain::new();
    let fragments = HamtFragmentDomain::new(&domain.vm);
    let value = fragments
        .sealed_tuple(&[41])
        .0
        .into_owned_roots()
        .unwrap()
        .into_terms()
        .next()
        .unwrap();
    let prepared = PreparedTermBuildPlan::build(2, |builder, roots| {
        let first = builder.existing(roots.get(0).unwrap())?;
        let alias = builder.existing(roots.get(1).unwrap())?;
        let tuple = builder.tuple(&[first, alias])?;
        builder.select_result(tuple)
    })
    .unwrap()
    .prepare_same_vm_owned_term_term_build(vec![value.clone(), value], |atom| {
        Ok::<_, Infallible>(atom_registry::intern_atom(&atom))
    })
    .unwrap();
    let mut owner = RegionSetOwner::build(&domain.lease, inhabited_input()).unwrap();
    let retained = owner
        .direct_execution_word_for_test(DirectSpace::Young, 0, DirectKind::Boxed)
        .unwrap();
    let grown = owner
        .grow_stopped_inner(
            Some(&domain.lease),
            Box::new([retained]),
            B5Growth {
                young_capacity: 128,
                old_capacity: 128,
                cold_capacity: 16,
            },
            RelocationFaultSelector::default(),
        )
        .unwrap_or_else(|failure| panic!("import reserve: {:?}", failure.rejection));
    owner = grown.owner;
    let retained = grown.roots[0];
    let before = owner_projection_state(&owner);
    let commit = owner
        .install_prepared_same_vm_owned_term_term_build(
            &domain.lease,
            Box::new([retained]),
            prepared,
            RegionSetFragmentInstallVHeapBase {
                young_binary_words: 11,
                old_binary_words: 13,
            },
        )
        .unwrap();
    assert_eq!(
        owner_projection_state(&owner).base_address,
        before.base_address
    );
    assert_eq!(commit.rewritten_existing_roots.as_ref(), &[retained]);
    assert_eq!(commit.report.imported_young_binary_words, 0);
    assert_eq!(commit.report.replacement_young_binary_words, 11);
    assert_eq!(commit.report.replacement_old_binary_words, 13);
    let mut first = ExecutionWord::nil();
    let mut alias = ExecutionWord::nil();
    assert!(
        owner
            .project_owner_tuple_element_into(commit.exported_root, 0, &mut first)
            .unwrap()
    );
    assert!(
        owner
            .project_owner_tuple_element_into(commit.exported_root, 1, &mut alias)
            .unwrap()
    );
    assert_eq!(first, alias);
    owner
        .with_owner_term_ref(first, |term| {
            assert_eq!(term.tuple_arity().unwrap(), Some(1));
            term.with_tuple_element(0, |field| assert_eq!(field.as_small(), Some(41)))
                .unwrap()
                .unwrap();
        })
        .unwrap();
    owner.close();
}

#[test]
fn fitting_imported_flat_map_pid_and_resource_share_reserved_cold_seats() {
    use core::convert::Infallible;

    let domain = Domain::new();
    let fragments = HamtFragmentDomain::new(&domain.vm);
    let (fragment, _probe) = fragments.sealed_flat_map(&[(11, 17)]);
    let imported = fragment
        .into_owned_roots()
        .unwrap()
        .into_terms()
        .next()
        .unwrap();
    let pid = domain.vm.mint_pid(131, 17).unwrap();
    let (resource, close_calls, drops) = resource_fixture(None);
    let resource_survivor = resource.clone();
    let build_plan = |imported: crate::OwnedTerm, resource: ResourceRef| {
        PreparedTermBuildPlan::build(1, |builder, roots| {
            let imported = builder.existing(roots.get(0).unwrap())?;
            let key = builder.atom(Atom::known("owner"))?;
            let map = builder.singleton_map(key, imported)?;
            let pid = builder.pid(pid.clone())?;
            let resource = builder.resource(resource)?;
            let result = builder.tuple(&[map, pid, resource])?;
            builder.select_result(result)
        })
        .unwrap()
        .prepare_same_vm_owned_term_term_build(vec![imported], |atom| {
            Ok::<_, Infallible>(atom_registry::intern_atom(&atom))
        })
        .unwrap()
    };
    let reserve_owner = || {
        let owner = RegionSetOwner::build(&domain.lease, inhabited_input()).unwrap();
        let retained = owner
            .direct_execution_word_for_test(DirectSpace::Young, 0, DirectKind::Boxed)
            .unwrap();
        let grown = owner
            .grow_stopped_inner(
                Some(&domain.lease),
                Box::new([retained]),
                B5Growth {
                    young_capacity: 128,
                    old_capacity: 128,
                    cold_capacity: 16,
                },
                RelocationFaultSelector::default(),
            )
            .unwrap_or_else(|failure| panic!("import reserve: {:?}", failure.rejection));
        (grown.owner, grown.roots[0])
    };
    let prepared = build_plan(imported, resource);
    let (mut owner, retained) = reserve_owner();
    let before = owner_projection_state(&owner);
    let commit = owner
        .install_prepared_same_vm_owned_term_term_build(
            &domain.lease,
            Box::new([retained]),
            prepared,
            RegionSetFragmentInstallVHeapBase::default(),
        )
        .unwrap();
    let after = owner_projection_state(&owner);
    assert_eq!(after.base_address, before.base_address);
    // The imported FlatMap, generated singleton map, and enclosing tuple use
    // 6, 6, and 4 direct words. Only the resource uses a cold record.
    assert_eq!(after.descriptor.young_len, before.descriptor.young_len + 16);
    assert_eq!(after.descriptor.cold_len, before.descriptor.cold_len + 1);
    assert_eq!(commit.rewritten_existing_roots.as_ref(), &[retained]);
    let identity = owner.root_scan_identity(&domain.lease).unwrap();
    owner
        .shallow_validate_root_word(&identity, retained)
        .unwrap();

    let first_new_slot = before.descriptor.cold_len + 1;
    let kinds: Vec<_> = (first_new_slot..=first_new_slot)
        .map(|slot| {
            owner
                .descriptor_reference(NonZeroU32::new(slot as u32).unwrap())
                .unwrap()
                .kind
        })
        .collect();
    assert_eq!(kinds, [DescriptorRecordKind::ResidentResource,]);

    let mut generated_map = ExecutionWord::nil();
    let mut built_pid = ExecutionWord::nil();
    let mut built_resource = ExecutionWord::nil();
    for (index, output) in [&mut generated_map, &mut built_pid, &mut built_resource]
        .into_iter()
        .enumerate()
    {
        assert!(
            owner
                .project_owner_tuple_element_into(commit.exported_root, index, output)
                .unwrap()
        );
    }
    owner
        .with_owner_term_ref(generated_map, |term| {
            assert_eq!(term.class().unwrap(), LexicalTermClass::Map { pairs: 1 });
            let mut nested_map = ExecutionWord::nil();
            assert_eq!(
                term.bounded_map_pairs(2, 2).unwrap(),
                RegionSetBoundedMapProjection::Pairs(vec![(
                    crate::LexicalBoundedMapField::Atom(Atom::known("owner")),
                    crate::LexicalBoundedMapField::Other,
                )])
            );
            assert_eq!(
                term.visit_map_entries(|_, value| {
                    nested_map = value.word;
                    true
                })
                .unwrap(),
                Some(1)
            );
            assert_eq!(
                checked_map_root_kind(&owner, generated_map),
                DirectMapAllocationKind::FlatMap { pair_count: 1 }
            );
            assert_eq!(
                checked_map_root_kind(&owner, nested_map),
                DirectMapAllocationKind::FlatMap { pair_count: 1 }
            );
            assert_eq!(
                super::resident_map_pairs(&owner, nested_map),
                [(
                    ExecutionWord::small(11).unwrap(),
                    ExecutionWord::small(17).unwrap()
                )]
            );
        })
        .unwrap();
    assert_resident_pid(&owner, built_pid, &pid);
    assert_resident_resource(&owner, built_resource, &resource_survivor);
    assert_eq!(close_calls.load(Ordering::SeqCst), 0);
    assert_eq!(drops.load(Ordering::SeqCst), 0);
    owner.close();
    assert_eq!(close_calls.load(Ordering::SeqCst), 0);
    assert_eq!(drops.load(Ordering::SeqCst), 0);
    drop(resource_survivor);
    assert_eq!(drops.load(Ordering::SeqCst), 1);

    let panic_payload_drops = Arc::new(AtomicUsize::new(0));
    let (resource, close_calls, drops) = resource_fixture(Some(Arc::clone(&panic_payload_drops)));
    let (fragment, _probe) = fragments.sealed_flat_map(&[(19, 23)]);
    let imported = fragment
        .into_owned_roots()
        .unwrap()
        .into_terms()
        .next()
        .unwrap();
    let prepared = build_plan(imported, resource);
    let (mut owner, retained) = reserve_owner();
    let before = owner_projection_state(&owner);
    reset_test_lifecycle();
    // BeforeSwap rejects the prepared replacement candidate. Candidate
    // retirement contains the resource destructor panic while preserving
    // the live source owner and its retained root.
    let failure = owner
        .install_prepared_same_vm_owned_term_term_build_with_fault(
            &domain.lease,
            Box::new([retained]),
            prepared,
            RegionSetFragmentInstallVHeapBase::default(),
            OwnedTermImportBatchFaultPoint::Copy(FragmentHeapCopyFaultPoint::BeforeSwap),
        )
        .unwrap_err();
    assert_eq!(
        failure.rejection,
        RegionSetFragmentInstallRejection::PreparationPanicked
    );
    assert_eq!(owner_projection_state(&owner), before);
    let identity = owner.root_scan_identity(&domain.lease).unwrap();
    owner
        .shallow_validate_root_word(&identity, retained)
        .unwrap();
    assert_eq!(drops.load(Ordering::SeqCst), 1);
    assert_eq!(panic_payload_drops.load(Ordering::SeqCst), 0);
    assert_eq!(close_calls.load(Ordering::SeqCst), 0);
    owner.close();
}

#[test]
fn fused_owned_term_build_supports_zero_one_and_multi_compound_root_envelopes() {
    use core::convert::Infallible;

    let domain = Domain::new();
    let sender = domain.vm.mint_pid(107, 5).unwrap();
    let inline = owned_term_exit_envelope_plan(3, sender.clone())
        .prepare_same_vm_owned_term_term_build(
            vec![
                OwnedTerm::portable_atom(Atom::known("normal")),
                OwnedTerm::portable_small(17).unwrap(),
                OwnedTerm::portable_nil(),
            ],
            |atom| Ok::<_, Infallible>(atom_registry::intern_atom(&atom)),
        )
        .unwrap();
    let mut inline_owner = RegionSetOwner::build_empty(&domain.lease).unwrap();
    let inline_commit = inline_owner
        .install_prepared_same_vm_owned_term_term_build(
            &domain.lease,
            Box::new([]),
            inline,
            RegionSetFragmentInstallVHeapBase {
                young_binary_words: 11,
                old_binary_words: 13,
            },
        )
        .unwrap();
    assert_eq!(inline_commit.report.exported_roots, 0);
    assert_eq!(inline_commit.report.imported_young_binary_words, 0);
    assert_eq!(inline_commit.report.replacement_young_binary_words, 11);
    assert_eq!(inline_commit.report.replacement_old_binary_words, 13);
    inline_owner
        .with_owner_term_ref(inline_commit.exported_root, |envelope| {
            assert_eq!(envelope.tuple_arity().unwrap(), Some(5));
            envelope
                .with_tuple_element(2, |reason| {
                    assert_eq!(reason.as_atom().unwrap().unwrap().as_str(), "normal");
                })
                .unwrap()
                .unwrap();
            envelope
                .with_tuple_element(3, |small| assert_eq!(small.as_small(), Some(17)))
                .unwrap()
                .unwrap();
            envelope
                .with_tuple_element(4, |nil| assert!(nil.is_nil()))
                .unwrap()
                .unwrap();
        })
        .unwrap();
    inline_owner.close();

    let fragments = HamtFragmentDomain::new(&domain.vm);
    let one = fragments
        .sealed_tuple(&[41])
        .0
        .into_owned_roots()
        .unwrap()
        .into_terms()
        .next()
        .unwrap();
    let one = owned_term_exit_envelope_plan(1, sender.clone())
        .prepare_same_vm_owned_term_term_build(vec![one], |atom| {
            Ok::<_, Infallible>(atom_registry::intern_atom(&atom))
        })
        .unwrap();
    let mut one_owner = RegionSetOwner::build_empty(&domain.lease).unwrap();
    let one_commit = one_owner
        .install_prepared_same_vm_owned_term_term_build(
            &domain.lease,
            Box::new([]),
            one,
            RegionSetFragmentInstallVHeapBase::default(),
        )
        .unwrap();
    assert_eq!(one_commit.report.exported_roots, 1);
    one_owner.close();

    let first = fragments
        .sealed_tuple(&[61])
        .0
        .into_owned_roots()
        .unwrap()
        .into_terms()
        .next()
        .unwrap();
    let first_alias = first.clone();
    let second = fragments
        .sealed_tuple(&[67])
        .0
        .into_owned_roots()
        .unwrap()
        .into_terms()
        .next()
        .unwrap();
    let lifecycle_before = fragments.fragment_domain.lifecycle_snapshot();
    let prepared = owned_term_exit_envelope_plan(4, sender.clone())
        .prepare_same_vm_owned_term_term_build(
            vec![
                OwnedTerm::portable_atom(Atom::known("normal")),
                first,
                first_alias,
                second,
            ],
            |atom| Ok::<_, Infallible>(atom_registry::intern_atom(&atom)),
        )
        .unwrap();
    let mut owner = RegionSetOwner::build(&domain.lease, inhabited_input()).unwrap();
    let stale = owner
        .direct_execution_word_for_test(DirectSpace::Young, 0, DirectKind::Boxed)
        .unwrap();
    let commit = owner
        .install_prepared_same_vm_owned_term_term_build(
            &domain.lease,
            Box::new([stale]),
            prepared,
            RegionSetFragmentInstallVHeapBase::default(),
        )
        .unwrap();
    assert_eq!(commit.report.exported_roots, 3);
    assert_eq!(
        fragments.fragment_domain.lifecycle_snapshot().retirements,
        lifecycle_before.retirements + 2,
        "the final source owners retire after the enclosing result publishes"
    );
    let rewritten = commit.rewritten_existing_roots[0];
    let identity = owner.root_scan_identity(&domain.lease).unwrap();
    owner
        .shallow_validate_root_word(&identity, rewritten)
        .unwrap();
    assert!(owner.shallow_validate_root_word(&identity, stale).is_err());
    let mut pid_root = ExecutionWord::nil();
    let mut first_root = ExecutionWord::nil();
    let mut alias_root = ExecutionWord::nil();
    let mut second_root = ExecutionWord::nil();
    for (index, output) in [
        (1, &mut pid_root),
        (3, &mut first_root),
        (4, &mut alias_root),
        (5, &mut second_root),
    ] {
        assert!(
            owner
                .project_owner_tuple_element_into(commit.exported_root, index, output)
                .unwrap()
        );
    }
    assert_resident_pid(&owner, pid_root, &sender);
    assert_eq!(first_root, alias_root);
    owner
        .with_owner_term_ref_pair(first_root, second_root, |first, second| {
            assert!(!first.exact_equal(&second).unwrap());
        })
        .unwrap();
    owner.close();
}

#[test]
fn fused_owned_identity_build_preserves_external_provenance_and_fault_rollback() {
    use core::convert::Infallible;

    let domain = Domain::new();
    let fragments = HamtFragmentDomain::new(&domain.vm);
    let node = NodeName::parse("owned-identities@identity.test").unwrap();
    let node_atom = Atom::known(node.as_str());
    let creation = 71;
    let lease = ExternalNodeLease::acquire(node, creation);
    let monitor_ref = Ref::external_with_lease(
        erly_symbols::Ref::new(node_atom.clone(), creation, &[31, 37, 41]).unwrap(),
        lease.clone(),
    );
    let port = Port::external_with_lease(
        erly_symbols::Port::new(node_atom, u64::MAX, creation),
        lease,
    );
    let pid = domain.vm.mint_pid(43, 5).unwrap();
    let (resource, close_calls, drops) = resource_fixture(None);
    let resource_survivor = resource.clone();
    let owned = fragments
        .sealed_tuple(&[47])
        .0
        .into_owned_roots()
        .unwrap()
        .into_terms()
        .next()
        .unwrap();
    let alias = owned.clone();
    let prepared =
        owned_term_identity_down_plan(2, monitor_ref.clone(), pid.clone(), port.clone(), resource)
            .prepare_same_vm_owned_term_term_build(vec![owned, alias], |atom| {
                Ok::<_, Infallible>(atom_registry::intern_atom(&atom))
            })
            .unwrap();
    let mut owner = RegionSetOwner::build(&domain.lease, inhabited_input()).unwrap();
    let stale = owner
        .direct_execution_word_for_test(DirectSpace::Young, 0, DirectKind::Boxed)
        .unwrap();
    let commit = owner
        .install_prepared_same_vm_owned_term_term_build(
            &domain.lease,
            Box::new([stale]),
            prepared,
            RegionSetFragmentInstallVHeapBase {
                young_binary_words: 79,
                old_binary_words: 83,
            },
        )
        .unwrap();
    assert_eq!(commit.report.replacement_young_binary_words, 79);
    assert_eq!(commit.report.replacement_old_binary_words, 83);
    let identity = owner.root_scan_identity(&domain.lease).unwrap();
    assert!(owner.shallow_validate_root_word(&identity, stale).is_err());
    owner
        .shallow_validate_root_word(&identity, commit.rewritten_existing_roots[0])
        .unwrap();
    let mut down = ExecutionWord::nil();
    let mut alias_ref = ExecutionWord::nil();
    let mut built_port = ExecutionWord::nil();
    let mut built_resource = ExecutionWord::nil();
    let mut imported = ExecutionWord::nil();
    let mut imported_alias = ExecutionWord::nil();
    for (index, output) in [
        &mut down,
        &mut alias_ref,
        &mut built_port,
        &mut built_resource,
        &mut imported,
        &mut imported_alias,
    ]
    .into_iter()
    .enumerate()
    {
        assert!(
            owner
                .project_owner_tuple_element_into(commit.exported_root, index, output)
                .unwrap()
        );
    }
    let mut down_ref = ExecutionWord::nil();
    let mut down_pid = ExecutionWord::nil();
    owner
        .project_owner_tuple_element_into(down, 1, &mut down_ref)
        .unwrap();
    owner
        .project_owner_tuple_element_into(down, 3, &mut down_pid)
        .unwrap();
    assert_eq!(down_ref, alias_ref);
    assert_resident_ref(&owner, down_ref, &monitor_ref);
    assert_resident_pid(&owner, down_pid, &pid);
    assert_resident_port(&owner, built_port, &port);
    assert_resident_resource(&owner, built_resource, &resource_survivor);
    assert_eq!(imported, imported_alias);
    assert_eq!(close_calls.load(Ordering::SeqCst), 0);
    assert_eq!(drops.load(Ordering::SeqCst), 0);
    owner.close();
    assert_eq!(close_calls.load(Ordering::SeqCst), 0);
    assert_eq!(drops.load(Ordering::SeqCst), 0);

    let mut owner = RegionSetOwner::build(&domain.lease, inhabited_input()).unwrap();
    let root = owner
        .direct_execution_word_for_test(DirectSpace::Young, 0, DirectKind::Boxed)
        .unwrap();
    for fault in [
        OwnedTermImportBatchFaultPoint::BeforeOutputScratch,
        OwnedTermImportBatchFaultPoint::AfterCumulativeLayout,
        OwnedTermImportBatchFaultPoint::Copy(FragmentHeapCopyFaultPoint::AfterCandidateValidation),
        OwnedTermImportBatchFaultPoint::Copy(FragmentHeapCopyFaultPoint::BeforeSwap),
    ] {
        let owned = fragments
            .sealed_tuple(&[53])
            .0
            .into_owned_roots()
            .unwrap()
            .into_terms()
            .next()
            .unwrap();
        let survivor = owned.clone();
        let prepared = owned_term_identity_down_plan(
            1,
            domain.vm.mint_ref_words(&[59]).unwrap(),
            domain.vm.mint_pid(61, 7).unwrap(),
            domain.vm.mint_port(67).unwrap(),
            resource_survivor.clone(),
        )
        .prepare_same_vm_owned_term_term_build(vec![owned], |atom| {
            Ok::<_, Infallible>(atom_registry::intern_atom(&atom))
        })
        .unwrap();
        let before = owner_projection_state(&owner);
        let failure = owner
            .install_prepared_same_vm_owned_term_term_build_with_fault(
                &domain.lease,
                Box::new([root]),
                prepared,
                RegionSetFragmentInstallVHeapBase {
                    young_binary_words: 89,
                    old_binary_words: 97,
                },
                fault,
            )
            .unwrap_err();
        assert!(matches!(
            failure.rejection,
            RegionSetFragmentInstallRejection::AllocationFailure
                | RegionSetFragmentInstallRejection::PreparationPanicked
        ));
        assert_eq!(owner_projection_state(&owner), before);
        let identity = owner.root_scan_identity(&domain.lease).unwrap();
        owner.shallow_validate_root_word(&identity, root).unwrap();
        assert_eq!(close_calls.load(Ordering::SeqCst), 0);
        assert_eq!(drops.load(Ordering::SeqCst), 0);
        drop(survivor);
    }
    owner.close();
    drop(resource_survivor);
    assert_eq!(close_calls.load(Ordering::SeqCst), 0);
    assert_eq!(drops.load(Ordering::SeqCst), 1);
}

#[test]
fn fused_owned_term_build_rejects_atom_and_foreign_vm_before_publication() {
    use core::convert::Infallible;

    let domain = Domain::new();
    let sender = domain.vm.mint_pid(109, 7).unwrap();
    let atom_rejection = match owned_term_exit_envelope_plan(1, sender.clone())
        .prepare_same_vm_owned_term_term_build(
            vec![OwnedTerm::portable_atom(Atom::known("normal"))],
            |_| Ok::<_, Infallible>(atom_registry::intern("kill")),
        ) {
        Ok(_) => panic!("a mismatched portable atom must not prepare"),
        Err(rejection) => rejection,
    };
    assert!(matches!(
        atom_rejection,
        OwnedTermTermBuildPreparationRejection::OwnedTerm(
            OwnedTermImportBatchPreparationRejection::AtomIdentityMismatch
        )
    ));

    let foreign = Domain::new();
    let foreign_fragments = HamtFragmentDomain::new(&foreign.vm);
    let owned = foreign_fragments
        .sealed_tuple(&[71])
        .0
        .into_owned_roots()
        .unwrap()
        .into_terms()
        .next()
        .unwrap();
    let prepared = owned_term_exit_envelope_plan(1, sender)
        .prepare_same_vm_owned_term_term_build(vec![owned], |atom| {
            Ok::<_, Infallible>(atom_registry::intern_atom(&atom))
        })
        .unwrap();
    let mut owner = RegionSetOwner::build(&domain.lease, inhabited_input()).unwrap();
    let root = owner
        .direct_execution_word_for_test(DirectSpace::Young, 0, DirectKind::Boxed)
        .unwrap();
    let before = owner_projection_state(&owner);
    let failure = owner
        .install_prepared_same_vm_owned_term_term_build(
            &domain.lease,
            Box::new([root]),
            prepared,
            RegionSetFragmentInstallVHeapBase::default(),
        )
        .unwrap_err();
    assert_eq!(
        failure.rejection,
        RegionSetFragmentInstallRejection::SourceVmMismatch
    );
    assert_eq!(owner_projection_state(&owner), before);
    let identity = owner.root_scan_identity(&domain.lease).unwrap();
    owner.shallow_validate_root_word(&identity, root).unwrap();
    owner.close();
}

#[test]
fn fused_owned_term_build_faults_preserve_owner_roots_and_sources() {
    use core::convert::Infallible;

    let domain = Domain::new();
    let fragments = HamtFragmentDomain::new(&domain.vm);
    let mut owner = RegionSetOwner::build(&domain.lease, inhabited_input()).unwrap();
    let root = owner
        .direct_execution_word_for_test(DirectSpace::Young, 0, DirectKind::Boxed)
        .unwrap();
    let base = RegionSetFragmentInstallVHeapBase {
        young_binary_words: 43,
        old_binary_words: usize::MAX,
    };
    for fault in [
        OwnedTermImportBatchFaultPoint::BeforeOutputScratch,
        OwnedTermImportBatchFaultPoint::BeforeSourceTransitScratch,
        OwnedTermImportBatchFaultPoint::BeforeSourceAdmission(2),
        OwnedTermImportBatchFaultPoint::AfterSourcePlan(1),
        OwnedTermImportBatchFaultPoint::AfterSourcePlan(2),
        OwnedTermImportBatchFaultPoint::AfterCumulativeLayout,
        OwnedTermImportBatchFaultPoint::Copy(FragmentHeapCopyFaultPoint::AfterCandidateValidation),
        OwnedTermImportBatchFaultPoint::Copy(FragmentHeapCopyFaultPoint::BeforeFinalMatch),
        OwnedTermImportBatchFaultPoint::Copy(FragmentHeapCopyFaultPoint::BeforeSwap),
    ] {
        let first = fragments
            .sealed_tuple(&[73])
            .0
            .into_owned_roots()
            .unwrap()
            .into_terms()
            .next()
            .unwrap();
        let second = fragments
            .sealed_tuple(&[79])
            .0
            .into_owned_roots()
            .unwrap()
            .into_terms()
            .next()
            .unwrap();
        let survivors = (first.clone(), second.clone());
        let prepared = owned_term_exit_envelope_plan(2, domain.vm.mint_pid(113, 11).unwrap())
            .prepare_same_vm_owned_term_term_build(vec![first, second], |atom| {
                Ok::<_, Infallible>(atom_registry::intern_atom(&atom))
            })
            .unwrap();
        let owner_before = owner_projection_state(&owner);
        let lifecycle_before = fragments.fragment_domain.lifecycle_snapshot();
        let failure = owner
            .install_prepared_same_vm_owned_term_term_build_with_fault(
                &domain.lease,
                Box::new([root]),
                prepared,
                base,
                fault,
            )
            .unwrap_err();
        assert!(matches!(
            failure.rejection,
            RegionSetFragmentInstallRejection::AllocationFailure
                | RegionSetFragmentInstallRejection::PreparationPanicked
        ));
        assert_eq!(owner_projection_state(&owner), owner_before);
        let identity = owner.root_scan_identity(&domain.lease).unwrap();
        owner.shallow_validate_root_word(&identity, root).unwrap();
        assert_eq!(
            fragments.fragment_domain.lifecycle_snapshot().retirements,
            lifecycle_before.retirements
        );
        drop(survivors);
    }
    owner.close();
}

#[test]
fn recoverable_fused_owned_build_returns_exact_recipe_after_install_fault() {
    use core::convert::Infallible;

    let domain = Domain::new();
    let fragments = HamtFragmentDomain::new(&domain.vm);
    let source = fragments
        .sealed_tuple(&[83])
        .0
        .into_owned_roots()
        .unwrap()
        .into_terms()
        .next()
        .unwrap();
    let identity_plan = PreparedTermBuildPlan::build(1, |builder, roots| {
        let result = builder.existing(roots.get(0).unwrap())?;
        builder.select_result(result)
    })
    .unwrap();
    let roles = vec![source.clone()];
    assert!(identity_plan.can_forward_single_fragment_role(&domain.lease, &roles));
    let foreign = Domain::new();
    assert!(!identity_plan.can_forward_single_fragment_role(&foreign.lease, &roles));
    let constructed = PreparedTermBuildPlan::build(1, |builder, roots| {
        let field = builder.existing(roots.get(0).unwrap())?;
        let result = builder.tuple(&[field])?;
        builder.select_result(result)
    })
    .unwrap();
    assert!(!constructed.can_forward_single_fragment_role(&domain.lease, &roles));
    assert!(roles[0].has_same_retained_root(&source));
    drop((constructed, identity_plan, roles));
    let alias = source.clone();
    let recoverable = owned_term_exit_envelope_plan(2, domain.vm.mint_pid(127, 13).unwrap())
        .prepare_same_vm_owned_term_term_build_recoverable(vec![source, alias], |atom| {
            Ok::<_, Infallible>(atom_registry::intern_atom(&atom))
        })
        .unwrap();
    let (prepared, retry_owned, retry_plan) = recoverable.into_parts();
    let mut owner = RegionSetOwner::build_empty(&domain.lease).unwrap();
    let before = owner_projection_state(&owner);
    let failure = owner
        .install_prepared_same_vm_owned_term_term_build_with_fault(
            &domain.lease,
            Box::new([]),
            prepared,
            RegionSetFragmentInstallVHeapBase::default(),
            OwnedTermImportBatchFaultPoint::Copy(
                FragmentHeapCopyFaultPoint::AfterCandidateValidation,
            ),
        )
        .unwrap_err();
    assert_eq!(
        failure.rejection,
        RegionSetFragmentInstallRejection::PreparationPanicked
    );
    assert_eq!(owner_projection_state(&owner), before);

    let recoverable = retry_plan
        .prepare_same_vm_owned_term_term_build_recoverable(retry_owned, |atom| {
            Ok::<_, Infallible>(atom_registry::intern_atom(&atom))
        })
        .unwrap();
    let (prepared, retained_owned, retained_plan) = recoverable.into_parts();
    let commit = owner
        .install_prepared_same_vm_owned_term_term_build(
            &domain.lease,
            Box::new([]),
            prepared,
            RegionSetFragmentInstallVHeapBase::default(),
        )
        .unwrap();
    let mut first = ExecutionWord::nil();
    let mut second = ExecutionWord::nil();
    assert!(
        owner
            .project_owner_tuple_element_into(commit.exported_root, 2, &mut first)
            .unwrap()
    );
    assert!(
        owner
            .project_owner_tuple_element_into(commit.exported_root, 3, &mut second)
            .unwrap()
    );
    assert_eq!(first, second, "retry preserves same-backing aliases");
    drop((retained_owned, retained_plan));
    // Supplied roles are available, not mandatory output roots. An unused
    // fresh compound must not fail copied-object reachability or renumber
    // the following used role.
    let unused = fragments
        .sealed_tuple(&[91])
        .0
        .into_owned_roots()
        .unwrap()
        .into_terms()
        .next()
        .unwrap();
    let used = fragments
        .sealed_tuple(&[97])
        .0
        .into_owned_roots()
        .unwrap()
        .into_terms()
        .next()
        .unwrap();
    let plan = PreparedTermBuildPlan::build(2, |builder, roots| {
        let chosen = builder.existing(roots.get(1).unwrap())?;
        let result = builder.tuple(&[chosen])?;
        builder.select_result(result)
    })
    .unwrap();
    let recoverable = plan
        .prepare_same_vm_owned_term_term_build_recoverable(vec![unused, used], |atom| {
            Ok::<_, Infallible>(atom_registry::intern_atom(&atom))
        })
        .unwrap();
    let (prepared, original_roles, original_plan) = recoverable.into_parts();
    assert_eq!(original_roles.len(), 2);
    let mut destination = RegionSetOwner::build_empty(&domain.lease).unwrap();
    let result = destination
        .install_prepared_same_vm_owned_term_term_build(
            &domain.lease,
            Box::new([]),
            prepared,
            RegionSetFragmentInstallVHeapBase::default(),
        )
        .unwrap();
    let mut chosen = ExecutionWord::nil();
    assert!(
        destination
            .project_owner_tuple_element_into(result.exported_root, 0, &mut chosen)
            .unwrap()
    );
    let mut value = ExecutionWord::nil();
    assert!(
        destination
            .project_owner_tuple_element_into(chosen, 0, &mut value)
            .unwrap()
    );
    assert_eq!(value, ExecutionWord::small(97).unwrap());
    destination.close();
    drop((original_roles, original_plan));
    owner.close();
}

#[test]
fn recoverable_fused_payload_families_retry_with_aliases_and_retire() {
    use core::convert::Infallible;

    for families in 0_u8..8 {
        let domain = Domain::new();
        let fragments = HamtFragmentDomain::new(&domain.vm);
        let source = fragments
            .sealed_tuple(&[83])
            .0
            .into_owned_roots()
            .unwrap()
            .into_terms()
            .next()
            .unwrap();
        let (resource, closes, resource_drops) = resource_fixture(None);
        let (payload, _, magic_drops) = tracked_magic_payload(None);
        let identity = domain.vm.mint_ref_words(&[101, 103, 107]).unwrap();
        let expected_integer = (NumBigInt::from(1_u8) << 131071_u32) + NumBigInt::from(137_u8);
        let expected_integer = if families.is_multiple_of(2) {
            expected_integer
        } else {
            -expected_integer
        };
        let plan = PreparedTermBuildPlan::build(2, |builder, roots| {
            let first = builder.existing(roots.get(0).unwrap())?;
            let second = builder.existing(roots.get(1).unwrap())?;
            let integer = builder.bigint(expected_integer.clone())?;
            let mut fields = vec![first, second, integer, integer];
            if families & 1 != 0 {
                fields.push(builder.binary(OwnedBinaryBytes::from_vec(vec![0x71; 1024]))?);
            }
            if families & 2 != 0 {
                fields.push(builder.resource(resource.clone())?);
            }
            if families & 4 != 0 {
                fields.push(builder.magic_reference(identity.clone(), payload.clone())?);
            }
            let result = builder.tuple(&fields)?;
            builder.select_result(result)
        })
        .unwrap();
        let recoverable = plan
            .prepare_same_vm_owned_term_term_build_recoverable(
                vec![source.clone(), source],
                |atom| Ok::<_, Infallible>(atom_registry::intern_atom(&atom)),
            )
            .unwrap();
        let (prepared, retry_roles, retry_plan) = recoverable.into_parts();
        let mut owner = RegionSetOwner::build_empty(&domain.lease).unwrap();
        let before = owner_projection_state(&owner);
        let failure = owner
            .install_prepared_same_vm_owned_term_term_build_with_fault(
                &domain.lease,
                Box::new([]),
                prepared,
                RegionSetFragmentInstallVHeapBase::default(),
                OwnedTermImportBatchFaultPoint::Copy(
                    FragmentHeapCopyFaultPoint::AfterCandidateValidation,
                ),
            )
            .unwrap_err();
        assert_eq!(
            failure.rejection,
            RegionSetFragmentInstallRejection::PreparationPanicked
        );
        assert_eq!(owner_projection_state(&owner), before);
        assert_eq!(resource_drops.load(Ordering::SeqCst), 0);
        assert_eq!(magic_drops.load(Ordering::SeqCst), 0);
        let retry = retry_plan
            .prepare_same_vm_owned_term_term_build_recoverable(retry_roles, |atom| {
                Ok::<_, Infallible>(atom_registry::intern_atom(&atom))
            })
            .unwrap();
        let (prepared, retained_roles, retained_plan) = retry.into_parts();
        let commit = owner
            .install_prepared_same_vm_owned_term_term_build(
                &domain.lease,
                Box::new([]),
                prepared,
                RegionSetFragmentInstallVHeapBase::default(),
            )
            .unwrap();
        let mut fields = vec![ExecutionWord::nil(); 4 + families.count_ones() as usize];
        for (index, field) in fields.iter_mut().enumerate() {
            assert!(
                owner
                    .project_owner_tuple_element_into(commit.exported_root, index, field)
                    .unwrap()
            );
        }
        assert_eq!(fields[0], fields[1]);
        let mut scalar = ExecutionWord::nil();
        assert!(
            owner
                .project_owner_tuple_element_into(fields[0], 0, &mut scalar)
                .unwrap()
        );
        assert_eq!(scalar, ExecutionWord::small(83).unwrap());
        assert_eq!(fields[2], fields[3]);
        owner
            .with_owner_term_ref(fields[2], |term| {
                assert_exact_integer(term, expected_integer)
            })
            .unwrap();
        let mut index = 4;
        if families & 1 != 0 {
            owner
                .with_owner_term_ref(fields[index], |term| {
                    assert_eq!(
                        term.with_binary_bytes(|bytes| bytes.to_vec()).unwrap(),
                        Some(vec![0x71; 1024])
                    );
                })
                .unwrap();
            index += 1;
        }
        if families & 2 != 0 {
            assert_resident_resource(&owner, fields[index], &resource);
            index += 1;
        }
        if families & 4 != 0 {
            owner
                .with_owner_term_ref(fields[index], |term| {
                    assert_eq!(
                        term.with_magic_ref(|reference, _| reference.clone())
                            .unwrap(),
                        Some(identity)
                    );
                })
                .unwrap();
        }
        drop((retained_roles, retained_plan, resource, payload));
        assert_eq!(
            resource_drops.load(Ordering::SeqCst),
            usize::from(families & 2 == 0)
        );
        assert_eq!(
            magic_drops.load(Ordering::SeqCst),
            usize::from(families & 4 == 0)
        );
        owner.close();
        assert_eq!(resource_drops.load(Ordering::SeqCst), 1);
        assert_eq!(magic_drops.load(Ordering::SeqCst), 1);
        assert_eq!(closes.load(Ordering::SeqCst), 0);
    }
}

#[test]
fn fused_scalar_integer_trace_apply_build_is_exact_and_fault_atomic() {
    use core::convert::Infallible;

    let domain = Domain::new();
    let fragments = HamtFragmentDomain::new(&domain.vm);
    let owned = fragments
        .sealed_tuple(&[83])
        .0
        .into_owned_roots()
        .unwrap()
        .into_terms()
        .next()
        .unwrap();
    let owned_alias = owned.clone();
    let prepared = owned_term_trace_apply_plan(2, domain.vm.mint_pid(139, 23).unwrap())
        .prepare_same_vm_owned_term_term_build(vec![owned, owned_alias], |atom| {
            Ok::<_, Infallible>(atom_registry::intern_atom(&atom))
        })
        .unwrap();
    let mut owner = RegionSetOwner::build(&domain.lease, inhabited_input()).unwrap();
    let stale = owner
        .direct_execution_word_for_test(DirectSpace::Young, 0, DirectKind::Boxed)
        .unwrap();
    let commit = owner
        .install_prepared_same_vm_owned_term_term_build(
            &domain.lease,
            Box::new([stale]),
            prepared,
            RegionSetFragmentInstallVHeapBase {
                young_binary_words: 47,
                old_binary_words: 53,
            },
        )
        .unwrap();
    assert_eq!(commit.report.replacement_young_binary_words, 47);
    assert_eq!(commit.report.replacement_old_binary_words, 53);
    owner
        .with_owner_term_ref(commit.exported_root, |result| {
            assert_eq!(result.tuple_arity().unwrap(), Some(5));
            result
                .with_tuple_element(1, |timestamp| {
                    assert_eq!(timestamp.tuple_arity().unwrap(), Some(3));
                    for (index, expected) in [
                        NumBigInt::from((1_u64 << 60) - 1),
                        NumBigInt::from(1_u64 << 60),
                        NumBigInt::from(u64::MAX),
                    ]
                    .into_iter()
                    .enumerate()
                    {
                        timestamp
                            .with_tuple_element(index, |value| {
                                assert_exact_integer(value, expected);
                            })
                            .unwrap()
                            .unwrap();
                    }
                })
                .unwrap()
                .unwrap();
            result
                .with_tuple_element(2, |apply_token| {
                    assert_eq!(apply_token.tuple_arity().unwrap(), Some(4));
                    apply_token
                        .with_tuple_element(3, |arity| {
                            assert_exact_integer(arity, i64::MAX);
                        })
                        .unwrap()
                        .unwrap();
                })
                .unwrap()
                .unwrap();
            result
                .with_tuple_element(3, |reason| {
                    assert_eq!(reason.tuple_arity().unwrap(), Some(1));
                    result
                        .with_tuple_element(4, |alias| {
                            assert!(reason.exact_equal(&alias).unwrap());
                        })
                        .unwrap()
                        .unwrap();
                })
                .unwrap()
                .unwrap();
        })
        .unwrap();
    owner.close();

    let mut owner = RegionSetOwner::build(&domain.lease, inhabited_input()).unwrap();
    let root = owner
        .direct_execution_word_for_test(DirectSpace::Young, 0, DirectKind::Boxed)
        .unwrap();
    for fault in [
        OwnedTermImportBatchFaultPoint::BeforeOutputScratch,
        OwnedTermImportBatchFaultPoint::AfterCumulativeLayout,
        OwnedTermImportBatchFaultPoint::Copy(FragmentHeapCopyFaultPoint::AfterCandidateValidation),
        OwnedTermImportBatchFaultPoint::Copy(FragmentHeapCopyFaultPoint::BeforeSwap),
    ] {
        let owned = fragments
            .sealed_tuple(&[89])
            .0
            .into_owned_roots()
            .unwrap()
            .into_terms()
            .next()
            .unwrap();
        let survivor = owned.clone();
        let alias = owned.clone();
        let prepared = owned_term_trace_apply_plan(2, domain.vm.mint_pid(149, 29).unwrap())
            .prepare_same_vm_owned_term_term_build(vec![owned, alias], |atom| {
                Ok::<_, Infallible>(atom_registry::intern_atom(&atom))
            })
            .unwrap();
        let owner_before = owner_projection_state(&owner);
        let lifecycle_before = fragments.fragment_domain.lifecycle_snapshot();
        let failure = owner
            .install_prepared_same_vm_owned_term_term_build_with_fault(
                &domain.lease,
                Box::new([root]),
                prepared,
                RegionSetFragmentInstallVHeapBase {
                    young_binary_words: 59,
                    old_binary_words: 61,
                },
                fault,
            )
            .unwrap_err();
        assert!(matches!(
            failure.rejection,
            RegionSetFragmentInstallRejection::AllocationFailure
                | RegionSetFragmentInstallRejection::PreparationPanicked
        ));
        assert_eq!(owner_projection_state(&owner), owner_before);
        let identity = owner.root_scan_identity(&domain.lease).unwrap();
        owner.shallow_validate_root_word(&identity, root).unwrap();
        assert_eq!(
            fragments.fragment_domain.lifecycle_snapshot().retirements,
            lifecycle_before.retirements
        );
        drop(survivor);
    }
    owner.close();
}

#[test]
fn qualified_inline_literal_batch_is_nonmoving_and_retains_refused_inputs() {
    let domain = Domain::new();
    let other = Domain::new();
    let small = EtfTerm::SmallInteger(7);
    let atom = EtfTerm::Atom(Atom::known("inline_literal_atom"));
    let nil = EtfTerm::Nil;
    let tuple = EtfTerm::Tuple(vec![small.clone()]);
    let cohort = domain
        .lease
        .activate_module_literal_image(
            &[
                ModuleLiteralInput::etf(&small),
                ModuleLiteralInput::etf(&atom),
                ModuleLiteralInput::etf(&nil),
                ModuleLiteralInput::etf(&tuple),
            ],
            module_literal_activation_identity(),
            |atom| Ok::<_, core::convert::Infallible>(atom_registry::intern_atom(&atom)),
        )
        .unwrap();
    let owner = RegionSetOwner::build(&domain.lease, inhabited_input()).unwrap();
    let before = owner_projection_state(&owner);
    let prepared = prepare_module_literal_batch(&cohort, &[0, 1, 2], &domain.lease);
    let (prepared, failure) =
        match owner.try_install_prepared_inline_module_literal_batch(&other.lease, prepared) {
            Err(refusal) => refusal,
            _ => panic!("a foreign source lease must refuse the immediate batch"),
        };
    assert_eq!(
        failure.rejection,
        RegionSetFragmentInstallRejection::SourceVmMismatch
    );
    assert!(!failure.retirement_incident);
    assert_eq!(owner_projection_state(&owner), before);
    let (prepared, failure) = match owner.try_install_prepared_inline_module_literal_batch_inner(
        &domain.lease,
        prepared,
        OwnedTermImportBatchFaultSelector::selected(
            OwnedTermImportBatchFaultPoint::BeforeOutputScratch,
        ),
    ) {
        Err(refusal) => refusal,
        _ => panic!("output scratch refusal must retain the immediate batch"),
    };
    assert_eq!(
        failure.rejection,
        RegionSetFragmentInstallRejection::AllocationFailure
    );
    assert!(!failure.retirement_incident);
    assert_eq!(prepared.len(), 3);
    assert_eq!(owner_projection_state(&owner), before);
    let foreign_owner = RegionSetOwner::build_empty(&other.lease).unwrap();
    let (prepared, failure) = match foreign_owner
        .try_install_prepared_inline_module_literal_batch(&domain.lease, prepared)
    {
        Err(refusal) => refusal,
        _ => panic!("a foreign destination must refuse the immediate batch"),
    };
    assert!(matches!(
        failure.rejection,
        RegionSetFragmentInstallRejection::TermDomain(TermDomainClockRejection::DomainMismatch)
    ));
    let outputs =
        match owner.try_install_prepared_inline_module_literal_batch(&domain.lease, prepared) {
            Ok(Ok(outputs)) => outputs,
            _ => panic!("the retained same-VM immediate batch must retry successfully"),
        };
    assert_eq!(
        outputs.as_ref(),
        &[
            ExecutionWord::small(7).unwrap(),
            ExecutionWord::atom(
                atom_registry::intern_atom(&Atom::known("inline_literal_atom")).index()
            )
            .unwrap(),
            ExecutionWord::nil(),
        ]
    );
    assert_eq!(owner_projection_state(&owner), before);
    let mut foreign_destination = RegionSetOwner::build_empty(&other.lease).unwrap();
    let foreign_before = owner_projection_state(&foreign_destination);
    for roles in [&[0, 1, 2][..], &[0, 3][..]] {
        let lifecycle = domain.lease.fragment_lifecycle_snapshot_for_test();
        let prepared = prepare_module_literal_batch(&cohort, roles, &domain.lease);
        let failure = foreign_destination
            .install_prepared_same_vm_module_literal_batch(
                &other.lease,
                Box::new([]),
                prepared,
                RegionSetFragmentInstallVHeapBase::default(),
            )
            .unwrap_err();
        assert_eq!(
            failure.rejection,
            RegionSetFragmentInstallRejection::SourceVmMismatch
        );
        assert!(!failure.retirement_incident);
        assert_eq!(owner_projection_state(&foreign_destination), foreign_before);
        assert_eq!(
            domain.lease.fragment_lifecycle_snapshot_for_test(),
            lifecycle
        );

        let prepared = prepare_module_literal_batch(&cohort, roles, &domain.lease);
        let failure = foreign_destination
            .install_prepared_same_vm_module_literal_batch(
                &domain.lease,
                Box::new([]),
                prepared,
                RegionSetFragmentInstallVHeapBase::default(),
            )
            .unwrap_err();
        assert_eq!(
            failure.rejection,
            RegionSetFragmentInstallRejection::TermDomain(TermDomainClockRejection::DomainMismatch)
        );
        assert!(!failure.retirement_incident);
        assert_eq!(owner_projection_state(&foreign_destination), foreign_before);
        assert_eq!(
            domain.lease.fragment_lifecycle_snapshot_for_test(),
            lifecycle
        );
    }
    let mixed = prepare_module_literal_batch(&cohort, &[0, 3], &domain.lease);
    let lifecycle = domain.lease.fragment_lifecycle_snapshot_for_test();
    let mixed = match owner.try_install_prepared_inline_module_literal_batch(&domain.lease, mixed) {
        Ok(Err(mixed)) => mixed,
        _ => panic!("a mixed batch must retain the ordinary inventory path"),
    };
    assert_eq!(mixed.len(), 2);
    assert_eq!(
        domain.lease.fragment_lifecycle_snapshot_for_test(),
        lifecycle
    );
    assert_eq!(owner_projection_state(&owner), before);
    let mut destination = RegionSetOwner::build_empty(&domain.lease).unwrap();
    let installed = destination
        .install_prepared_same_vm_module_literal_batch(
            &domain.lease,
            Box::new([]),
            mixed,
            RegionSetFragmentInstallVHeapBase::default(),
        )
        .unwrap();
    assert_eq!(installed.exported_roots.len(), 2);
    assert_eq!(
        installed.exported_roots[0],
        ExecutionWord::small(7).unwrap()
    );
    assert_eq!(
        destination
            .with_owner_term_ref(installed.exported_roots[1], |term| term.tuple_arity())
            .unwrap()
            .unwrap(),
        Some(1)
    );
}

#[test]
fn lexical_map_fields_read_flat_and_store_children_without_detaching() {
    let domain = Domain::new();
    let name = Atom::known("field");
    let nested = EtfTerm::Map(
        (0_u8..40)
            .map(|key| (EtfTerm::SmallInteger(key), EtfTerm::SmallInteger(key)))
            .chain([(
                EtfTerm::Atom(Atom::known("leaf")),
                EtfTerm::SmallInteger(53),
            )])
            .collect(),
    );
    let fields = vec![
        (
            EtfTerm::Atom(name.clone()),
            EtfTerm::Tuple(vec![
                EtfTerm::SmallInteger(17),
                EtfTerm::List {
                    elements: vec![EtfTerm::Binary(b"value".to_vec())],
                    tail: Box::new(EtfTerm::Nil),
                },
                nested,
            ]),
        ),
        (
            EtfTerm::Binary(b"field".to_vec()),
            EtfTerm::SmallInteger(29),
        ),
    ];
    for hamt in [false, true] {
        let mut pairs = fields.clone();
        if hamt {
            pairs.extend(
                (0_u8..40).map(|key| (EtfTerm::SmallInteger(key), EtfTerm::SmallInteger(key))),
            );
        }
        let term = EtfTerm::Map(pairs);
        let cohort = domain
            .lease
            .activate_module_literal_image(
                &[ModuleLiteralInput::etf(&term)],
                module_literal_activation_identity(),
                |atom| Ok::<_, core::convert::Infallible>(atom_registry::intern_atom(&atom)),
            )
            .unwrap();
        let mut owner = RegionSetOwner::build_empty(&domain.lease).unwrap();
        let installed = owner
            .install_prepared_same_vm_module_literal_batch(
                &domain.lease,
                Box::new([]),
                prepare_module_literal_batch(&cohort, &[0], &domain.lease),
                RegionSetFragmentInstallVHeapBase::default(),
            )
            .unwrap();
        let mut roots = installed.exported_roots;
        if hamt {
            assert!(matches!(
                checked_map_root_kind(&owner, roots[0]),
                DirectMapAllocationKind::HamtHead { map_size, .. }
                    if map_size == fields.len() + 40
            ));
        }
        drop(cohort);
        for collect in [false, true] {
            if collect {
                owner
                    .compact_stopped_roots(&domain.lease, RegionSetCollectionKind::Full, &mut roots)
                    .unwrap();
            }
            let before = owner_projection_state(&owner);
            owner
                .with_term_ref(&domain.lease, roots[0], |map| {
                    // A large Store must follow its hash route even though the
                    // total size exceeds this local candidate-work bound.
                    map.with_atom_map_value(&name, 2, |field| {
                        field
                            .with_tuple_element(0, |value| assert_eq!(value.as_small(), Some(17)))
                            .unwrap()
                            .unwrap();
                        field
                            .with_tuple_element(2, |nested| {
                                assert!(nested.is_map().unwrap());
                                assert_eq!(
                                    nested
                                        .with_atom_map_value(&Atom::known("leaf"), 64, |value| {
                                            value.as_small()
                                        })
                                        .unwrap(),
                                    Some(Some(53))
                                );
                            })
                            .unwrap()
                            .unwrap();
                        field
                            .with_tuple_element(1, |list| {
                                list.with_cons(|head, tail| {
                                    assert_eq!(
                                        head.with_binary_bytes(|bytes| bytes.to_vec()).unwrap(),
                                        Some(b"value".to_vec())
                                    );
                                    assert!(tail.is_nil());
                                })
                                .unwrap()
                                .unwrap();
                            })
                            .unwrap()
                            .unwrap();
                    })
                    .unwrap()
                    .unwrap();
                    assert_eq!(
                        map.with_binary_map_value(b"field", 2, |value| value.as_small())
                            .unwrap(),
                        Some(Some(29))
                    );
                    assert!(
                        map.with_binary_map_value(b"missing", 2, |_| ())
                            .unwrap()
                            .is_none()
                    );
                    assert!(
                        map.with_atom_map_value(&Atom::known("missing"), 2, |_| ())
                            .unwrap()
                            .is_none()
                    );
                    assert!(matches!(
                        map.with_atom_map_value(&name, 0, |_| ()),
                        Err(RegionSetMapLookupRejection::Limit { .. })
                    ));
                })
                .unwrap();
            assert_eq!(owner_projection_state(&owner), before);
        }
        owner.close();
    }
}

#[test]
fn lexical_map_fields_admit_real_collision_routes_before_exact_keys() {
    let domain = Domain::new();
    let [first, second, absent, ..] = super::map_semantic::canonical_binary_collision_bytes();
    let mut pairs = vec![
        (EtfTerm::Binary(first.clone()), EtfTerm::SmallInteger(11)),
        (EtfTerm::Binary(second.clone()), EtfTerm::SmallInteger(99)),
    ];
    pairs.extend((0_u8..40).map(|key| (EtfTerm::SmallInteger(key), EtfTerm::SmallInteger(key))));
    let literals = [
        EtfTerm::Map(pairs),
        EtfTerm::Binary(first.clone()),
        EtfTerm::Binary(second.clone()),
        EtfTerm::Binary(absent.clone()),
    ];
    let inputs = literals
        .iter()
        .map(ModuleLiteralInput::etf)
        .collect::<Vec<_>>();
    let cohort = domain
        .lease
        .activate_module_literal_image(&inputs, module_literal_activation_identity(), |atom| {
            Ok::<_, Infallible>(atom_registry::intern_atom(&atom))
        })
        .unwrap();
    cohort.enable_literal_area_admission_for_test();
    let mut owner = RegionSetOwner::build_empty(&domain.lease).unwrap();
    let mut installed = owner
        .install_prepared_same_vm_module_literal_batch(
            &domain.lease,
            Box::new([]),
            prepare_module_literal_batch(&cohort, &[0, 1, 2, 3], &domain.lease),
            RegionSetFragmentInstallVHeapBase::default(),
        )
        .unwrap();
    let mut roots = std::mem::take(&mut installed.exported_roots);
    drop(std::mem::take(&mut installed.literal_area_admissions));
    drop(cohort);
    for collect in [false, true] {
        if collect {
            owner
                .compact_stopped_roots(&domain.lease, RegionSetCollectionKind::Full, &mut roots)
                .unwrap();
        }
        let hashes = roots[1..]
            .iter()
            .map(|root| {
                owner
                    .with_term_ref(&domain.lease, *root, |term| term.exact_hash())
                    .unwrap()
                    .unwrap()
            })
            .collect::<Vec<_>>();
        assert_eq!(hashes[0], hashes[1]);
        assert_eq!(hashes[0], hashes[2]);
        let before = owner_projection_state(&owner);
        owner
            .with_term_ref(&domain.lease, roots[0], |map| {
                assert_eq!(
                    map.with_binary_map_value(&first, 1, |_| ()),
                    Err(RegionSetMapLookupRejection::Limit {
                        pair_count: 2,
                        limit: 1
                    })
                );
                assert_eq!(
                    map.with_binary_map_value(&first, 2, |value| value.as_small())
                        .unwrap(),
                    Some(Some(11))
                );
                assert_eq!(
                    map.with_binary_map_value(&second, 2, |value| value.as_small())
                        .unwrap(),
                    Some(Some(99))
                );
                assert!(
                    map.with_binary_map_value(&absent, 2, |_| ())
                        .unwrap()
                        .is_none()
                );
            })
            .unwrap();
        assert_eq!(owner_projection_state(&owner), before);
    }
    owner.close();
}

#[test]
fn lexical_map_fields_preserve_direct_resource_and_signed_integer_boundaries() {
    let domain = Domain::new();
    let base_name = Atom::known("base");
    let overlay_name = Atom::known("updated");
    let nested_name = Atom::known("nested");
    let leaf_name = Atom::known("leaf");
    let (resource_ref, _, drops) = resource_fixture(None);
    let plan = PreparedTermBuildPlan::build(0, |builder, _| {
        let mut nested_fields = vec![(leaf_name.clone(), builder.small(53)?)];
        for value in 0..40 {
            let name = Atom::from_utf8(format!("n{value:02}").as_bytes()).unwrap();
            nested_fields.push((name, builder.small(value)?));
        }
        let nested = builder.ordered_atom_map(&nested_fields)?;
        let mut fields = vec![
            (base_name.clone(), builder.small(41)?),
            (nested_name.clone(), nested),
            (overlay_name.clone(), builder.resource(resource_ref)?),
        ];
        for value in 0..40 {
            let name = Atom::from_utf8(format!("z{value:02}").as_bytes()).unwrap();
            fields.push((name, builder.small(value)?));
        }
        let map = builder.ordered_atom_map(&fields)?;
        builder.select_result(map)
    })
    .unwrap()
    .prepare_same_vm_process_term_build(
        |atom| Ok::<_, Infallible>(atom_registry::intern_atom(&atom)),
        TermBuildRootMap::from_complete_inventory_ordinals(0, Box::new([])).unwrap(),
    )
    .unwrap();
    let mut owner = RegionSetOwner::build_empty(&domain.lease).unwrap();
    let installed = owner
        .install_prepared_term_build(
            &domain.lease,
            Box::new([]),
            RegionSetFragmentInstallVHeapBase::default(),
            plan,
        )
        .unwrap();
    let mut roots = vec![installed.exported_root];
    for collect in [false, true] {
        if collect {
            owner
                .compact_stopped_roots(&domain.lease, RegionSetCollectionKind::Full, &mut roots)
                .unwrap();
        }
        owner
            .with_term_ref(&domain.lease, roots[0], |map| {
                assert_eq!(
                    map.with_atom_map_value(&base_name, 2, |value| value.as_small())
                        .unwrap(),
                    Some(Some(41))
                );
                map.with_atom_map_value(&nested_name, 2, |nested| {
                    assert_eq!(
                        nested
                            .with_atom_map_value(&leaf_name, 2, |value| value.as_small())
                            .unwrap(),
                        Some(Some(53))
                    );
                })
                .unwrap()
                .unwrap();
                assert_eq!(
                    map.with_atom_map_value(&overlay_name, 2, |value| {
                        assert!(!value.is_nil());
                        assert_eq!(value.as_i64().unwrap(), None);
                    })
                    .unwrap(),
                    Some(())
                );
                assert!(
                    map.with_binary_map_value(overlay_name.as_str().as_bytes(), 2, |_| ())
                        .unwrap()
                        .is_none()
                );
                assert!(
                    map.with_atom_map_value(&Atom::known("absent"), 2, |_| ())
                        .unwrap()
                        .is_none()
                );
            })
            .unwrap();
        assert_eq!(drops.load(Ordering::SeqCst), 0);
    }
    owner.close();
    assert_eq!(drops.load(Ordering::SeqCst), 1);

    let values = [
        i64::MIN,
        -(1_i64 << 60) - 1,
        -(1_i64 << 60),
        (1_i64 << 60) - 1,
        1_i64 << 60,
        i64::MAX,
    ];
    let plan = PreparedTermBuildPlan::build(0, |builder, _| {
        let fields = values
            .iter()
            .enumerate()
            .map(|(index, value)| {
                builder.signed_integer(*value).map(|value| {
                    (
                        Atom::from_utf8(format!("n{index}").as_bytes()).unwrap(),
                        value,
                    )
                })
            })
            .collect::<Result<Vec<_>, _>>()?;
        let map = builder.ordered_atom_map(&fields)?;
        builder.select_result(map)
    })
    .unwrap()
    .prepare_same_vm_process_term_build(
        |atom| Ok::<_, core::convert::Infallible>(atom_registry::intern_atom(&atom)),
        TermBuildRootMap::from_complete_inventory_ordinals(0, Box::new([])).unwrap(),
    )
    .unwrap();
    let mut owner = RegionSetOwner::build_empty(&domain.lease).unwrap();
    let installed = owner
        .install_prepared_term_build(
            &domain.lease,
            Box::new([]),
            RegionSetFragmentInstallVHeapBase::default(),
            plan,
        )
        .unwrap();
    owner
        .with_term_ref(&domain.lease, installed.exported_root, |map| {
            for (index, expected) in values.iter().enumerate() {
                let key = Atom::from_utf8(format!("n{index}").as_bytes()).unwrap();
                assert_eq!(
                    map.with_atom_map_value(&key, values.len(), |value| value.as_i64())
                        .unwrap(),
                    Some(Ok(Some(*expected)))
                );
            }
        })
        .unwrap();
    owner.close();
}

#[test]
fn activated_module_literal_import_freezes_flat_order_and_builds_hamt() {
    let domain = Domain::new();
    let fragments = HamtFragmentDomain::new(&domain.vm);
    let flat = EtfTerm::Map(vec![
        (EtfTerm::SmallInteger(2), EtfTerm::SmallInteger(20)),
        (EtfTerm::SmallInteger(1), EtfTerm::SmallInteger(10)),
    ]);
    let hamt = EtfTerm::Map(
        (0_u8..33)
            .rev()
            .map(|key| (EtfTerm::SmallInteger(key), EtfTerm::SmallInteger(key + 1)))
            .collect(),
    );
    let before = domain.lease.fragment_lifecycle_snapshot_for_test();
    let cohort = domain
        .lease
        .activate_module_literal_image(
            &[
                ModuleLiteralInput::etf(&flat),
                ModuleLiteralInput::etf(&hamt),
            ],
            module_literal_activation_identity(),
            |atom| Ok::<_, core::convert::Infallible>(atom_registry::intern_atom(&atom)),
        )
        .unwrap();
    cohort.enable_literal_area_admission_for_test();
    let activated = domain.lease.fragment_lifecycle_snapshot_for_test();
    assert_eq!(
        activated.live_registrations,
        before.live_registrations + 1,
        "activation retains its final source after any planning scratch retires"
    );
    assert_eq!(cohort.roles().len(), 2);

    let mut owner = RegionSetOwner::build_empty(&domain.lease).unwrap();
    let (existing_fragment, _) = fragments.sealed_tuple(&[41]);
    let existing = owner
        .install_fragment_root_batch(
            &domain.lease,
            Box::new([]),
            existing_fragment,
            1,
            RegionSetFragmentInstallVHeapBase::default(),
        )
        .unwrap();
    let existing_root = existing.exported_roots[0];
    let existing_coordinate = {
        let source = LiveB5Source::open(&owner).unwrap();
        let DecodedExecutionWord::Direct(reference) = existing_root.decode().unwrap() else {
            panic!("the retained tuple starts in direct storage")
        };
        source
            .direct_coordinate(reference, RelocationWordLocation::Root(0))
            .unwrap()
    };

    let prepared = prepare_module_literal_batch(&cohort, &[0], &domain.lease);
    let mut installed_flat = owner
        .install_prepared_same_vm_module_literal_batch(
            &domain.lease,
            Box::new([existing_root]),
            prepared,
            RegionSetFragmentInstallVHeapBase::default(),
        )
        .unwrap();
    let rewritten_existing = installed_flat.rewritten_existing_roots.as_ref().unwrap()[0];
    let rewritten_coordinate = {
        let source = LiveB5Source::open(&owner).unwrap();
        let DecodedExecutionWord::Direct(reference) = rewritten_existing.decode().unwrap() else {
            panic!("the retained tuple remains in direct storage")
        };
        source
            .direct_coordinate(reference, RelocationWordLocation::Root(0))
            .unwrap()
    };
    assert_eq!(rewritten_coordinate, existing_coordinate);
    owner
        .with_term_ref(&domain.lease, rewritten_existing, |term| {
            assert_eq!(term.tuple_arity().unwrap(), Some(1));
        })
        .unwrap();
    let flat_root = installed_flat.exported_roots[0];
    let after_flat = owner_projection_state(&owner);
    assert!(matches!(
        checked_map_root_kind(&owner, flat_root),
        DirectMapAllocationKind::FlatMap { pair_count: 2 }
    ));
    let flat_values = owner
        .with_term_ref(&domain.lease, flat_root, |map| {
            let mut pairs = Vec::new();
            assert_eq!(
                map.visit_map_entries(|key, value| {
                    pairs.push((key.as_small().unwrap(), value.as_small().unwrap()));
                    true
                })
                .unwrap(),
                Some(2)
            );
            pairs
        })
        .unwrap();
    assert_eq!(flat_values, [(1, 10), (2, 20)]);
    drop(std::mem::take(&mut installed_flat.literal_area_admissions));

    let prepared = prepare_module_literal_batch(&cohort, &[1], &domain.lease);
    let mut installed_hamt = owner
        .install_prepared_same_vm_module_literal_batch(
            &domain.lease,
            Box::new([rewritten_existing, flat_root]),
            prepared,
            RegionSetFragmentInstallVHeapBase::default(),
        )
        .unwrap();
    assert_eq!(installed_hamt.report.exported_roots, 1);
    assert_eq!(installed_hamt.report.imported_young_binary_words, 0);
    assert_eq!(installed_hamt.report.imported_young_binary_leases, 0);
    let after_hamt = owner_projection_state(&owner);
    let hamt_root = installed_hamt.exported_roots[0];
    drop(std::mem::take(&mut installed_hamt.literal_area_admissions));
    assert!(matches!(
        checked_map_root_kind(&owner, hamt_root),
        DirectMapAllocationKind::HamtHead { map_size: 33, .. }
    ));
    // Adding another root from the same immutable source can replace the
    // owner's backing. The source identity and root offsets below are the
    // stable alias contract.
    assert_eq!(after_hamt.requested_bytes, after_flat.requested_bytes);
    assert_eq!(after_hamt.direct_words, after_flat.direct_words);
    assert_eq!(
        after_hamt.descriptor.cold_len,
        after_flat.descriptor.cold_len
    );
    assert_eq!(after_hamt.descriptors.len(), 1);
    assert!(matches!(
        after_hamt.descriptors[0],
        DescriptorProjectionState::LiteralArea { .. }
    ));
    let source = LiveB5Source::open(&owner).unwrap();
    let literal_reference = |root: ExecutionWord| {
        let DecodedExecutionWord::External(reference) = root.decode().unwrap() else {
            panic!("an activated map root uses its exact literal-area coordinate")
        };
        reference
    };
    let flat_reference = literal_reference(flat_root);
    let hamt_reference = literal_reference(hamt_root);
    assert_eq!(flat_reference.owner_slot(), hamt_reference.owner_slot());
    assert_ne!(flat_reference.word_offset(), hamt_reference.word_offset());
    let (_, flat_area) = source
        .literal_area_binding(flat_reference, RelocationWordLocation::Root(0))
        .unwrap();
    let (_, hamt_area) = source
        .literal_area_binding(hamt_reference, RelocationWordLocation::Root(0))
        .unwrap();
    assert!(flat_area.same_source(hamt_area));
    for reference in [flat_reference, hamt_reference] {
        let (_, bound_area) = source
            .literal_area_binding(reference, RelocationWordLocation::Root(0))
            .unwrap();
        assert!(bound_area.same_source(flat_area));
        let coordinate = flat_area
            .resolve_external_root(reference)
            .expect("each imported map retains its exact area coordinate");
        assert!(flat_area.contains_public_root(coordinate));
    }
    for root in installed_hamt
        .rewritten_existing_roots
        .as_ref()
        .unwrap()
        .iter()
        .copied()
        .chain(installed_hamt.exported_roots.iter().copied())
    {
        owner.with_term_ref(&domain.lease, root, |_| ()).unwrap();
    }
    let after = domain.lease.fragment_lifecycle_snapshot_for_test();
    assert_eq!(after.live_registrations, before.live_registrations + 1);
    drop(cohort);
    // The live literal-area binding retains the exact source for both roots.
    assert_eq!(
        domain
            .lease
            .fragment_lifecycle_snapshot_for_test()
            .live_registrations,
        before.live_registrations + 1
    );
    owner
        .with_term_ref(&domain.lease, hamt_root, |_| ())
        .unwrap();
    owner.close();
    let retired = domain.lease.fragment_lifecycle_snapshot_for_test();
    assert_eq!(retired.live_registrations, before.live_registrations);
    assert_eq!(retired.retirements, activated.retirements + 1);
}

#[test]
fn activated_area_literal_reuse_tracks_source_and_current_binding() {
    let domain = Domain::new();
    let literal = EtfTerm::Tuple(vec![EtfTerm::SmallInteger(17)]);
    let activate = || {
        let cohort = domain
            .lease
            .activate_module_literal_image(
                &[ModuleLiteralInput::etf(&literal)],
                module_literal_activation_identity(),
                |atom| Ok::<_, core::convert::Infallible>(atom_registry::intern_atom(&atom)),
            )
            .unwrap();
        cohort.enable_literal_area_admission_for_test();
        cohort
    };
    let cohort = activate();
    let selection = cohort.select_role(&cohort.roles()[0]).unwrap();
    let mut owner = RegionSetOwner::build_empty(&domain.lease).unwrap();
    assert_eq!(owner.reused_module_literal_word(&selection), None);
    let other_owner = RegionSetOwner::build_empty(&domain.lease).unwrap();
    let mut imported = owner
        .install_prepared_same_vm_module_literal_batch(
            &domain.lease,
            Box::new([]),
            prepare_module_literal_batch(&cohort, &[0], &domain.lease),
            RegionSetFragmentInstallVHeapBase::default(),
        )
        .unwrap();
    drop(std::mem::take(&mut imported.literal_area_admissions));
    let mut roots = imported.exported_roots.into_vec();
    let DecodedExecutionWord::External(_) = roots[0].decode().unwrap() else {
        panic!("an activated tuple retains its Area binding")
    };
    assert_eq!(owner.reused_module_literal_word(&selection), Some(roots[0]));
    assert_eq!(other_owner.reused_module_literal_word(&selection), None);

    // Identical contents in another activation have a distinct source area.
    let unrelated = activate();
    let unrelated_selection = unrelated.select_role(&unrelated.roles()[0]).unwrap();
    assert_eq!(owner.reused_module_literal_word(&unrelated_selection), None);
    drop(unrelated_selection);
    drop(unrelated);

    for kind in [
        RegionSetCollectionKind::Minor,
        RegionSetCollectionKind::Full,
    ] {
        owner
            .compact_stopped_roots(&domain.lease, kind, &mut roots)
            .unwrap();
        assert_eq!(owner.reused_module_literal_word(&selection), Some(roots[0]));
    }
    roots.clear();
    owner
        .compact_stopped_roots(&domain.lease, RegionSetCollectionKind::Full, &mut roots)
        .unwrap();
    assert_eq!(owner.reused_module_literal_word(&selection), None);
    other_owner.close();
    owner.close();
}

#[test]
fn activated_nested_hamt_import_retains_only_store_owned_fragment_roots() {
    let domain = Domain::new();
    let nested = EtfTerm::Map(
        (0_u8..33)
            .map(|key| (EtfTerm::SmallInteger(key), EtfTerm::SmallInteger(key + 1)))
            .collect(),
    );
    let tuple = EtfTerm::Tuple(vec![EtfTerm::SmallInteger(73)]);
    let outer = EtfTerm::Map(
        (0_u8..33)
            .map(|key| {
                let value = match key {
                    0 => nested.clone(),
                    1 => tuple.clone(),
                    _ => EtfTerm::SmallInteger(key + 1),
                };
                (EtfTerm::SmallInteger(key), value)
            })
            .collect(),
    );
    let before = domain.lease.fragment_lifecycle_snapshot_for_test();
    let cohort = domain
        .lease
        .activate_module_literal_image(
            &[ModuleLiteralInput::etf(&outer)],
            module_literal_activation_identity(),
            |atom| Ok::<_, core::convert::Infallible>(atom_registry::intern_atom(&atom)),
        )
        .unwrap();
    cohort.enable_literal_area_admission_for_test();
    let activated = domain.lease.fragment_lifecycle_snapshot_for_test();
    assert_eq!(
        activated.live_registrations,
        before.live_registrations + 1,
        "activation retains one final source for the outer HAMT"
    );
    let mut first_owner = RegionSetOwner::build_empty(&domain.lease).unwrap();
    let mut first_commit = first_owner
        .install_prepared_same_vm_module_literal_batch(
            &domain.lease,
            Box::new([]),
            prepare_module_literal_batch(&cohort, &[0], &domain.lease),
            RegionSetFragmentInstallVHeapBase::default(),
        )
        .unwrap();
    drop(std::mem::take(&mut first_commit.literal_area_admissions));
    assert!(matches!(
        checked_map_root_kind(&first_owner, first_commit.exported_roots[0]),
        DirectMapAllocationKind::HamtHead { map_size: 33, .. }
    ));
    first_owner
        .with_term_ref(&domain.lease, first_commit.exported_roots[0], |_| ())
        .unwrap();

    let mut second_owner = RegionSetOwner::build_empty(&domain.lease).unwrap();
    let mut second_commit = second_owner
        .install_prepared_same_vm_module_literal_batch(
            &domain.lease,
            Box::new([]),
            prepare_module_literal_batch(&cohort, &[0], &domain.lease),
            RegionSetFragmentInstallVHeapBase::default(),
        )
        .unwrap();
    drop(std::mem::take(&mut second_commit.literal_area_admissions));
    assert!(matches!(
        checked_map_root_kind(&second_owner, second_commit.exported_roots[0]),
        DirectMapAllocationKind::HamtHead { map_size: 33, .. }
    ));
    let first_source = LiveB5Source::open(&first_owner).unwrap();
    let second_source = LiveB5Source::open(&second_owner).unwrap();
    let literal_reference = |root: ExecutionWord| {
        let DecodedExecutionWord::External(reference) = root.decode().unwrap() else {
            panic!("an activated map root uses its exact literal-area coordinate")
        };
        reference
    };
    let first_reference = literal_reference(first_commit.exported_roots[0]);
    let second_reference = literal_reference(second_commit.exported_roots[0]);
    let (_, first_area) = first_source
        .literal_area_binding(first_reference, RelocationWordLocation::Root(0))
        .unwrap();
    let (_, second_area) = second_source
        .literal_area_binding(second_reference, RelocationWordLocation::Root(0))
        .unwrap();
    assert!(first_area.same_source(second_area));
    let synthetic_zero_offset =
        ExecutionWord::external(ExternalKind::Boxed, first_reference.owner_slot(), 0).unwrap();
    let DecodedExecutionWord::External(zero_reference) = synthetic_zero_offset.decode().unwrap()
    else {
        panic!("the diagnostic cold root uses an External descriptor word")
    };
    assert_eq!(first_area.resolve_external_root(zero_reference), None);
    let retained_area = first_area.clone();
    let area_identity = first_area.fragment_identity();
    assert_eq!(
        first_area.resolve_external_root(first_reference),
        second_area.resolve_external_root(second_reference)
    );
    let assert_root_uses_area =
        |source: &LiveB5Source<'_>, area: &ResidentLiteralArea, root: ExecutionWord| {
            let DecodedExecutionWord::External(reference) = root.decode().unwrap() else {
                panic!("the imported map root retains its literal-area coordinate")
            };
            let (_, bound_area) = source
                .literal_area_binding(reference, RelocationWordLocation::Root(0))
                .unwrap();
            assert!(bound_area.same_source(area));
            let coordinate = bound_area
                .resolve_external_root(reference)
                .expect("the root resolves in its exact area binding");
            assert!(bound_area.contains_public_root(coordinate));
        };
    assert_root_uses_area(&first_source, first_area, first_commit.exported_roots[0]);
    assert_root_uses_area(&second_source, second_area, second_commit.exported_roots[0]);
    let mut roots = vec![first_commit.exported_roots[0]];
    let mut children = [ExecutionWord::nil(); 2];
    first_owner
        .with_owner_term_ref(roots[0], |map| {
            assert_eq!(
                map.visit_map_entries(|key, value| {
                    if let Some(index @ (0 | 1)) = key.as_small() {
                        children[index as usize] = value.word;
                    }
                    true
                })
                .unwrap(),
                Some(33)
            );
        })
        .unwrap();
    roots.extend(children);
    for kind in [
        None,
        Some(RegionSetCollectionKind::Minor),
        Some(RegionSetCollectionKind::Minor),
    ] {
        if let Some(kind) = kind {
            first_owner
                .compact_stopped_roots(&domain.lease, kind, &mut roots)
                .unwrap();
            let collected_source = LiveB5Source::open(&first_owner).unwrap();
            let DecodedExecutionWord::External(retained_reference) = roots[0].decode().unwrap()
            else {
                panic!("the retained map root keeps its literal-area source")
            };
            let (_, collected_area) = collected_source
                .literal_area_binding(retained_reference, RelocationWordLocation::Root(0))
                .unwrap();
            assert!(collected_area.same_source(&retained_area));
        }
        let repeated = first_owner
            .install_prepared_same_vm_module_literal_batch(
                &domain.lease,
                roots.clone().into_boxed_slice(),
                prepare_module_literal_batch(&cohort, &[0], &domain.lease),
                RegionSetFragmentInstallVHeapBase::default(),
            )
            .unwrap();
        if let Some(rewritten) = repeated.rewritten_existing_roots {
            roots = rewritten.into_vec();
        }
        assert_eq!(repeated.exported_roots.as_ref(), &[roots[0]]);
        first_owner
            .with_owner_term_ref(roots[0], |map| {
                assert_eq!(
                    map.visit_map_entries(|key, value| {
                        match key.as_small() {
                            Some(0) => {
                                assert_eq!(value.word, roots[1]);
                                assert_eq!(value.visit_map_entries(|_, _| true).unwrap(), Some(33));
                            }
                            Some(1) => {
                                assert_eq!(value.word, roots[2]);
                                assert_eq!(
                                    value
                                        .with_tuple_element(0, |field| field.as_small())
                                        .unwrap(),
                                    Some(Some(73))
                                );
                            }
                            _ => {}
                        }
                        true
                    })
                    .unwrap(),
                    Some(33)
                );
            })
            .unwrap();
    }
    second_owner
        .with_term_ref(&domain.lease, second_commit.exported_roots[0], |_| ())
        .unwrap();
    let retained = domain.lease.fragment_lifecycle_snapshot_for_test();
    assert_eq!(retained.live_registrations, before.live_registrations + 1);

    second_owner.close();
    drop(cohort);
    drop(retained_area);
    assert_eq!(
        domain
            .lease
            .fragment_lifecycle_snapshot_for_test()
            .live_registrations,
        before.live_registrations + 1
    );
    let DecodedExecutionWord::External(last_area_reference) = roots[0].decode().unwrap() else {
        panic!("the retained map root names its literal-area descriptor")
    };
    let area_slot_index = usize::try_from(last_area_reference.owner_slot() - 1).unwrap();
    roots.clear();
    // This Minor has no ordinary roots, so it reaches the Area only
    // through the implicit Old cold scan. Full then reclaims it.
    first_owner
        .compact_stopped_roots(&domain.lease, RegionSetCollectionKind::Minor, &mut roots)
        .unwrap();
    {
        let orphan_source = LiveB5Source::open(&first_owner).unwrap();
        let (slot, plan, record) = orphan_source.record_pointer(area_slot_index).unwrap();
        assert_eq!(slot.age, HeapObjectAge::Old);
        assert_eq!(plan.kind, DescriptorRecordKind::ResidentLiteralArea);
        assert_eq!(record.literal_area().fragment_identity(), area_identity);
    }
    let orphan_minor_retained = domain.lease.fragment_lifecycle_snapshot_for_test();
    assert_eq!(
        orphan_minor_retained.live_registrations,
        before.live_registrations + 1
    );
    first_owner
        .compact_stopped_roots(&domain.lease, RegionSetCollectionKind::Full, &mut roots)
        .unwrap();
    let full_retired = domain.lease.fragment_lifecycle_snapshot_for_test();
    assert_eq!(full_retired.live_registrations, before.live_registrations);
    assert_eq!(full_retired.retirements, activated.retirements + 1);
    first_owner.close();
    let retired = domain.lease.fragment_lifecycle_snapshot_for_test();
    assert_eq!(retired.live_registrations, before.live_registrations);
    assert_eq!(retired.retirements, activated.retirements + 1);
}

#[test]
fn activated_flat_literal_map_keeps_values_with_reordered_semantic_keys() {
    let domain = Domain::new();
    // Establish the map-key order independently of ETF input order. The
    // activation must carry each value with its key through that permutation.
    for atom in ["alpha_literal_key", "mu_literal_key", "zeta_literal_key"] {
        let _ = atom_registry::intern_atom(&Atom::known(atom));
    }
    let map = EtfTerm::Map(vec![
        (
            EtfTerm::Atom(Atom::known("zeta_literal_key")),
            EtfTerm::SmallInteger(203),
        ),
        (
            EtfTerm::Atom(Atom::known("alpha_literal_key")),
            EtfTerm::SmallInteger(101),
        ),
        (
            EtfTerm::Atom(Atom::known("mu_literal_key")),
            EtfTerm::SmallInteger(207),
        ),
    ]);
    let cohort = domain
        .lease
        .activate_module_literal_image(
            &[ModuleLiteralInput::etf(&map)],
            module_literal_activation_identity(),
            |atom| Ok::<_, core::convert::Infallible>(atom_registry::intern_atom(&atom)),
        )
        .unwrap();
    let prepared = prepare_module_literal_batch(&cohort, &[0], &domain.lease);
    let mut owner = RegionSetOwner::build_empty(&domain.lease).unwrap();

    // Activation reads the ETF map into its sealed Fragment, and this install
    // runs that source through the normal FragmentCopyPlan into the owner.
    let installed = owner
        .install_prepared_same_vm_module_literal_batch(
            &domain.lease,
            Box::new([]),
            prepared,
            RegionSetFragmentInstallVHeapBase::default(),
        )
        .unwrap();
    let root = installed.exported_roots[0];
    let DecodedExecutionWord::Direct(reference) = root.decode().unwrap() else {
        panic!("the FragmentCopyPlan publishes a resident map head");
    };
    let live = LiveB5Source::open(&owner).unwrap();
    let (space, start, _) = live
        .direct_coordinate(reference, RelocationWordLocation::Root(0))
        .unwrap();
    let allocation = DirectMapAllocationView::at(&live, space, start)
        .unwrap()
        .unwrap();
    assert_eq!(
        allocation.kind(),
        DirectMapAllocationKind::FlatMap { pair_count: 3 }
    );
    assert!(!allocation.is_private());

    let mut observed = Vec::new();
    owner
        .with_owner_term_ref(root, |term| {
            assert_eq!(
                term.visit_map_entries(|key, value| {
                    observed.push((
                        key.as_atom().unwrap().unwrap().as_str().to_owned(),
                        value.as_small().unwrap(),
                    ));
                    true
                })
                .unwrap(),
                Some(3)
            );
        })
        .unwrap();

    assert_eq!(
        observed,
        [
            ("alpha_literal_key".to_owned(), 101),
            ("mu_literal_key".to_owned(), 207),
            ("zeta_literal_key".to_owned(), 203),
        ]
    );
    owner.close();
}

#[test]
fn activated_direct_literal_graph_appends_without_relocating_retained_roots() {
    let domain = Domain::new();
    let literal = EtfTerm::Tuple(vec![
        EtfTerm::SmallInteger(73),
        EtfTerm::List {
            elements: vec![
                EtfTerm::Tuple(vec![EtfTerm::SmallInteger(7), EtfTerm::SmallInteger(9)]),
                EtfTerm::SmallInteger(11),
            ],
            tail: Box::new(EtfTerm::Tuple(vec![EtfTerm::SmallInteger(13)])),
        },
        EtfTerm::Binary(vec![0x12, 0x34, 0x56]),
        EtfTerm::BitBinary(erly_etf::BitBinary::new(vec![0xa0], 3).unwrap()),
    ]);
    let cohort = domain
        .lease
        .activate_module_literal_image(
            &[
                ModuleLiteralInput::etf(&literal),
                ModuleLiteralInput::etf(&EtfTerm::SmallInteger(7)),
                ModuleLiteralInput::etf(&EtfTerm::Atom(Atom::known("inline_literal_atom"))),
                ModuleLiteralInput::etf(&EtfTerm::Nil),
            ],
            module_literal_activation_identity(),
            |atom| Ok::<_, core::convert::Infallible>(atom_registry::intern_atom(&atom)),
        )
        .unwrap();
    let mut inline_owner = RegionSetOwner::build_empty(&domain.lease).unwrap();
    let inline_before = owner_projection_state(&inline_owner);
    assert_eq!(
        inline_owner.requested_bytes().unwrap(),
        size_of::<RegionSetCore>()
    );
    let prepared = prepare_module_literal_batch(&cohort, &[1, 2, 3], &domain.lease);
    let (prepared, failure) = inline_owner
        .try_install_prepared_direct_module_literal_batch_inner(
            &domain.lease,
            prepared,
            RegionSetFragmentInstallVHeapBase::default(),
            OwnedTermImportBatchFaultSelector::selected(
                OwnedTermImportBatchFaultPoint::BeforeOutputScratch,
            ),
            |_| {},
        )
        .err()
        .expect("the all-inline source still observes output-scratch refusal");
    assert!(!failure.retirement_incident);
    assert_eq!(owner_projection_state(&inline_owner), inline_before);
    let inline = match inline_owner.try_install_prepared_direct_module_literal_batch(
        &domain.lease,
        prepared,
        RegionSetFragmentInstallVHeapBase {
            young_binary_words: 41,
            old_binary_words: 43,
        },
        |_| {},
    ) {
        Ok(Ok(commit)) => commit,
        _ => panic!("inline literals fit a header-only owner without backing"),
    };
    assert!(inline.rewritten_existing_roots.is_none());
    assert!(!inline.retirement_incident);
    assert_eq!(inline.exported_roots.len(), 3);
    assert_eq!(inline.exported_roots[0], ExecutionWord::small(7).unwrap());
    assert_eq!(
        inline.exported_roots[1],
        ExecutionWord::atom(
            atom_registry::intern_atom(&Atom::known("inline_literal_atom")).index()
        )
        .unwrap()
    );
    assert_eq!(inline.exported_roots[2], ExecutionWord::nil());
    assert_eq!(inline.report.replacement_young_binary_words, 41);
    assert_eq!(inline.report.replacement_old_binary_words, 43);
    assert_eq!(owner_projection_state(&inline_owner), inline_before);
    inline_owner.close();
    let fixture = binary_graph_fixture(&domain);
    let descriptor = LiveB5Source::open(&fixture.owner).unwrap().descriptor;
    let grown = match fixture.owner.grow_stopped(
        fixture.roots,
        B5Growth {
            young_capacity: descriptor.young_capacity + 32,
            old_capacity: descriptor.old_capacity,
            cold_capacity: descriptor.cold_capacity,
        },
    ) {
        Ok(grown) => grown,
        Err(failure) => panic!("fixture growth refused: {:?}", failure.rejection),
    };
    let mut owner = grown.owner;
    let roots = grown.roots;
    let base = owner.scan_binary_vheap(&roots).unwrap();
    let before = owner_projection_state(&owner);
    // A foreign destination retains the exact batch for its original VM.
    let foreign = Domain::new();
    let batch = prepare_module_literal_batch(&cohort, &[0, 0], &domain.lease);
    let (batch, refusal) = owner
        .try_install_prepared_direct_module_literal_batch(
            &foreign.lease,
            batch,
            RegionSetFragmentInstallVHeapBase::default(),
            |_| {},
        )
        .err()
        .expect("a foreign destination must refuse");
    assert_eq!(
        refusal.rejection,
        RegionSetFragmentInstallRejection::SourceVmMismatch
    );
    assert!(!refusal.retirement_incident);
    assert_eq!(batch.len(), 2);
    assert_eq!(owner_projection_state(&owner), before);
    assert!(!batch.retire_contained());

    // Capacity refusal preserves the source for the ordinary complete-root
    // transaction. This separate owner genuinely has no resident roots.
    let mut empty = RegionSetOwner::build_empty(&domain.lease).unwrap();
    let empty_before = owner_projection_state(&empty);
    let batch = prepare_module_literal_batch(&cohort, &[0, 0], &domain.lease);
    let batch = match empty.try_install_prepared_direct_module_literal_batch(
        &domain.lease,
        batch,
        RegionSetFragmentInstallVHeapBase::default(),
        |_| {},
    ) {
        Ok(Err(batch)) => batch,
        _ => panic!("an empty owner needs the ordinary capacity fallback"),
    };
    assert_eq!(owner_projection_state(&empty), empty_before);
    assert_eq!(batch.len(), 2);
    let fallback = empty
        .install_prepared_same_vm_module_literal_batch(
            &domain.lease,
            Box::new([]),
            batch,
            RegionSetFragmentInstallVHeapBase::default(),
        )
        .unwrap();
    assert_eq!(
        fallback.exported_roots[0].raw(),
        fallback.exported_roots[1].raw()
    );
    empty
        .with_term_ref(&domain.lease, fallback.exported_roots[0], |_| ())
        .unwrap();
    empty.close();

    for fault in [
        FragmentHeapCopyFaultPoint::AfterPlanning,
        FragmentHeapCopyFaultPoint::AfterImportedWord(1),
        FragmentHeapCopyFaultPoint::AfterImportedWord(22),
        FragmentHeapCopyFaultPoint::AfterImportedStartByte(1),
        FragmentHeapCopyFaultPoint::AfterExportedRoot(1),
        FragmentHeapCopyFaultPoint::AfterCandidateValidation,
        FragmentHeapCopyFaultPoint::BeforeFinalMatch,
        FragmentHeapCopyFaultPoint::BeforeSwap,
    ] {
        let batch = prepare_module_literal_batch(&cohort, &[0, 0], &domain.lease);
        let (batch, failure) = owner
            .try_install_prepared_direct_module_literal_batch_inner(
                &domain.lease,
                batch,
                RegionSetFragmentInstallVHeapBase {
                    young_binary_words: base.young_words,
                    old_binary_words: base.old_words,
                },
                OwnedTermImportBatchFaultSelector::selected(OwnedTermImportBatchFaultPoint::Copy(
                    fault,
                )),
                |_| {},
            )
            .err()
            .unwrap_or_else(|| panic!("direct shortcut must refuse at {fault:?}"));
        assert!(!failure.retirement_incident);
        assert_eq!(owner_projection_state(&owner), before);
        assert_eq!(batch.len(), 2);
        // Retry the same returned receipt through the ordinary transaction.
        assert!(
            owner
                .install_prepared_same_vm_module_literal_batch_with_fault(
                    &domain.lease,
                    roots.clone(),
                    batch,
                    RegionSetFragmentInstallVHeapBase {
                        young_binary_words: base.young_words,
                        old_binary_words: base.old_words,
                    },
                    OwnedTermImportBatchFaultPoint::Copy(fault),
                )
                .is_err()
        );
        assert_eq!(owner_projection_state(&owner), before);
        assert!(
            owner
                .install_prepared_same_vm_module_literal_batch_with_fault(
                    &domain.lease,
                    roots.clone(),
                    prepare_module_literal_batch(&cohort, &[0, 0], &domain.lease),
                    RegionSetFragmentInstallVHeapBase {
                        young_binary_words: base.young_words,
                        old_binary_words: base.old_words,
                    },
                    OwnedTermImportBatchFaultPoint::Copy(fault),
                )
                .is_err(),
            "direct graph import must refuse at {fault:?}"
        );
        assert_eq!(owner_projection_state(&owner), before);
    }
    let prepared = prepare_module_literal_batch(&cohort, &[0, 0], &domain.lease);
    let commit = owner
        .try_install_prepared_direct_module_literal_batch(
            &domain.lease,
            prepared,
            RegionSetFragmentInstallVHeapBase {
                young_binary_words: base.young_words,
                old_binary_words: base.old_words,
            },
            |_| {},
        )
        .unwrap_or_else(|(_, failure)| panic!("direct install refused: {failure:?}"))
        .unwrap_or_else(|_| panic!("the reserved direct tail must fit"));
    assert!(commit.rewritten_existing_roots.is_none());
    let after = owner_projection_state(&owner);
    assert_eq!(after.base_address, before.base_address);
    assert_eq!(after.requested_bytes, before.requested_bytes);
    assert_eq!(
        after.requested_bytes,
        super::b5_families::physical_requested_bytes(&owner)
    );
    assert_eq!(after.descriptors, before.descriptors);
    assert_eq!(after.descriptor.cold_len, before.descriptor.cold_len);
    assert_eq!(after.descriptor.young_len, before.descriptor.young_len + 22);
    for (previous, current) in before.direct_words.iter().zip(after.direct_words.iter()) {
        if previous.0 == DirectSpace::Old || previous.1 < before.descriptor.young_len {
            assert_eq!(previous, current);
        }
    }
    for root in roots.iter().copied() {
        owner.with_term_ref(&domain.lease, root, |_| ()).unwrap();
    }
    assert_eq!(commit.exported_roots.len(), 2);
    assert_eq!(commit.exported_roots[0], commit.exported_roots[1]);
    assert_eq!(
        commit.report.replacement_young_binary_words,
        base.young_words
    );
    assert_eq!(commit.report.replacement_old_binary_words, base.old_words);
    assert_eq!(commit.report.imported_young_binary_words, 0);
    assert_eq!(commit.report.imported_young_binary_leases, 0);
    assert_eq!(commit.report.imported_allocation_words, 0);
    owner
        .with_owner_term_ref(commit.exported_roots[0], |tuple| {
            assert_eq!(tuple.tuple_arity().unwrap(), Some(4));
            tuple
                .with_tuple_element(2, |binary| {
                    assert_eq!(binary.bitstring_bit_len().unwrap(), Some(24));
                    let mut bytes = [0; 3];
                    assert!(binary.copy_binary_window(0, &mut bytes).unwrap());
                    assert_eq!(bytes, [0x12, 0x34, 0x56]);
                })
                .unwrap()
                .unwrap();
            tuple
                .with_tuple_element(3, |bits| {
                    assert_eq!(bits.bitstring_bit_len().unwrap(), Some(3));
                    let mut builder = BinaryBuilder::try_with_bit_capacity(3).unwrap();
                    assert_eq!(
                        bits.push_bitstring_into(&mut builder, None, 1)
                            .unwrap()
                            .unwrap(),
                        3
                    );
                    assert_eq!(builder.finish_bits(), (vec![0xa0], 3));
                })
                .unwrap()
                .unwrap();
            tuple
                .with_tuple_element(0, |value| assert_eq!(value.as_small(), Some(73)))
                .unwrap()
                .unwrap();
            tuple
                .with_tuple_element(1, |list| {
                    list.with_cons(|head, tail| {
                        assert_eq!(head.tuple_arity().unwrap(), Some(2));
                        head.with_tuple_element(0, |value| assert_eq!(value.as_small(), Some(7)))
                            .unwrap()
                            .unwrap();
                        head.with_tuple_element(1, |value| assert_eq!(value.as_small(), Some(9)))
                            .unwrap()
                            .unwrap();
                        tail.with_cons(|head, tail| {
                            assert_eq!(head.as_small(), Some(11));
                            assert_eq!(tail.tuple_arity().unwrap(), Some(1));
                            tail.with_tuple_element(0, |value| {
                                assert_eq!(value.as_small(), Some(13))
                            })
                            .unwrap()
                            .unwrap();
                        })
                        .unwrap()
                        .unwrap();
                    })
                    .unwrap()
                    .unwrap();
                })
                .unwrap()
                .unwrap();
        })
        .unwrap();
    assert_eq!(owner.scan_binary_vheap(&roots).unwrap(), base);
    let original_root_count = roots.len();
    let mut all_roots = roots.into_vec();
    all_roots.extend(commit.exported_roots.iter().copied());
    let collected = owner
        .collect_stopped(all_roots.into_boxed_slice())
        .ok()
        .expect("complete roots preserve the copied graph through collection");
    assert_eq!(collected.retirement_incident, None);
    assert_eq!(
        collected.roots[original_root_count],
        collected.roots[original_root_count + 1]
    );
    // The direct tail is a copy, so it cannot qualify a later module-literal
    // reuse even while the copied graph remains rooted.
    let before_reimport = owner_projection_state(&collected.owner);
    let copied_origin_missing = collected
        .owner
        .try_reuse_activated_module_literals(
            &domain.lease,
            2,
            |_| {
                cohort
                    .select_role(&cohort.roles()[0])
                    .ok_or(crate::ModuleLiteralValueBatchPreparationRejection::InvalidRole)
            },
            |_| {},
        )
        .unwrap()
        .is_none();
    assert!(
        copied_origin_missing,
        "a copied coordinate is not a module-literal origin"
    );
    assert_eq!(owner_projection_state(&collected.owner), before_reimport);
    let selection = cohort
        .select_role(&cohort.roles()[0])
        .expect("the cohort lends its first role");
    assert_eq!(
        collected.owner.reused_module_literal_word(&selection),
        None,
        "the inline query declines a copied coordinate"
    );
    assert_eq!(owner_projection_state(&collected.owner), before_reimport);
    let missing = RegionSetOwner::build_empty(&domain.lease).unwrap();
    let missing_before = owner_projection_state(&missing);
    assert!(
        missing
            .try_reuse_activated_module_literals(
                &domain.lease,
                2,
                |_| cohort
                    .select_role(&cohort.roles()[0])
                    .ok_or(crate::ModuleLiteralValueBatchPreparationRejection::InvalidRole),
                |_| {},
            )
            .unwrap()
            .is_none()
    );
    assert_eq!(owner_projection_state(&missing), missing_before);
    assert!(
        missing.reused_module_literal_word(&selection).is_none(),
        "the inline query declines a literal that was never copied"
    );
    assert_eq!(owner_projection_state(&missing), missing_before);
    missing.close();
    let foreign = Domain::new();
    let refusal = collected
        .owner
        .try_reuse_activated_module_literals(
            &foreign.lease,
            2,
            |_| {
                cohort
                    .select_role(&cohort.roles()[0])
                    .ok_or(crate::ModuleLiteralValueBatchPreparationRejection::InvalidRole)
            },
            |_| {},
        )
        .unwrap_err();
    assert!(matches!(
        refusal.rejection,
        RegionSetFragmentInstallRejection::TermDomain(_)
            | RegionSetFragmentInstallRejection::SourceVmMismatch
    ));
    assert_eq!(owner_projection_state(&collected.owner), before_reimport);
    drop(cohort);

    let original_roots = collected.roots[..original_root_count]
        .to_vec()
        .into_boxed_slice();
    let collected = collected
        .owner
        .collect_stopped(original_roots)
        .ok()
        .expect("dropping literal roots collects their weak origins");
    assert_eq!(collected.retirement_incident, None);
    collected.owner.close();

    // Canonical direct maps carry their map head and key tuple in the direct
    // tail. The external fun remains a cold descriptor.
    let empty_maps = EtfTerm::Tuple(vec![EtfTerm::Map(Vec::new()), EtfTerm::Map(Vec::new())]);
    let nonempty_map = EtfTerm::Map(vec![(
        EtfTerm::SmallInteger(0),
        EtfTerm::List {
            elements: vec![EtfTerm::SmallInteger(0)],
            tail: Box::new(EtfTerm::Nil),
        },
    )]);
    let external_fun = EtfTerm::Export(erly_etf::Export {
        module: Atom::known("maps"),
        function: Atom::known("remove"),
        arity: 2,
    });
    let mixed_literal = EtfTerm::Tuple(vec![nonempty_map.clone(), external_fun.clone()]);
    let cohort = domain
        .lease
        .activate_module_literal_image(
            &[
                ModuleLiteralInput::etf(&empty_maps),
                ModuleLiteralInput::etf(&nonempty_map),
                ModuleLiteralInput::etf(&external_fun),
                ModuleLiteralInput::etf(&mixed_literal),
            ],
            module_literal_activation_identity(),
            |atom| Ok::<_, core::convert::Infallible>(atom_registry::intern_atom(&atom)),
        )
        .unwrap();
    for literal_index in 0..4 {
        let faults = if literal_index == 0 {
            vec![
                None,
                Some(FragmentHeapCopyFaultPoint::AfterImportedWord(1)),
                Some(FragmentHeapCopyFaultPoint::AfterImportedWord(9)),
                Some(FragmentHeapCopyFaultPoint::BeforeSwap),
            ]
        } else if literal_index == 1 {
            vec![
                None,
                Some(FragmentHeapCopyFaultPoint::AfterImportedWord(1)),
                Some(FragmentHeapCopyFaultPoint::AfterImportedWord(4)),
                Some(FragmentHeapCopyFaultPoint::AfterImportedWord(8)),
                Some(FragmentHeapCopyFaultPoint::BeforeSwap),
            ]
        } else {
            vec![
                None,
                Some(FragmentHeapCopyFaultPoint::BeforeFunDestinationChildrenBox),
                Some(FragmentHeapCopyFaultPoint::BeforeSwap),
            ]
        };
        for fault in faults {
            let refuse_before_swap = fault.is_some();
            let fixture = binary_graph_fixture(&domain);
            let descriptor = LiveB5Source::open(&fixture.owner).unwrap().descriptor;
            let (literal_direct_words, literal_cold_slots) = match literal_index {
                0 => (3 + 2 * 3, 0),     // tuple plus two empty FlatMaps
                1 => (4 + 2 + 2, 0),     // one-pair map, key tuple, and list cons
                2 => (0, 1),             // external fun descriptor
                3 => (3 + 4 + 2 + 2, 1), // tuple, one-pair map, keys, list, fun
                _ => unreachable!(),
            };
            let grown = match fixture.owner.grow_stopped(
                fixture.roots,
                B5Growth {
                    young_capacity: descriptor.young_capacity + literal_direct_words,
                    old_capacity: descriptor.old_capacity,
                    cold_capacity: descriptor.cold_capacity + literal_cold_slots,
                },
            ) {
                Ok(grown) => grown,
                Err(failure) => {
                    panic!("literal fixture growth refused: {:?}", failure.rejection)
                }
            };
            let mut owner = grown.owner;
            let roots = grown.roots;
            let base = owner.scan_binary_vheap(&roots).unwrap();
            let binary_base = RegionSetFragmentInstallVHeapBase {
                young_binary_words: base.young_words,
                old_binary_words: base.old_words,
            };
            let before = owner_projection_state(&owner);
            let prepared = prepare_module_literal_batch(
                &cohort,
                &[literal_index, literal_index],
                &domain.lease,
            );
            let commit = if refuse_before_swap {
                let (prepared, failure) = owner
                    .try_install_prepared_direct_module_literal_batch_inner(
                        &domain.lease,
                        prepared,
                        binary_base,
                        OwnedTermImportBatchFaultSelector::selected(
                            OwnedTermImportBatchFaultPoint::Copy(
                                fault.expect("the refusal case selects one precommit fault"),
                            ),
                        ),
                        |_| {},
                    )
                    .err()
                    .expect("the combined literal tail observes its selected precommit fault");
                assert!(!failure.retirement_incident);
                assert_eq!(prepared.len(), 2);
                assert_eq!(owner_projection_state(&owner), before);
                owner
                    .install_prepared_same_vm_module_literal_batch(
                        &domain.lease,
                        roots.clone(),
                        prepared,
                        binary_base,
                    )
                    .unwrap()
            } else {
                let commit = owner
                    .try_install_prepared_direct_module_literal_batch(
                        &domain.lease,
                        prepared,
                        binary_base,
                        |_| {},
                    )
                    .unwrap_or_else(|(_, failure)| panic!("combined literal refused: {failure:?}"))
                    .unwrap_or_else(|_| panic!("the reserved combined literal tail fits"));
                assert!(commit.rewritten_existing_roots.is_none());
                commit
            };
            assert!(!commit.retirement_incident);
            let after = owner_projection_state(&owner);
            if !refuse_before_swap {
                assert_eq!(after.base_address, before.base_address);
                assert_eq!(
                    after.requested_bytes,
                    before.requested_bytes
                        + if literal_index >= 2 {
                            size_of::<ResidentFunDescriptor>()
                        } else {
                            0
                        }
                );
                assert_eq!(
                    after.requested_bytes,
                    super::b5_families::physical_requested_bytes(&owner)
                );
                assert_eq!(
                    after.descriptor.young_len,
                    before.descriptor.young_len + literal_direct_words
                );
                assert_eq!(
                    after.descriptor.cold_len,
                    before.descriptor.cold_len + literal_cold_slots
                );
                assert_eq!(
                    &after.descriptors[..before.descriptors.len()],
                    before.descriptors.as_ref()
                );
                let retained_words: Vec<_> = after
                    .direct_words
                    .iter()
                    .filter(|word| {
                        word.0 == DirectSpace::Old || word.1 < before.descriptor.young_len
                    })
                    .copied()
                    .collect();
                let initialized_before: Vec<_> = before
                    .direct_words
                    .iter()
                    .filter(|word| {
                        word.0 == DirectSpace::Old || word.1 < before.descriptor.young_len
                    })
                    .copied()
                    .collect();
                assert_eq!(retained_words, initialized_before);
            }
            let current_roots = if refuse_before_swap {
                commit
                    .rewritten_existing_roots
                    .as_deref()
                    .expect("the complete-root fallback returns rewritten roots")
            } else {
                roots.as_ref()
            };
            assert_eq!(current_roots.len(), roots.len());
            assert_eq!(current_roots[0], current_roots[1]);
            for root in current_roots.iter().copied() {
                owner.with_term_ref(&domain.lease, root, |_| ()).unwrap();
            }
            owner
                .with_term_ref(&domain.lease, current_roots[0], |tuple| {
                    assert_eq!(tuple.tuple_arity().unwrap(), Some(4));
                })
                .unwrap();
            assert_eq!(owner.scan_binary_vheap(current_roots).unwrap(), base);
            assert_eq!(
                commit.report.replacement_young_binary_words,
                base.young_words
            );
            assert_eq!(commit.report.replacement_old_binary_words, base.old_words);
            assert_eq!(commit.report.imported_young_binary_words, 0);
            assert_eq!(commit.exported_roots.len(), 2);
            assert_eq!(commit.exported_roots[0], commit.exported_roots[1]);
            let root = commit.exported_roots[0];
            let (map_roots, fun_root) = match literal_index {
                0 => {
                    let maps = owner
                        .with_owner_term_ref(root, |tuple| {
                            assert_eq!(tuple.tuple_arity().unwrap(), Some(2));
                            [
                                tuple.tuple_element_word(0).unwrap().unwrap(),
                                tuple.tuple_element_word(1).unwrap().unwrap(),
                            ]
                        })
                        .unwrap();
                    (maps.into_iter().collect::<Vec<_>>(), None)
                }
                1 => (vec![root], None),
                2 => (Vec::new(), Some(root)),
                3 => {
                    let (map, fun) = owner
                        .with_owner_term_ref(root, |tuple| {
                            assert_eq!(tuple.tuple_arity().unwrap(), Some(2));
                            (
                                tuple.tuple_element_word(0).unwrap().unwrap(),
                                tuple.tuple_element_word(1).unwrap().unwrap(),
                            )
                        })
                        .unwrap();
                    (vec![map], Some(fun))
                }
                _ => unreachable!(),
            };
            let expected_pairs = if literal_index == 0 { 0 } else { 1 };
            for map_root in map_roots {
                assert_eq!(
                    checked_map_root_kind(&owner, map_root),
                    DirectMapAllocationKind::FlatMap {
                        pair_count: expected_pairs
                    }
                );
                let entries = owner
                    .with_owner_term_ref(map_root, |map| {
                        let mut entries = Vec::new();
                        assert_eq!(
                            map.visit_map_entries(|key, value| {
                                entries.push((key.as_small().unwrap(), value.word));
                                true
                            })
                            .unwrap(),
                            Some(expected_pairs)
                        );
                        entries
                    })
                    .unwrap();
                if expected_pairs == 1 {
                    assert_eq!(entries[0].0, 0);
                    owner
                        .with_owner_term_ref(entries[0].1, |list| {
                            list.with_cons(|head, tail| {
                                assert_eq!(head.as_small(), Some(0));
                                assert!(tail.is_nil());
                            })
                            .unwrap()
                            .unwrap();
                        })
                        .unwrap();
                }
            }
            if let Some(fun_root) = fun_root {
                owner
                    .with_owner_term_ref(fun_root, |fun| {
                        let Some(fun) = fun.fun_metadata().unwrap() else {
                            panic!("the literal retains its external fun descriptor");
                        };
                        assert_eq!(fun.kind, FunKind::External);
                        assert_eq!(fun.module.atom().as_str(), "maps");
                        assert_eq!(fun.function.atom().as_str(), "remove");
                        assert_eq!(fun.arity, 2);
                        assert_eq!(fun.environment_len, 0);
                        assert!(fun.creator.is_none());
                        assert!(fun.new_uniq.is_none());
                        assert_eq!(fun.fun_label, u32::MAX);
                        assert_eq!((fun.index, fun.old_index, fun.old_uniq), (0, 0, 0));
                    })
                    .unwrap();
            }
            owner.close();
        }
    }
    drop(cohort);

    // Exact object-start qualification includes scalar and binary descendants,
    // which are valid origins even though they are not term containers.
    let mixed = EtfTerm::Tuple(vec![
        EtfTerm::Float(erly_etf::EtfFloat::try_from(1.25).unwrap()),
        EtfTerm::Binary(vec![7; 80]),
    ]);
    let cohort = domain
        .lease
        .activate_module_literal_image(
            &[ModuleLiteralInput::etf(&mixed)],
            module_literal_activation_identity(),
            |atom| Ok::<_, core::convert::Infallible>(atom_registry::intern_atom(&atom)),
        )
        .unwrap();
    cohort.enable_literal_area_admission_for_test();
    let mut owner = RegionSetOwner::build_empty(&domain.lease).unwrap();
    let mut installed = owner
        .install_prepared_same_vm_module_literal_batch(
            &domain.lease,
            Box::new([]),
            prepare_module_literal_batch(&cohort, &[0], &domain.lease),
            RegionSetFragmentInstallVHeapBase::default(),
        )
        .unwrap();
    let root = installed.exported_roots[0];
    drop(std::mem::take(&mut installed.literal_area_admissions));
    let children = owner
        .with_owner_term_ref(root, |tuple| {
            assert_eq!(tuple.tuple_arity().unwrap(), Some(2));
            [
                tuple.tuple_element_word(0).unwrap().unwrap(),
                tuple.tuple_element_word(1).unwrap().unwrap(),
            ]
        })
        .unwrap();
    owner
        .with_owner_term_ref(children[0], |float| {
            assert_eq!(float.exact_f64().unwrap(), Some(1.25));
        })
        .unwrap();
    owner
        .with_owner_term_ref(children[1], |binary| {
            assert_eq!(binary.as_binary_bytes().unwrap(), Some(vec![7; 80]));
        })
        .unwrap();
    let source = LiveB5Source::open(&owner).unwrap();
    let root_words = [root, children[0], children[1]];
    let DecodedExecutionWord::External(root_reference) = root_words[0].decode().unwrap() else {
        panic!("admitted mixed literal roots retain the original area")
    };
    let (_, area) = source
        .literal_area_binding(root_reference, RelocationWordLocation::Root(0))
        .unwrap();
    let tuple_coordinate = area
        .resolve_external_root(root_reference)
        .expect("the selected tuple resolves to its original area coordinate");
    for word in root_words {
        let DecodedExecutionWord::External(reference) = word.decode().unwrap() else {
            panic!("each mixed literal object retains its original area root")
        };
        let (_, bound_area) = source
            .literal_area_binding(reference, RelocationWordLocation::Root(0))
            .unwrap();
        assert!(bound_area.same_source(area));
        let coordinate = bound_area
            .resolve_external_root(reference)
            .expect("the imported coordinate names an exact public object start");
        assert!(bound_area.contains_public_root(coordinate));
        if word != root_words[0] {
            assert_ne!(coordinate, tuple_coordinate);
        }
    }
    let detached = owner
        .detach_fragment_root_batch_for_test(&domain.lease, &[root])
        .result
        .expect("the exact public area root remains valid on detach");
    assert_eq!(
        detached
            .report
            .literal_origin_metadata_requested_allocations,
        1
    );
    drop(detached);
    owner.close();
}

#[test]
fn activated_empty_map_import_reuses_its_exact_literal_alias() {
    let domain = Domain::new();
    let lifecycle_before = domain.lease.fragment_lifecycle_snapshot_for_test();
    let literal = EtfTerm::Map(Vec::new());
    // The unselected sibling gives the literal source a retained HAMT
    // cohort edge, which must retire inside the same selected terminal.
    let sibling = EtfTerm::Map(
        (0_u8..33)
            .map(|key| (EtfTerm::SmallInteger(key), EtfTerm::SmallInteger(key + 1)))
            .collect(),
    );
    let cohort = domain
        .lease
        .activate_module_literal_image(
            &[
                ModuleLiteralInput::etf(&literal),
                ModuleLiteralInput::etf(&sibling),
            ],
            module_literal_activation_identity(),
            |atom| Ok::<_, core::convert::Infallible>(atom_registry::intern_atom(&atom)),
        )
        .unwrap();
    cohort.enable_literal_area_admission_for_test();
    let activated = domain.lease.fragment_lifecycle_snapshot_for_test();
    let fixture = binary_graph_fixture(&domain);
    let descriptor = LiveB5Source::open(&fixture.owner).unwrap().descriptor;
    let grown = match fixture.owner.grow_stopped(
        fixture.roots,
        B5Growth {
            young_capacity: descriptor.young_capacity,
            old_capacity: descriptor.old_capacity,
            cold_capacity: descriptor.cold_capacity + 4,
        },
    ) {
        Ok(grown) => grown,
        Err(failure) => panic!("fixture growth refused: {:?}", failure.rejection),
    };
    let mut owner = grown.owner;
    let roots = grown.roots;
    let base = owner.scan_binary_vheap(&roots).unwrap();
    let before = owner_projection_state(&owner);
    for fault in [
        FragmentHeapCopyFaultPoint::AfterPlanning,
        FragmentHeapCopyFaultPoint::AfterImportedRecord(1),
        FragmentHeapCopyFaultPoint::AfterImportedSlot(1),
        FragmentHeapCopyFaultPoint::AfterCandidateValidation,
        FragmentHeapCopyFaultPoint::BeforeFinalMatch,
        FragmentHeapCopyFaultPoint::BeforeSwap,
    ] {
        assert!(
            owner
                .install_prepared_same_vm_module_literal_batch_with_fault(
                    &domain.lease,
                    roots.clone(),
                    prepare_module_literal_batch(&cohort, &[0, 0], &domain.lease),
                    RegionSetFragmentInstallVHeapBase {
                        young_binary_words: base.young_words,
                        old_binary_words: base.old_words
                    },
                    OwnedTermImportBatchFaultPoint::Copy(fault),
                )
                .is_err(),
            "empty-map import must refuse at {fault:?}"
        );
        assert_eq!(owner_projection_state(&owner), before);
    }
    let mut commit = owner
        .install_prepared_same_vm_module_literal_batch(
            &domain.lease,
            roots.clone(),
            prepare_module_literal_batch(&cohort, &[0, 0], &domain.lease),
            RegionSetFragmentInstallVHeapBase {
                young_binary_words: base.young_words,
                old_binary_words: base.old_words,
            },
        )
        .unwrap();
    let after = owner_projection_state(&owner);
    assert_eq!(
        after.base_address, before.base_address,
        "the pre-grown empty-map import moved the core; requested bytes {} -> {}",
        before.requested_bytes, after.requested_bytes
    );
    assert_eq!(owner.live_header().unwrap().literal_area_slots.len(), 1);
    assert_eq!(
        after.requested_bytes,
        before.requested_bytes + size_of::<(usize, u32)>()
    );
    assert_eq!(
        after.requested_bytes,
        super::b5_families::physical_requested_bytes(&owner)
    );
    assert_eq!(after.direct_words, before.direct_words);
    assert_eq!(after.descriptor.cold_len, before.descriptor.cold_len + 1);
    assert_eq!(
        &after.descriptors[..before.descriptors.len()],
        before.descriptors.as_ref()
    );
    assert!(matches!(
        checked_map_root_kind(&owner, commit.exported_roots[0]),
        DirectMapAllocationKind::FlatMap { pair_count: 0 }
    ));
    let source = LiveB5Source::open(&owner).unwrap();
    let DecodedExecutionWord::External(reference) = commit.exported_roots[0].decode().unwrap()
    else {
        panic!("a live empty module map keeps its exact literal-area coordinate")
    };
    let area_record_index = usize::try_from(reference.owner_slot() - 1).unwrap();
    let (_, area) = source
        .literal_area_binding(reference, RelocationWordLocation::Root(0))
        .unwrap();
    let coordinate = area
        .resolve_external_root(reference)
        .expect("the binding names the original empty map object");
    assert!(area.contains_public_root(coordinate));
    assert!(matches!(
        after.descriptors.last(),
        Some(DescriptorProjectionState::LiteralArea { roots, .. })
            if roots.contains(&coordinate)
    ));
    assert_eq!(
        commit.rewritten_existing_roots.as_deref(),
        Some(roots.as_ref())
    );
    assert_eq!(commit.exported_roots.len(), 2);
    assert_eq!(commit.exported_roots[0], commit.exported_roots[1]);
    assert_eq!(
        commit.report.replacement_young_binary_words,
        base.young_words
    );
    assert_eq!(commit.report.replacement_old_binary_words, base.old_words);
    assert_eq!(commit.report.imported_young_binary_words, 0);
    assert_eq!(after.descriptor.cold_len, before.descriptor.cold_len + 1);
    drop(std::mem::take(&mut commit.literal_area_admissions));
    let prepared = prepare_module_literal_batch(&cohort, &[0], &domain.lease);
    // The owner binding remains the source owner when the second alias is
    // imported, so its retirement fault is consumed at final owner teardown.
    drop(cohort);
    assert_eq!(
        domain
            .lease
            .fragment_lifecycle_snapshot_for_test()
            .live_registrations,
        lifecycle_before.live_registrations + 1,
        "the owner binding keeps its original literal source alive"
    );
    // Native execution checks the contained panic incident at the final
    // descriptor terminal. Strict Miri checks actual source release without
    // its intentionally forgotten panic payload triggering the leak check.
    let faults = if cfg!(miri) {
        OwnedTermImportBatchFaultSelector::default()
    } else {
        OwnedTermImportBatchFaultSelector::selected(OwnedTermImportBatchFaultPoint::Copy(
            FragmentHeapCopyFaultPoint::PanicOnSourceRetirement,
        ))
    };
    let mut next = owner
        .install_prepared_same_vm_module_literal_batch_inner(
            &domain.lease,
            roots,
            prepared,
            RegionSetFragmentInstallVHeapBase {
                young_binary_words: base.young_words,
                old_binary_words: base.old_words,
            },
            faults,
        )
        .unwrap();
    // The same activated literal origin preserves its existing alias.
    assert_eq!(next.exported_roots[0], commit.exported_roots[0]);
    assert_eq!(owner_projection_state(&owner), after);
    assert!(!next.retirement_incident);
    for root in [commit.exported_roots[0], next.exported_roots[0]] {
        owner.with_owner_term_ref(root, |_| ()).unwrap();
    }
    assert_eq!(
        domain
            .lease
            .fragment_lifecycle_snapshot_for_test()
            .live_registrations,
        lifecycle_before.live_registrations + 1,
        "the resident area binding remains the final source owner"
    );
    drop(std::mem::take(&mut next.literal_area_admissions));
    assert_eq!(
        domain
            .lease
            .fragment_lifecycle_snapshot_for_test()
            .live_registrations,
        lifecycle_before.live_registrations + 1,
        "dropping the second import guard cannot retire the resident binding"
    );
    // The resident binding is the final source owner. Exercise the core's
    // actual contained record-retirement boundary before closing the empty
    // owner shell.
    let final_incident = owner
        .core
        .as_deref_mut()
        .expect("the owner retains its core until close")
        .retire_records();
    assert_eq!(
        final_incident,
        (!cfg!(miri)).then_some(B5RetirementIncident::Descriptor(area_record_index))
    );
    owner.close();
    let retired = domain.lease.fragment_lifecycle_snapshot_for_test();
    assert_eq!(
        retired.live_registrations,
        lifecycle_before.live_registrations
    );
    assert_eq!(retired.retirements, activated.retirements + 1);
}

#[test]
fn activated_module_literal_hamt_faults_retire_temporary_stores_atomically() {
    for fault in [
        FragmentHeapCopyFaultPoint::AfterPlanning,
        FragmentHeapCopyFaultPoint::AfterImportedWord(1),
        FragmentHeapCopyFaultPoint::AfterImportedWord(189),
        FragmentHeapCopyFaultPoint::AfterCandidateValidation,
        FragmentHeapCopyFaultPoint::BeforeFinalMatch,
        FragmentHeapCopyFaultPoint::BeforeSwap,
    ] {
        let domain = Domain::new();
        let fragments = HamtFragmentDomain::new(&domain.vm);
        let literal = EtfTerm::Map(
            (0_u8..33)
                .map(|key| {
                    (
                        EtfTerm::SmallInteger(key),
                        EtfTerm::Tuple(vec![EtfTerm::SmallInteger(key + 1)]),
                    )
                })
                .collect(),
        );
        let lifecycle_before = domain.lease.fragment_lifecycle_snapshot_for_test();
        let cohort = domain
            .lease
            .activate_module_literal_image(
                &[ModuleLiteralInput::etf(&literal)],
                module_literal_activation_identity(),
                |atom| Ok::<_, core::convert::Infallible>(atom_registry::intern_atom(&atom)),
            )
            .unwrap();
        let prepared = prepare_module_literal_batch(&cohort, &[0], &domain.lease);

        let mut owner = RegionSetOwner::build_empty(&domain.lease).unwrap();
        let (existing_fragment, _) = fragments.sealed_tuple(&[41]);
        let installed = owner
            .install_fragment_root_batch(
                &domain.lease,
                Box::new([]),
                existing_fragment,
                1,
                RegionSetFragmentInstallVHeapBase::default(),
            )
            .unwrap();
        let existing = installed.exported_roots[0];
        let owner_before = owner_projection_state(&owner);
        let failure = owner
            .install_prepared_same_vm_module_literal_batch_with_fault(
                &domain.lease,
                Box::new([existing]),
                prepared,
                RegionSetFragmentInstallVHeapBase {
                    young_binary_words: 7,
                    old_binary_words: 11,
                },
                OwnedTermImportBatchFaultPoint::Copy(fault),
            )
            .unwrap_err();
        assert_eq!(
            failure.rejection,
            RegionSetFragmentInstallRejection::PreparationPanicked
        );
        assert!(!failure.retirement_incident);
        assert_eq!(owner_projection_state(&owner), owner_before);
        owner
            .with_term_ref(&domain.lease, existing, |term| {
                assert_eq!(term.tuple_arity().unwrap(), Some(1));
            })
            .unwrap();
        let retained = domain.lease.fragment_lifecycle_snapshot_for_test();
        assert_eq!(
            retained.live_registrations,
            lifecycle_before.live_registrations + 1
        );
        drop(cohort);
        let retired = domain.lease.fragment_lifecycle_snapshot_for_test();
        assert_eq!(
            retired.live_registrations,
            lifecycle_before.live_registrations
        );
        assert_eq!(
            retired.retirements,
            retained.retirements + 1,
            "dropping the selected source retires its registration once"
        );
        owner.close();
    }
}

#[test]
fn production_same_vm_owned_binary_install_preserves_shared_source_and_vheap() {
    use core::convert::Infallible;

    let domain = Domain::new();
    let fragments = HamtFragmentDomain::new(&domain.vm);
    let bytes: Arc<[u8]> = Arc::from(vec![0x4d; 65]);
    let mut terms = fragments
        .sealed_leased_binary(
            BinaryStorage::ordinary(Arc::clone(&bytes)),
            ObjectKind::Binary,
            520,
            0,
            1,
        )
        .into_owned_roots()
        .unwrap()
        .into_terms();
    let owned = terms.next().unwrap();
    assert!(terms.next().is_none());
    let surviving = owned.clone();
    assert_eq!(Arc::strong_count(&bytes), 2);

    let base = RegionSetFragmentInstallVHeapBase {
        young_binary_words: 11,
        old_binary_words: usize::MAX,
    };
    let mut first = RegionSetOwner::build_empty(&domain.lease).unwrap();
    let first_commit = first
        .install_prepared_same_vm_owned_term(
            &domain.lease,
            Box::new([]),
            owned
                .prepare_same_vm_process_install(|_| -> Result<AtomIndex, Infallible> {
                    unreachable!("a shared root never resolves an atom")
                })
                .unwrap(),
            base,
        )
        .unwrap();
    let imported_words = 65 / BEAM_WORD_BYTES;
    assert_eq!(
        first_commit.report.replacement_young_binary_words,
        base.young_binary_words + imported_words
    );
    assert_eq!(
        first_commit.report.replacement_old_binary_words,
        base.old_binary_words
    );
    assert_eq!(
        first_commit.report.imported_young_binary_words,
        imported_words
    );
    assert_eq!(first_commit.report.imported_young_binary_leases, 1);
    assert_eq!(
        first
            .scan_binary_vheap(&[first_commit.exported_root])
            .unwrap(),
        B5BinaryVHeapScan {
            young_words: imported_words,
            old_words: 0,
            young_leases: 1,
            old_leases: 0,
        }
    );
    assert_eq!(Arc::strong_count(&bytes), 3);

    let mut second = RegionSetOwner::build_empty(&domain.lease).unwrap();
    let second_commit = second
        .install_prepared_same_vm_owned_term(
            &domain.lease,
            Box::new([]),
            surviving
                .prepare_same_vm_process_install(|_| -> Result<AtomIndex, Infallible> {
                    unreachable!("a shared root never resolves an atom")
                })
                .unwrap(),
            RegionSetFragmentInstallVHeapBase::default(),
        )
        .unwrap();
    assert_eq!(
        second_commit.report.imported_young_binary_words,
        imported_words
    );
    assert_eq!(second_commit.report.imported_young_binary_leases, 1);
    assert_eq!(Arc::strong_count(&bytes), 3);

    first.close();
    assert_eq!(Arc::strong_count(&bytes), 2);
    second.close();
    assert_eq!(Arc::strong_count(&bytes), 1);
}

#[test]
fn retired_persistent_value_moves_only_its_resident_aliases_to_old() {
    use crate::ResidentPersistentTermStoreVersion;
    use core::convert::Infallible;

    let domain = Domain::new();
    let fragments = HamtFragmentDomain::new(&domain.vm);
    let mut seed = RegionSetOwner::build_empty(&domain.lease).unwrap();
    let plan = PreparedTermBuildPlan::build(0, |builder, _| {
        let tag = builder.small(7)?;
        let binary = builder.binary(OwnedBinaryBytes::from_vec(vec![0x71; 1024]))?;
        let tuple = builder.tuple(&[tag, binary])?;
        builder.select_result(tuple)
    })
    .unwrap()
    .prepare_same_vm_process_term_build(
        |_| -> Result<AtomIndex, Infallible> { unreachable!("the tuple has no atoms") },
        TermBuildRootMap::from_complete_inventory_ordinals(0, Box::new([])).unwrap(),
    )
    .unwrap();
    let built = seed
        .install_prepared_term_build(
            &domain.lease,
            Box::new([]),
            RegionSetFragmentInstallVHeapBase::default(),
            plan,
        )
        .unwrap();
    let value = seed
        .detach_fragment_root_batch_for_test(&domain.lease, &[built.exported_root])
        .result
        .unwrap()
        .fragment
        .into_owned_roots()
        .unwrap()
        .into_terms()
        .next()
        .unwrap();
    seed.close();
    let version = publish_persistent_term_mutation(
        ResidentPersistentTermStoreVersion::new(domain.owner.fragment_publication_domain())
            .put(OwnedTerm::portable_small(1).unwrap(), value)
            .unwrap(),
    );
    let lookup = || {
        version
            .lookup(OwnedTerm::portable_small(1).unwrap())
            .unwrap()
            .unwrap()
    };
    let ordinary = fragments
        .sealed_tuple(&[42])
        .0
        .into_owned_roots()
        .unwrap()
        .into_terms()
        .next()
        .unwrap();
    let prepared = OwnedTerm::prepare_same_vm_process_import_batch(
        vec![lookup(), lookup(), ordinary],
        |_| -> Result<AtomIndex, Infallible> { unreachable!("these roots have no atoms") },
    )
    .unwrap();
    let mut owner = RegionSetOwner::build_empty(&domain.lease).unwrap();
    let mut imported = owner
        .install_prepared_same_vm_owned_term_import_batch(
            &domain.lease,
            Box::new([]),
            prepared,
            RegionSetFragmentInstallVHeapBase::default(),
        )
        .unwrap();
    let mut roots = imported.exported_roots.into_vec();
    // Publication transferred source retention to the owner's area binding.
    drop(std::mem::take(&mut imported.literal_area_admissions));
    assert_eq!(roots[0], roots[1]);
    assert_eq!(
        owner.scan_binary_vheap(&roots).unwrap(),
        B5BinaryVHeapScan::default()
    );

    let (_replacement, release) = version
        .erase(OwnedTerm::portable_small(1).unwrap())
        .unwrap()
        .into_parts();
    let release = release.unwrap();
    assert_eq!(release.original_area_words(), Ok(Some(14)));
    let before = owner_projection_state(&owner);
    let original_roots = roots.clone();
    assert!(matches!(
        owner.contains_retired_persistent_literal_references(&domain.lease, &roots, &release),
        Err(RegionSetCollectionRejection::LiteralSourceNotReady)
    ));
    assert!(matches!(
        owner.copy_retired_persistent_literals(&domain.lease, &mut roots, &release),
        Err(RegionSetCollectionRejection::LiteralSourceNotReady)
    ));
    release.retire();
    assert_eq!(
        owner.contains_retired_persistent_literal_references(&domain.lease, &roots, &release),
        Ok(true)
    );
    let empty = RegionSetOwner::build_empty(&domain.lease).unwrap();
    assert_eq!(
        empty.contains_retired_persistent_literal_references(&domain.lease, &[], &release),
        Ok(false)
    );
    empty.close();
    assert!(matches!(
        owner.copy_retired_persistent_literals(&domain.lease, &mut roots, &release),
        Err(RegionSetCollectionRejection::LiteralSourceNotReady)
    ));
    assert_eq!(owner_projection_state(&owner), before);
    assert_eq!(roots, original_roots);

    owner
        .compact_stopped_roots(&domain.lease, RegionSetCollectionKind::Full, &mut roots)
        .unwrap();
    let before = owner_projection_state(&owner);
    let original_roots = roots.clone();
    let physical_young = LiveB5Source::open(&owner).unwrap().descriptor.young_len;
    let source = LiveB5Source::open(&owner).unwrap();
    let DecodedExecutionWord::External(reference) = roots[0].decode().unwrap() else {
        panic!("the persistent value retains its original area coordinate")
    };
    let (_, area) = source
        .literal_area_binding(reference, RelocationWordLocation::Root(0))
        .unwrap();
    assert!(area.same_source(release.area().unwrap()));
    let coordinate = area
        .resolve_external_root(reference)
        .expect("the retained root resolves in the retired source area");
    assert!(area.contains_public_root(coordinate));
    // A real activated persistent literal requires allocating literal marks.
    // Original max-heap refusal must precede that post-admission work, as
    // well as every planner buffer and unpublished candidate.
    for excluded_range in [None, Some(RegionSetCollectionRootRange::new(0, 1))] {
        for fault in [
            RelocationFaultPoint::AfterReachability,
            RelocationFaultPoint::BeforeCollectionPlan,
        ] {
            let mut admitted = false;
            reset_test_lifecycle();
            let attempt = owner
                .prepare_stopped_collection_with_admission(
                    Some(&domain.lease),
                    &roots,
                    B5CollectionMode::Full,
                    excluded_range,
                    &RelocationFaultSelector::selected(fault),
                    |excluded| {
                        if excluded_range.is_none() {
                            assert_eq!(
                                excluded,
                                RegionSetCollectionExcludedReachability::default()
                            );
                        }
                        admitted = true;
                        false
                    },
                    |_| panic!("refused literal collection does not select geometry"),
                )
                .expect("original refusal precedes literal geometry and planner allocation");
            let PreparedB5CollectionAttempt::Deferred(mut trace) = attempt else {
                panic!("the original collection must remain deferred");
            };
            assert!(admitted);
            assert_eq!(trace.marked_geometry.is_some(), excluded_range.is_some());
            assert_eq!(test_lifecycle().allocation_attempts, 0);
            assert_eq!(owner_projection_state(&owner), before);
            assert_eq!(roots, original_roots);
            // The retired value is borrowed from its literal area, so the
            // ordinary one-element tuple is both the semantic heap and the
            // physical young floor in this fixture.
            let facts = owner
                .marked_collection_facts(&LiveB5Source::open(&owner).unwrap(), &mut trace)
                .unwrap();
            assert_eq!(facts.destination_young_words, physical_young);
            assert_eq!(facts.heap_words_after.young_words, physical_young);
        }
    }
    for fault in [
        RelocationFaultPoint::AfterReachability,
        RelocationFaultPoint::BeforeCollectionPlan,
        RelocationFaultPoint::AfterDescriptorRecord(1),
        RelocationFaultPoint::AfterCandidateValidation,
        RelocationFaultPoint::BeforeSwap,
    ] {
        assert!(
            owner
                .copy_retired_persistent_literals_with_faults(
                    &domain.lease,
                    &mut roots,
                    &release,
                    &RelocationFaultSelector::selected(fault),
                )
                .is_err(),
            "the original relocation fault must refuse at {fault:?}"
        );
        assert_eq!(owner_projection_state(&owner), before);
        assert_eq!(roots, original_roots);
        assert_eq!(
            owner.scan_binary_vheap(&roots).unwrap(),
            B5BinaryVHeapScan::default()
        );
    }
    let copied = owner
        .copy_retired_persistent_literals(&domain.lease, &mut roots, &release)
        .unwrap();
    assert!(!copied.retirement_incident);
    assert_eq!(roots[0], roots[1]);
    {
        let source = LiveB5Source::open(&owner).unwrap();
        let coordinate = |word: ExecutionWord| {
            let DecodedExecutionWord::Direct(reference) = word.decode().unwrap() else {
                panic!("the original tuples and binary retain direct coordinates");
            };
            source
                .direct_coordinate(reference, RelocationWordLocation::Root(0))
                .unwrap()
        };
        let (space, index, _) = coordinate(roots[0]);
        assert_eq!(space, DirectSpace::Old);
        assert_eq!(coordinate(roots[2]).0, DirectSpace::Young);
        assert_eq!(
            coordinate(
                source
                    .word(space, index + 2)
                    .unwrap()
                    .decode_execution()
                    .unwrap()
            )
            .0,
            DirectSpace::Old
        );
        assert_eq!(source.descriptor.young_len, 2);
        assert_eq!(source.descriptor.young_survivor_words, 2);
    }
    let physical = owner.scan_binary_vheap(&roots).unwrap();
    assert_eq!(
        owner.contains_retired_persistent_literal_references(&domain.lease, &roots, &release),
        Ok(false)
    );
    assert_eq!(
        (
            physical.young_words,
            physical.old_words,
            physical.old_leases
        ),
        (0, 128, 1)
    );
    owner
        .with_owner_term_ref(roots[0], |value| {
            assert_eq!(value.tuple_arity().unwrap(), Some(2));
            assert_eq!(
                value.with_tuple_element(0, |tag| tag.as_small()).unwrap(),
                Some(Some(7))
            );
            assert_eq!(
                value
                    .with_tuple_element(1, |binary| binary.as_binary_bytes().unwrap())
                    .unwrap(),
                Some(Some(vec![0x71; 1024]))
            );
        })
        .unwrap();
    owner
        .compact_stopped_roots(&domain.lease, RegionSetCollectionKind::Full, &mut roots)
        .unwrap();
    let physical = owner.scan_binary_vheap(&roots).unwrap();
    assert_eq!((physical.young_words, physical.old_words), (128, 0));
    assert_eq!(roots[0], roots[1]);
    owner.close();
}

fn cla_literal_fixture(
    domain: &Domain,
    message_count: usize,
) -> (
    RegionSetOwner,
    Vec<ExecutionWord>,
    crate::ResidentPersistentTermRelease,
) {
    let fragments = HamtFragmentDomain::new(&domain.vm);
    let (value, _probe) = fragments.tuple_root(&[7]);
    let value = value.into_persistent_term_owned().unwrap();
    let key = || OwnedTerm::portable_small(1).unwrap();
    let mutation =
        crate::ResidentPersistentTermStoreVersion::new(domain.owner.fragment_publication_domain())
            .put(key(), value)
            .unwrap();
    // The runtime publisher enables admission only after reserving the
    // release queue. Model that completed publication in this Term test.
    let published_area = mutation
        .candidate_literal_area()
        .expect("the binding has an original literal area")
        .clone();
    published_area.enable_admission().unwrap();
    let version = mutation.into_version().unwrap();
    let lookups = (0..message_count)
        .map(|_| version.lookup(key()).unwrap().unwrap())
        .collect();
    let prepared = OwnedTerm::prepare_same_vm_process_import_batch(
        lookups,
        |_| -> Result<AtomIndex, core::convert::Infallible> { unreachable!() },
    )
    .unwrap();
    let mut owner = RegionSetOwner::build_empty(&domain.lease).unwrap();
    let mut imported = owner
        .install_prepared_same_vm_owned_term_import_batch(
            &domain.lease,
            Box::new([]),
            prepared,
            RegionSetFragmentInstallVHeapBase::default(),
        )
        .unwrap();
    let roots = imported.exported_roots.into_vec();
    let source = LiveB5Source::open(&owner).unwrap();
    let DecodedExecutionWord::External(reference) = roots[0].decode().unwrap() else {
        panic!("the live publication borrows its exact area root")
    };
    let (_, area) = source
        .literal_area_binding(reference, RelocationWordLocation::Root(0))
        .unwrap();
    assert!(area.same_source(&published_area));
    let coordinate = area
        .resolve_external_root(reference)
        .expect("the live binding names the exact public root");
    assert!(area.contains_public_root(coordinate));
    // This Term fixture has made the owner roots visible and now models the
    // publication boundary releasing its source-admission custody.
    drop(std::mem::take(&mut imported.literal_area_admissions));
    let (_, release) = version.erase(key()).unwrap().into_parts();
    let release = release.unwrap();
    release.retire();
    assert_eq!(
        owner.contains_retired_persistent_literal_references(&domain.lease, &roots, &release),
        Ok(true)
    );
    (owner, roots, release)
}

#[test]
fn retired_area_old_copy_preserves_an_unreachable_attached_fragment() {
    let domain = Domain::new();
    let (mut owner, roots, release) = cla_literal_fixture(&domain, 1);
    let fragments = HamtFragmentDomain::new(&domain.vm);
    let ordinary = fragments
        .sealed_tuple(&[42])
        .0
        .into_owned_roots()
        .unwrap()
        .into_terms()
        .next()
        .unwrap();
    let prepared = OwnedTerm::prepare_same_vm_process_import_batch(
        vec![ordinary],
        |_| -> Result<AtomIndex, core::convert::Infallible> {
            unreachable!("the tuple has no atoms")
        },
    )
    .unwrap()
    .with_incoming_message_allocation(None);
    let original_roots = roots.clone();
    let copied = owner
        .install_prepared_same_vm_owned_term_import_batch_with_fragment_slot(
            &domain.lease,
            roots.into_boxed_slice(),
            prepared,
            RegionSetFragmentInstallVHeapBase::default(),
            || Ok(()),
        )
        .unwrap();
    let mut roots = copied
        .rewritten_existing_roots
        .map_or(original_roots, |roots| roots.into_vec());
    let mut spans =
        vec![copied.fragment_span.expect("the message owns one hfrag")].into_boxed_slice();
    // The off-heap tuple is not among the semantic roots. Full collection
    // must still retain its original attached allocation before Old copy.
    let full = owner
        .compact_stopped_roots_with_admitted_layout_and_fragments(
            &domain.lease,
            RegionSetCollectionKind::Full,
            &mut roots,
            None,
            &spans,
            |_| true,
            |_| 0,
        )
        .unwrap()
        .unwrap();
    spans = full.retained_fragment_spans;
    let previous_layout = LiveB5Source::open(&owner).unwrap().core.layout_generation;
    let area = release
        .area()
        .expect("the fixture retains one retiring area");
    let copy = owner
        .copy_retired_literal_area_with_fragment_source(&domain.lease, &mut roots, area, &spans)
        .unwrap();
    assert_eq!(copy.retained_fragment_spans.len(), 1);
    let after = LiveB5Source::open(&owner).unwrap();
    assert_eq!(after.core.layout_generation, previous_layout + 1);
    let mut attached = 0;
    literal_area_scan::visit_fragment_allocations(
        &after,
        &copy.retained_fragment_spans[0],
        |error| error,
        |allocation| {
            if matches!(
                allocation,
                literal_area_scan::FragmentAllocation::Direct { .. }
            ) {
                attached += 1;
            }
            Ok::<_, B5RelocationRejection>(())
        },
    )
    .unwrap();
    assert_eq!(attached, 1);
    assert_eq!(
        owner.contains_retired_persistent_literal_references(&domain.lease, &roots, &release),
        Ok(false)
    );
    owner.close();
}

#[test]
fn cla_spanless_copy_reserves_first_fragment_before_owner_swap() {
    let domain = Domain::new();
    let (mut owner, mut roots, release) = cla_literal_fixture(&domain, 1);
    let original_root = roots[0];
    let original_owner = owner_projection_state(&owner);
    let mut carriers = ClaTestCarriers(vec![ClaTestCarrier {
        span: None,
        words: 0,
        refuse_copy_preparation: false,
    }]);
    let messages = [RegionSetLiteralMessageRoots::new(
        RegionSetLiteralMessageLane::Ordinary,
        RegionSetLiteralMessageOrdinal::new(1, 0),
        0,
        None,
        0,
    )];
    let mut vheap = RegionSetFragmentInstallVHeapBase::default();
    let mut reservations = 0;
    let refusal = match owner.copy_retired_literal_area_messages(
        &domain.lease,
        &mut roots,
        &messages,
        &mut carriers,
        || {
            reservations += 1;
            Err(RegionSetTermBuildRejection::Allocation)
        },
        None,
        None,
        &mut vheap,
        release.area().unwrap(),
    ) {
        Ok(_) => panic!("the first fragment seat must refuse before owner publication"),
        Err(failure) => failure,
    };
    assert_eq!(reservations, 1);
    assert_eq!(owner_projection_state(&owner), original_owner);
    assert_eq!(roots, [original_root]);
    assert!(carriers.0[0].span.is_none());
    assert_eq!(carriers.0[0].words, 0);
    assert_eq!(refusal.message_progress.len(), 1);
    assert!(refusal.message_progress[0].scan_committed);
    assert!(!refusal.message_progress[0].copy_committed);

    let copy = owner
        .copy_retired_literal_area_messages(
            &domain.lease,
            &mut roots,
            &messages,
            &mut carriers,
            || {
                reservations += 1;
                Ok(())
            },
            None,
            None,
            &mut vheap,
            release.area().unwrap(),
        )
        .unwrap();
    assert_eq!(reservations, 2);
    assert!(copy.message_progress[0].copy_committed);
    assert_ne!(roots[0], original_root);
    let span = carriers.0[0].span.as_ref().unwrap();
    assert!(carriers.0[0].words > 0);
    let source = LiveB5Source::open(&owner).unwrap();
    literal_area_scan::visit_fragment_allocations(
        &source,
        span,
        |_| RegionSetTermBuildRejection::OwnerStorageInvariant,
        |_| Ok(()),
    )
    .unwrap();
    owner
        .with_owner_term_ref(roots[0], |term| {
            assert_eq!(term.tuple_arity().unwrap(), Some(1));
            assert_eq!(
                term.with_tuple_element(0, |value| value.as_small())
                    .unwrap(),
                Some(Some(7))
            );
        })
        .unwrap();
    owner.close();
}

#[test]
fn cla_second_copy_refusal_keeps_first_message_and_its_fragment() {
    let domain = Domain::new();
    let (mut owner, mut roots, release) = cla_literal_fixture(&domain, 2);
    let original_second = roots[1];
    let mut carriers = ClaTestCarriers(vec![
        ClaTestCarrier {
            span: None,
            words: 0,
            refuse_copy_preparation: false,
        },
        ClaTestCarrier {
            span: None,
            words: 0,
            refuse_copy_preparation: false,
        },
    ]);
    let messages = [
        RegionSetLiteralMessageRoots::new(
            RegionSetLiteralMessageLane::Ordinary,
            RegionSetLiteralMessageOrdinal::new(1, 0),
            0,
            None,
            0,
        ),
        RegionSetLiteralMessageRoots::new(
            RegionSetLiteralMessageLane::Ordinary,
            RegionSetLiteralMessageOrdinal::new(2, 0),
            1,
            None,
            0,
        ),
    ];
    let mut reservations = 0;
    let mut vheap = RegionSetFragmentInstallVHeapBase::default();
    let refusal = match owner.copy_retired_literal_area_messages(
        &domain.lease,
        &mut roots,
        &messages,
        &mut carriers,
        || {
            reservations += 1;
            if reservations == 1 {
                Ok(())
            } else {
                Err(RegionSetTermBuildRejection::Allocation)
            }
        },
        None,
        None,
        &mut vheap,
        release.area().unwrap(),
    ) {
        Ok(_) => panic!("the second message seat must refuse before its copy"),
        Err(failure) => failure,
    };
    assert_eq!(reservations, 2);
    assert_eq!(refusal.message_progress.len(), 2);
    assert!(refusal.message_progress[0].copy_committed);
    assert!(!refusal.message_progress[1].copy_committed);
    assert_ne!(roots[0], original_second);
    assert_eq!(roots[1], original_second);
    assert!(carriers.0[0].span.is_some());
    assert!(carriers.0[0].words > 0);
    assert!(carriers.0[1].span.is_none());
    assert_eq!(carriers.0[1].words, 0);
    owner.close();
}

#[test]
fn cla_copies_selected_area_edges_in_unreachable_attached_allocations() {
    let domain = Domain::new();
    let fragments = HamtFragmentDomain::new(&domain.vm);
    let (value, _probe) = fragments.tuple_root(&[7]);
    let value = value.into_persistent_term_owned().unwrap();
    let key = || OwnedTerm::portable_small(1).unwrap();
    let mutation =
        crate::ResidentPersistentTermStoreVersion::new(domain.owner.fragment_publication_domain())
            .put(key(), value)
            .unwrap();
    let published_area = mutation
        .candidate_literal_area()
        .expect("the binding has an original literal area")
        .clone();
    published_area.enable_admission().unwrap();
    let version = mutation.into_version().unwrap();
    let mut owner = RegionSetOwner::build_empty(&domain.lease).unwrap();
    let published = OwnedTerm::prepare_same_vm_process_import_batch(
        vec![version.lookup(key()).unwrap().unwrap()],
        |_| -> Result<AtomIndex, core::convert::Infallible> { unreachable!() },
    )
    .unwrap();
    let published = owner
        .install_prepared_same_vm_owned_term_import_batch(
            &domain.lease,
            Box::new([]),
            published,
            RegionSetFragmentInstallVHeapBase::default(),
        )
        .unwrap()
        .exported_roots[0];
    let shell_plan = PreparedTermBuildPlan::build(1, |builder, roots| {
        let literal = builder.existing(roots.get(0).unwrap())?;
        let shell = builder.tuple(&[literal])?;
        builder.select_result(shell)
    })
    .unwrap()
    .prepare_same_vm_process_term_build(
        |_| -> Result<AtomIndex, core::convert::Infallible> { unreachable!() },
        TermBuildRootMap::from_complete_inventory_ordinals(1, Box::new([0])).unwrap(),
    )
    .unwrap()
    .with_incoming_message_allocation(Some(RegionSetIncomingMessageAllocation::new(0)));
    let shell = owner
        .install_prepared_term_build(
            &domain.lease,
            Box::new([published]),
            RegionSetFragmentInstallVHeapBase::default(),
            shell_plan,
        )
        .unwrap();
    let garbage = shell.exported_root;
    let original_words = shell.fragment_words;
    let span = shell
        .fragment_span
        .expect("the shell was built in one attached hfrag");
    // Keep the actual hfrag but omit its shell from the Message root set. Its
    // selected area child must still be copied as original attached garbage.
    let payload = owner.small_word(99).unwrap();
    let (_, release) = version.erase(key()).unwrap().into_parts();
    let release = release.unwrap();
    release.retire();
    let area = release.area().unwrap();
    let source = LiveB5Source::open(&owner).unwrap();
    let DecodedExecutionWord::Direct(reference) = garbage.decode().unwrap() else {
        panic!("the attached shell has one direct tuple allocation")
    };
    let (space, start, _) = source
        .direct_coordinate(reference, RelocationWordLocation::Root(0))
        .unwrap();
    let original_child = source
        .word(space, start + 1)
        .unwrap()
        .decode_execution()
        .unwrap();
    let DecodedExecutionWord::External(child_reference) = original_child.decode().unwrap() else {
        panic!("the attached shell retains the original area child")
    };
    let (_, child_area) = source
        .literal_area_binding(child_reference, RelocationWordLocation::Root(0))
        .unwrap();
    assert!(child_area.same_source(&published_area));
    let child_coordinate = child_area
        .resolve_external_root(child_reference)
        .expect("the attached child retains its exact public source coordinate");
    assert!(child_area.contains_public_root(child_coordinate));
    let mut roots = vec![payload];
    let mut carriers = ClaTestCarriers(vec![ClaTestCarrier {
        span: Some(span),
        words: original_words,
        refuse_copy_preparation: false,
    }]);
    let messages = [RegionSetLiteralMessageRoots::new(
        RegionSetLiteralMessageLane::Ordinary,
        RegionSetLiteralMessageOrdinal::new(1, 0),
        0,
        None,
        original_words,
    )];
    let mut reservations = 0;
    let mut vheap = RegionSetFragmentInstallVHeapBase::default();
    let copied = owner
        .copy_retired_literal_area_messages(
            &domain.lease,
            &mut roots,
            &messages,
            &mut carriers,
            || {
                reservations += 1;
                Ok(())
            },
            None,
            None,
            &mut vheap,
            area,
        )
        .unwrap();
    assert_eq!(reservations, 0, "the original carrier already has a span");
    assert_eq!(roots, [payload]);
    assert!(copied.message_progress[0].copy_committed);
    assert!(copied.message_progress[0].literal_semantic_words > 0);
    assert!(carriers.0[0].words > original_words);
    assert_eq!(carriers.0[0].span.as_ref().unwrap().component_count(), 2);
    let source = LiveB5Source::open(&owner).unwrap();
    let copied_child = source
        .word(space, start + 1)
        .unwrap()
        .decode_execution()
        .unwrap();
    assert_ne!(copied_child, original_child);
    assert!(matches!(
        copied_child.decode().unwrap(),
        DecodedExecutionWord::Direct(_)
    ));
    owner
        .with_owner_term_ref(copied_child, |term| {
            assert_eq!(term.tuple_arity().unwrap(), Some(1));
            assert_eq!(
                term.with_tuple_element(0, |value| value.as_small())
                    .unwrap(),
                Some(Some(7))
            );
        })
        .unwrap();
    owner.close();
}

#[test]
fn nested_message_binary_keeps_its_original_literal_lease_role() {
    use crate::ResidentPersistentTermStoreVersion;
    use core::convert::Infallible;

    let domain = Domain::new();
    let fragments = HamtFragmentDomain::new(&domain.vm);
    let mut seed = RegionSetOwner::build_empty(&domain.lease).unwrap();
    let value_plan = PreparedTermBuildPlan::build(0, |builder, _| {
        let tag = builder.small(7)?;
        let binary = builder.binary(OwnedBinaryBytes::from_vec(vec![0x71; 1024]))?;
        let value = builder.tuple(&[tag, binary])?;
        builder.select_result(value)
    })
    .unwrap()
    .prepare_same_vm_process_term_build(
        |_| -> Result<AtomIndex, Infallible> { unreachable!() },
        TermBuildRootMap::from_complete_inventory_ordinals(0, Box::new([])).unwrap(),
    )
    .unwrap();
    let value = seed
        .install_prepared_term_build(
            &domain.lease,
            Box::new([]),
            RegionSetFragmentInstallVHeapBase::default(),
            value_plan,
        )
        .unwrap();
    let binary = seed
        .detach_fragment_root_batch_for_test(&domain.lease, &[value.exported_root])
        .result
        .unwrap()
        .fragment
        .into_owned_roots()
        .unwrap()
        .into_terms()
        .next()
        .unwrap();
    seed.close();
    let version = publish_persistent_term_mutation(
        ResidentPersistentTermStoreVersion::new(domain.owner.fragment_publication_domain())
            .put(OwnedTerm::portable_small(1).unwrap(), binary)
            .unwrap(),
    );
    let other = fragments
        .sealed_tuple(&[29])
        .0
        .into_owned_roots()
        .unwrap()
        .into_terms()
        .next()
        .unwrap();
    let version = publish_persistent_term_mutation(
        version
            .put(OwnedTerm::portable_small(2).unwrap(), other)
            .unwrap(),
    );
    let imported = OwnedTerm::prepare_same_vm_process_import_batch(
        vec![
            version
                .lookup(OwnedTerm::portable_small(1).unwrap())
                .unwrap()
                .unwrap(),
            version
                .lookup(OwnedTerm::portable_small(2).unwrap())
                .unwrap()
                .unwrap(),
        ],
        |_| -> Result<AtomIndex, Infallible> { unreachable!() },
    )
    .unwrap();
    let mut sender = RegionSetOwner::build_empty(&domain.lease).unwrap();
    let mut imported = sender
        .install_prepared_same_vm_owned_term_import_batch(
            &domain.lease,
            Box::new([]),
            imported,
            RegionSetFragmentInstallVHeapBase::default(),
        )
        .unwrap();
    let module = domain
        .lease
        .activate_module_literal_image(
            &[ModuleLiteralInput::etf(&EtfTerm::Tuple(vec![
                EtfTerm::SmallInteger(37),
            ]))],
            module_literal_activation_identity(),
            |_| -> Result<AtomIndex, Infallible> { unreachable!() },
        )
        .unwrap();
    let mut module = sender
        .install_prepared_same_vm_module_literal_batch(
            &domain.lease,
            imported.exported_roots,
            prepare_module_literal_batch(&module, &[0], &domain.lease),
            RegionSetFragmentInstallVHeapBase::default(),
        )
        .unwrap();
    // The persistent imports publish an area binding. The module-literal
    // input uses the copy-only path, so it adds no area source claim.
    drop(std::mem::take(&mut imported.literal_area_admissions));
    drop(std::mem::take(&mut module.literal_area_admissions));
    let mut roots = module.rewritten_existing_roots.unwrap().into_vec();
    roots.push(module.exported_roots[0]);
    let plan = PreparedTermBuildPlan::build(3, |builder, roots| {
        let old = builder.existing(roots.get(0).unwrap())?;
        let published = builder.existing(roots.get(1).unwrap())?;
        let module = builder.existing(roots.get(2).unwrap())?;
        let ordinary = builder.binary(OwnedBinaryBytes::from_vec(vec![0x52; 1024]))?;
        let shell = builder.tuple(&[old, old, published, module, ordinary])?;
        builder.select_result(shell)
    })
    .unwrap()
    .prepare_same_vm_process_term_build(
        |_| -> Result<AtomIndex, Infallible> { unreachable!() },
        TermBuildRootMap::from_complete_inventory_ordinals(3, Box::new([0, 1, 2])).unwrap(),
    )
    .unwrap();
    let built = sender
        .install_prepared_term_build(
            &domain.lease,
            roots.into_boxed_slice(),
            RegionSetFragmentInstallVHeapBase::default(),
            plan,
        )
        .unwrap();
    let detached = sender
        .detach_fragment_root_batch_for_test(&domain.lease, &[built.exported_root])
        .result
        .unwrap();
    assert!(detached.report.literal_origin_metadata_requested_bytes > 0);
    let message: Vec<OwnedTerm> = detached
        .fragment
        .into_owned_roots()
        .unwrap()
        .into_terms()
        .collect();
    sender.close();
    let mut receiver = RegionSetOwner::build_empty(&domain.lease).unwrap();
    let mut roots = Vec::new();
    for arrival in 0..2 {
        let prepared = OwnedTerm::prepare_same_vm_process_import_batch(
            message.clone(),
            |_| -> Result<AtomIndex, Infallible> { unreachable!() },
        )
        .unwrap()
        .with_incoming_message_allocation(Some(RegionSetIncomingMessageAllocation::new(10_000)));
        let mut copied = receiver
            .install_prepared_same_vm_owned_term_import_batch(
                &domain.lease,
                roots.into_boxed_slice(),
                prepared,
                RegionSetFragmentInstallVHeapBase {
                    young_binary_words: arrival * 128,
                    old_binary_words: 0,
                },
            )
            .unwrap_or_else(|failure| {
                panic!("actual Message arrival {arrival} refused: {failure:?}")
            });
        assert!(
            !copied.report.placed_in_fragment,
            "qualified literal leaves do not prevent an on-heap Message fit"
        );
        assert_eq!(receiver.heap_word_observation().young_fragment_words, 0);
        assert_eq!(
            copied.report.imported_young_binary_words, 128,
            "only the ordinary sibling imports a process-owned BinRef at arrival {arrival}"
        );
        roots = copied.rewritten_existing_roots.unwrap().into_vec();
        roots.extend_from_slice(&copied.exported_roots);
        // Root publication is complete; the owner's area binding retains the
        // source for each message copy from this point onward.
        drop(std::mem::take(&mut copied.literal_area_admissions));
    }
    let (_replacement, release) = version
        .erase(OwnedTerm::portable_small(1).unwrap())
        .unwrap()
        .into_parts();
    let release = release.unwrap();
    release.retire();
    receiver
        .compact_stopped_roots(&domain.lease, RegionSetCollectionKind::Full, &mut roots)
        .unwrap();
    receiver
        .copy_retired_persistent_literals(&domain.lease, &mut roots, &release)
        .unwrap();
    let source = LiveB5Source::open(&receiver).unwrap();
    let released_old_leases: Vec<_> = source
        .core
        .cold
        .iter()
        .filter_map(|slot| match &slot.record {
            record
                if record.kind() == DescriptorRecordKind::ResidentBinaryLease
                    && record.binary_lease().generation() == BinaryLeaseGeneration::Old =>
            {
                Some(record.binary_lease())
            }
            _ => None,
        })
        .collect();
    assert!(!released_old_leases.is_empty());
    assert!(
        released_old_leases
            .iter()
            .all(|lease| lease.policy_credited_words() == 0)
    );
    let shell = match roots[0].decode().unwrap() {
        DecodedExecutionWord::Direct(root) => source
            .direct_coordinate(root, RelocationWordLocation::Root(0))
            .unwrap(),
        _ => panic!("the original message keeps its tuple shell"),
    };
    let mut children = Vec::new();
    for index in 1..=5 {
        children.push(
            source
                .word(shell.0, shell.1 + index)
                .unwrap()
                .decode_execution()
                .unwrap(),
        );
    }
    assert_eq!(children[0], children[1]);
    assert!(matches!(
        children[0].decode().unwrap(),
        DecodedExecutionWord::Direct(_)
    ));
    let DecodedExecutionWord::External(published_reference) = children[2].decode().unwrap() else {
        panic!("the still-published persistent value keeps its area root")
    };
    let (_, published_area) = source
        .literal_area_binding(published_reference, RelocationWordLocation::Root(0))
        .unwrap();
    let published_coordinate = published_area
        .resolve_external_root(published_reference)
        .expect("the persistent root resolves in its admitted source area");
    assert!(published_area.contains_public_root(published_coordinate));
    assert!(!published_area.same_source(release.area().unwrap()));
    assert!(matches!(
        children[3].decode().unwrap(),
        DecodedExecutionWord::Direct(_)
    ));
    receiver
        .with_owner_term_ref(children[3], |module| {
            assert_eq!(module.tuple_arity().unwrap(), Some(1));
            module
                .with_tuple_element(0, |value| assert_eq!(value.as_small(), Some(37)))
                .unwrap()
                .unwrap();
        })
        .unwrap();
    for root in &roots {
        receiver
            .with_owner_term_ref(*root, |shell| {
                shell
                    .with_tuple_element(0, |value| {
                        assert_eq!(value.tuple_arity().unwrap(), Some(2));
                        value
                            .with_tuple_element(1, |binary| {
                                assert_eq!(
                                    binary.with_binary_bytes(|bytes| bytes.to_vec()).unwrap(),
                                    Some(vec![0x71; 1024])
                                );
                            })
                            .unwrap()
                            .unwrap();
                    })
                    .unwrap()
                    .unwrap();
                shell
                    .with_tuple_element(4, |value| {
                        assert_eq!(
                            value.with_binary_bytes(|bytes| bytes.to_vec()).unwrap(),
                            Some(vec![0x52; 1024])
                        );
                    })
                    .unwrap()
                    .unwrap();
            })
            .unwrap();
    }
    let physical = receiver.scan_binary_vheap(&roots).unwrap();
    assert_eq!((physical.young_words, physical.old_words), (256, 128));
    receiver.close();
}

#[test]
fn prepared_persistent_message_rechecks_retirement_before_install() {
    use crate::ResidentPersistentTermStoreVersion;
    use core::convert::Infallible;

    for incoming in [
        None,
        Some(None),
        Some(Some(RegionSetIncomingMessageAllocation::new(4096))),
    ] {
        let domain = Domain::new();
        let fragments = HamtFragmentDomain::new(&domain.vm);
        let value = fragments
            .sealed_tuple(&[7])
            .0
            .into_owned_roots()
            .unwrap()
            .into_terms()
            .next()
            .unwrap();
        let version = publish_persistent_term_mutation(
            ResidentPersistentTermStoreVersion::new(domain.owner.fragment_publication_domain())
                .put(OwnedTerm::portable_small(1).unwrap(), value)
                .unwrap(),
        );
        let lookup = || {
            version
                .lookup(OwnedTerm::portable_small(1).unwrap())
                .unwrap()
                .unwrap()
        };
        let prepare = |values| {
            OwnedTerm::prepare_same_vm_process_import_batch(
                values,
                |_| -> Result<AtomIndex, Infallible> { unreachable!("the tuple has no atoms") },
            )
            .unwrap()
        };
        let mut pending = prepare(vec![lookup(), lookup()]);
        if let Some(allocation) = incoming {
            pending = pending.with_incoming_message_allocation(allocation);
        }
        let mut owner = RegionSetOwner::build_empty(&domain.lease).unwrap();
        let mut installed = owner
            .install_prepared_same_vm_owned_term_import_batch(
                &domain.lease,
                Box::new([]),
                prepare(vec![lookup()]),
                RegionSetFragmentInstallVHeapBase::default(),
            )
            .unwrap();
        let mut roots = installed.exported_roots.into_vec();
        // Root publication is complete before this test retires the persistent
        // source. The simulated receiver no longer needs its admission claim.
        drop(std::mem::take(&mut installed.literal_area_admissions));
        let (_, release) = version
            .erase(OwnedTerm::portable_small(1).unwrap())
            .unwrap()
            .into_parts();
        let release = release.unwrap();
        release.retire();
        owner
            .compact_stopped_roots(&domain.lease, RegionSetCollectionKind::Full, &mut roots)
            .unwrap();
        owner
            .copy_retired_persistent_literals(&domain.lease, &mut roots, &release)
            .unwrap();
        // The same receiver has already completed this source's release.
        // A prepared sender carrier cannot restore borrowing after that cut.
        let late = owner
            .install_prepared_same_vm_owned_term_import_batch(
                &domain.lease,
                roots.into_boxed_slice(),
                pending,
                RegionSetFragmentInstallVHeapBase::default(),
            )
            .unwrap();
        let previous = late.rewritten_existing_roots.unwrap();
        assert_ne!(late.exported_roots[0], previous[0]);
        assert_eq!(
            late.exported_roots[0] == late.exported_roots[1],
            incoming.is_none(),
            "Message occurrences copy while the ordinary import preserves aliases"
        );
        let mut complete = previous.into_vec();
        complete.extend_from_slice(&late.exported_roots);
        assert_eq!(
            owner.contains_retired_persistent_literal_references(
                &domain.lease,
                &complete,
                &release
            ),
            Ok(false)
        );
        for word in late.exported_roots {
            owner
                .with_owner_term_ref(word, |value| {
                    assert_eq!(value.tuple_arity().unwrap(), Some(1));
                    assert_eq!(
                        value.with_tuple_element(0, |item| item.as_small()).unwrap(),
                        Some(Some(7))
                    );
                })
                .unwrap();
        }
        owner.close();
    }
}

#[test]
fn persistent_value_import_reuses_binary_origin_through_full_collection() {
    use crate::ResidentPersistentTermStoreVersion;
    use core::convert::Infallible;

    let domain = Domain::new();
    let fragments = HamtFragmentDomain::new(&domain.vm);
    let bytes: Arc<[u8]> = Arc::from(vec![0x71; 1024]);
    let mut terms = fragments
        .sealed_leased_binary(
            BinaryStorage::ordinary(Arc::clone(&bytes)),
            ObjectKind::Binary,
            8192,
            0,
            1,
        )
        .into_owned_roots()
        .unwrap()
        .into_terms();
    let value = terms.next().unwrap();
    assert!(terms.next().is_none());
    let version = publish_persistent_term_mutation(
        ResidentPersistentTermStoreVersion::new(domain.owner.fragment_publication_domain())
            .put(OwnedTerm::portable_small(1).unwrap(), value)
            .unwrap(),
    );
    let lookup = || {
        version
            .lookup(OwnedTerm::portable_small(1).unwrap())
            .unwrap()
            .unwrap()
    };
    let prepare = |value| {
        OwnedTerm::prepare_same_vm_process_import_batch(
            vec![value],
            |_| -> Result<AtomIndex, Infallible> { unreachable!("this value is compound") },
        )
        .unwrap()
    };
    let mut receiver = RegionSetOwner::build_empty(&domain.lease).unwrap();
    let mut first = receiver
        .install_prepared_same_vm_owned_term_import_batch(
            &domain.lease,
            Box::new([]),
            prepare(lookup()),
            RegionSetFragmentInstallVHeapBase::default(),
        )
        .unwrap();
    assert_eq!(first.report.imported_allocation_words, 0);
    assert_eq!(first.report.imported_young_binary_words, 0);
    assert_eq!(first.report.imported_young_binary_leases, 0);
    let first_root = first.exported_roots[0];
    drop(std::mem::take(&mut first.literal_area_admissions));
    let mut second = receiver
        .install_prepared_same_vm_owned_term_import_batch(
            &domain.lease,
            Box::new([first_root]),
            prepare(lookup()),
            RegionSetFragmentInstallVHeapBase::default(),
        )
        .unwrap();
    let previous = second.rewritten_existing_roots.unwrap();
    assert_eq!(second.exported_roots[0], previous[0]);
    assert_eq!(second.report.imported_young_binary_words, 0);
    drop(std::mem::take(&mut second.literal_area_admissions));
    assert_eq!(
        receiver.scan_binary_vheap(&previous).unwrap(),
        B5BinaryVHeapScan::default()
    );
    receiver
        .with_owner_term_ref(previous[0], |binary| {
            assert_eq!(binary.bitstring_bit_len().unwrap(), Some(8192));
            let mut contents = [0; 1024];
            assert!(binary.copy_binary_window(0, &mut contents).unwrap());
            assert_eq!(contents.as_slice(), bytes.as_ref());
        })
        .unwrap();
    let collected = receiver
        .collect_stopped(previous)
        .ok()
        .expect("the complete original value root survives Full collection");
    assert_eq!(collected.retirement_incident, None);
    receiver = collected.owner;
    assert_eq!(
        receiver.scan_binary_vheap(&collected.roots).unwrap(),
        B5BinaryVHeapScan::default()
    );
    let prepared = OwnedTermCohort::new(vec![lookup(), lookup()])
        .unwrap()
        .prepare_same_vm_process_cohort_install(|_| -> Result<AtomIndex, Infallible> {
            unreachable!("this cohort is compound")
        })
        .unwrap();
    let mut after = receiver
        .install_prepared_same_vm_owned_term_cohort(
            &domain.lease,
            collected.roots,
            prepared,
            RegionSetFragmentInstallVHeapBase::default(),
        )
        .unwrap();
    let previous = after.rewritten_existing_roots.unwrap();
    assert_eq!(after.exported_roots.as_ref(), [previous[0], previous[0]]);
    assert_eq!(after.report.imported_allocation_words, 0);
    assert_eq!(after.report.imported_young_binary_words, 0);
    drop(std::mem::take(&mut after.literal_area_admissions));
    assert_eq!(
        receiver.scan_binary_vheap(&previous).unwrap(),
        B5BinaryVHeapScan::default()
    );
    let unreachable = receiver
        .collect_stopped(Box::new([]))
        .ok()
        .expect("no process roots remain after the borrowed value is discarded");
    assert_eq!(unreachable.retirement_incident, None);
    receiver = unreachable.owner;
    assert_eq!(
        LiveB5Source::open(&receiver).unwrap().descriptor.cold_len,
        0
    );
    assert_eq!(
        Arc::strong_count(&bytes),
        2,
        "only the table retains its bytes"
    );
    receiver.close();
    drop(version);
    assert_eq!(Arc::strong_count(&bytes), 1);
}

#[test]
fn persistent_snapshot_binary_key_is_charged_separately_from_borrowed_value() {
    use crate::ResidentPersistentTermStoreVersion;
    use core::convert::Infallible;

    let domain = Domain::new();
    let fragments = HamtFragmentDomain::new(&domain.vm);
    let bytes: Arc<[u8]> = Arc::from(vec![0x53; 1024]);
    let value = fragments
        .sealed_leased_binary(
            BinaryStorage::ordinary(Arc::clone(&bytes)),
            ObjectKind::Binary,
            8192,
            0,
            1,
        )
        .into_owned_roots()
        .unwrap()
        .into_terms()
        .next()
        .unwrap();
    let cohort = OwnedTermCohort::new(vec![value.clone(), value]).unwrap();
    let version = publish_persistent_term_mutation(
        ResidentPersistentTermStoreVersion::new(domain.owner.fragment_publication_domain())
            .put_cohort(cohort)
            .unwrap_or_else(|_| panic!("the original key/value cohort is independently owned")),
    );
    let (key, value) = version.snapshot().unwrap().pop().unwrap();
    assert!(
        !key.has_same_retained_root(&value),
        "the persistent key snapshot and borrowed value use distinct source roots"
    );
    let prepared = OwnedTerm::prepare_same_vm_process_import_batch(
        vec![key, value],
        |_| -> Result<AtomIndex, Infallible> { unreachable!("both roles are binary roots") },
    )
    .unwrap();
    let mut receiver = RegionSetOwner::build_empty(&domain.lease).unwrap();
    let mut commit = receiver
        .install_prepared_same_vm_owned_term_import_batch(
            &domain.lease,
            Box::new([]),
            prepared,
            RegionSetFragmentInstallVHeapBase::default(),
        )
        .unwrap();
    assert_ne!(commit.exported_roots[0], commit.exported_roots[1]);
    assert_eq!(commit.report.imported_young_binary_words, 128);
    assert_eq!(commit.report.imported_young_binary_leases, 1);
    assert_eq!(
        receiver.scan_binary_vheap(&commit.exported_roots).unwrap(),
        B5BinaryVHeapScan {
            young_words: 128,
            young_leases: 1,
            ..B5BinaryVHeapScan::default()
        }
    );
    for root in commit.exported_roots.iter().copied() {
        receiver
            .with_owner_term_ref(root, |binary| {
                assert_eq!(binary.bitstring_bit_len().unwrap(), Some(8192));
                let mut contents = [0; 1024];
                assert!(binary.copy_binary_window(0, &mut contents).unwrap());
                assert_eq!(contents.as_slice(), bytes.as_ref());
            })
            .unwrap();
    }
    // The imported roots are published in the owner, whose area binding now
    // retains the source independently of this admission receipt.
    drop(std::mem::take(&mut commit.literal_area_admissions));
    // Only the borrowed value survives. Ordinary Full GC must retire the
    // copied key's process charge while retaining the original global role.
    let collected = receiver
        .collect_stopped(Box::new([commit.exported_roots[1]]))
        .ok()
        .expect("the original value is the complete remaining root inventory");
    assert_eq!(collected.retirement_incident, None);
    receiver = collected.owner;
    assert_eq!(
        receiver.scan_binary_vheap(&collected.roots).unwrap(),
        B5BinaryVHeapScan::default()
    );
    receiver
        .with_owner_term_ref(collected.roots[0], |binary| {
            let mut contents = [0; 1024];
            assert!(binary.copy_binary_window(0, &mut contents).unwrap());
            assert_eq!(contents.as_slice(), bytes.as_ref());
        })
        .unwrap();
    receiver.close();
    let key = version.snapshot().unwrap().pop().unwrap().0;
    let (_replacement, release) = version.erase(key).unwrap().into_parts();
    let release = release.unwrap();
    assert_eq!(
        release.original_area_words(),
        Ok(Some(11)),
        "one original boxed binary shared by both stored roles is copied once"
    );
    drop(release);
    drop(version);
    assert_eq!(Arc::strong_count(&bytes), 1);
}

#[test]
fn persistent_write_detach_rebinds_value_and_copies_key_binary_origin() {
    use crate::ResidentPersistentTermStoreVersion;
    use core::convert::Infallible;

    let domain = Domain::new();
    let fragments = HamtFragmentDomain::new(&domain.vm);
    let bytes: Arc<[u8]> = Arc::from(vec![0x49; 1024]);
    let value = fragments
        .sealed_leased_binary(
            BinaryStorage::ordinary(Arc::clone(&bytes)),
            ObjectKind::Binary,
            8192,
            0,
            1,
        )
        .into_owned_roots()
        .unwrap()
        .into_terms()
        .next()
        .unwrap();
    let version = publish_persistent_term_mutation(
        ResidentPersistentTermStoreVersion::new(domain.owner.fragment_publication_domain())
            .put(OwnedTerm::portable_small(1).unwrap(), value)
            .unwrap(),
    );
    let prepare = |values| {
        OwnedTerm::prepare_same_vm_process_import_batch(
            values,
            |_| -> Result<AtomIndex, Infallible> { unreachable!("all selected roots are binary") },
        )
        .unwrap()
    };
    let mut owner = RegionSetOwner::build_empty(&domain.lease).unwrap();
    let mut commit = owner
        .install_prepared_same_vm_owned_term_import_batch(
            &domain.lease,
            Box::new([]),
            prepare(vec![
                version
                    .lookup(OwnedTerm::portable_small(1).unwrap())
                    .unwrap()
                    .unwrap(),
            ]),
            RegionSetFragmentInstallVHeapBase::default(),
        )
        .unwrap();
    let original = commit.exported_roots;
    drop(std::mem::take(&mut commit.literal_area_admissions));
    let ordinary = owner
        .detach_fragment_root_batch_for_test(&domain.lease, &original)
        .result
        .unwrap();
    assert!(ordinary.report.literal_origin_metadata_requested_bytes > 0);
    let ordinary_roles = ordinary
        .fragment
        .into_owned_roots()
        .unwrap()
        .into_terms()
        .collect();
    let mut commit = owner
        .install_prepared_same_vm_owned_term_import_batch(
            &domain.lease,
            original,
            prepare(ordinary_roles),
            RegionSetFragmentInstallVHeapBase::default(),
        )
        .unwrap();
    let original = commit.rewritten_existing_roots.unwrap();
    drop(std::mem::take(&mut commit.literal_area_admissions));
    assert_eq!(commit.exported_roots[0], original[0]);
    assert_eq!(commit.report.imported_young_binary_words, 0);

    let mut session = owner
        .start_persistent_term_root_batch_detach(&domain.lease, vec![original[0], original[0]])
        .unwrap();
    finish_fragment_detach_session_for_test(&owner, &domain.lease, &mut session);
    let copied = owner
        .finish_fragment_root_batch_detach(&domain.lease, &mut session)
        .result
        .unwrap();
    assert_eq!(copied.report.literal_origin_metadata_requested_bytes, 0);
    let cohort = OwnedTermCohort::new(
        copied
            .fragment
            .into_owned_roots()
            .unwrap()
            .into_terms()
            .collect(),
    )
    .unwrap();
    let rebound = publish_persistent_term_mutation(
        ResidentPersistentTermStoreVersion::new(domain.owner.fragment_publication_domain())
            .put_cohort(cohort)
            .unwrap_or_else(|_| panic!("the forced write retains its original key/value cohort")),
    );
    let (key, value) = rebound.snapshot().unwrap().pop().unwrap();
    let mut commit = owner
        .install_prepared_same_vm_owned_term_import_batch(
            &domain.lease,
            original,
            prepare(vec![key, value]),
            RegionSetFragmentInstallVHeapBase::default(),
        )
        .unwrap();
    let original = commit.rewritten_existing_roots.unwrap();
    drop(std::mem::take(&mut commit.literal_area_admissions));
    assert_ne!(commit.exported_roots[0], original[0]);
    assert_ne!(commit.exported_roots[1], original[0]);
    assert_ne!(commit.exported_roots[0], commit.exported_roots[1]);
    assert_eq!(commit.report.imported_young_binary_words, 128);
    assert_eq!(commit.report.imported_young_binary_leases, 1);
    for root in original.iter().chain(commit.exported_roots.iter()).copied() {
        owner
            .with_owner_term_ref(root, |binary| {
                let mut contents = [0; 1024];
                assert!(binary.copy_binary_window(0, &mut contents).unwrap());
                assert_eq!(contents.as_slice(), bytes.as_ref());
            })
            .unwrap();
    }
    owner.close();
    drop(version);
    drop(rebound);
    assert_eq!(Arc::strong_count(&bytes), 1);
}

#[test]
fn production_same_vm_owned_binary_cohort_retires_source_and_output_fault_rolls_back() {
    use core::convert::Infallible;

    let domain = Domain::new();
    let fragments = HamtFragmentDomain::new(&domain.vm);
    let bytes: Arc<[u8]> = Arc::from(vec![0x71; 65]);
    let source_before = fragments.fragment_domain.lifecycle_snapshot();
    let terms = fragments
        .sealed_leased_binary(
            BinaryStorage::ordinary(Arc::clone(&bytes)),
            ObjectKind::Binary,
            520,
            0,
            2,
        )
        .into_owned_roots()
        .unwrap()
        .into_terms()
        .collect::<Vec<_>>();
    let cohort = OwnedTermCohort::new(terms).unwrap();
    let prepared = cohort
        .prepare_same_vm_process_cohort_install(|_| -> Result<AtomIndex, Infallible> {
            unreachable!("a shared root never resolves an atom")
        })
        .unwrap();
    let mut receiver = RegionSetOwner::build_empty(&domain.lease).unwrap();
    let base = RegionSetFragmentInstallVHeapBase {
        young_binary_words: 17,
        old_binary_words: usize::MAX,
    };
    let commit = receiver
        .install_prepared_same_vm_owned_term_cohort(&domain.lease, Box::new([]), prepared, base)
        .unwrap();
    let imported_words = 65 / BEAM_WORD_BYTES;
    assert_eq!(commit.exported_roots.len(), 2);
    assert_eq!(commit.exported_roots[0], commit.exported_roots[1]);
    assert_eq!(commit.report.imported_young_binary_words, imported_words);
    assert_eq!(commit.report.imported_young_binary_leases, 1);
    assert_eq!(
        commit.report.replacement_young_binary_words,
        base.young_binary_words + imported_words
    );
    assert_eq!(
        commit.report.replacement_old_binary_words,
        base.old_binary_words
    );
    assert_eq!(
        fragments.fragment_domain.lifecycle_snapshot().retirements,
        source_before.retirements + 1
    );
    assert_eq!(Arc::strong_count(&bytes), 2);
    receiver.close();
    assert_eq!(Arc::strong_count(&bytes), 1);

    let fault_bytes: Arc<[u8]> = Arc::from(vec![0x72; 65]);
    let mut terms = fragments
        .sealed_leased_binary(
            BinaryStorage::ordinary(Arc::clone(&fault_bytes)),
            ObjectKind::BitBinary,
            513,
            7,
            2,
        )
        .into_owned_roots()
        .unwrap()
        .into_terms();
    let survivor = terms.next().unwrap();
    let cohort = OwnedTermCohort::new(vec![survivor.clone(), terms.next().unwrap()]).unwrap();
    assert!(terms.next().is_none());
    let prepared = cohort
        .prepare_same_vm_process_cohort_install(|_| -> Result<AtomIndex, Infallible> {
            unreachable!("a shared root never resolves an atom")
        })
        .unwrap();
    let mut rejected_receiver = RegionSetOwner::build_empty(&domain.lease).unwrap();
    let receiver_before = owner_projection_state(&rejected_receiver);
    let lifecycle_before = fragments.fragment_domain.lifecycle_snapshot();
    arm_exact_box_overcapacity_fault();
    let failure = rejected_receiver
        .install_prepared_same_vm_owned_term_cohort(
            &domain.lease,
            Box::new([ExecutionWord::nil()]),
            prepared,
            base,
        )
        .unwrap_err();
    assert_eq!(
        failure.rejection,
        RegionSetFragmentInstallRejection::AllocationFailure
    );
    assert!(!failure.retirement_incident);
    assert_eq!(owner_projection_state(&rejected_receiver), receiver_before);
    assert_eq!(
        fragments.fragment_domain.lifecycle_snapshot().retirements,
        lifecycle_before.retirements
    );
    assert_eq!(Arc::strong_count(&fault_bytes), 2);
    drop(survivor);
    assert_eq!(
        fragments.fragment_domain.lifecycle_snapshot().retirements,
        lifecycle_before.retirements + 1
    );
    assert_eq!(Arc::strong_count(&fault_bytes), 1);
    rejected_receiver.close();
}

#[test]
fn persistent_store_sources_reject_before_nonmoving_or_fused_copy_planning() {
    use core::convert::Infallible;

    let source_domain = Domain::new();
    let destination_domain = Domain::new();
    let _fragments = HamtFragmentDomain::new(&source_domain.vm);
    let pairs = (0..40)
        .map(|value| (persistent_small(value), persistent_small(value)))
        .collect();
    let store = Arc::new(
        PersistentMapStore::from_hamt_pairs_last_wins(source_domain.vm.clone(), pairs).unwrap(),
    );
    let edge = PersistentNestedStoreEdge::from_shared(store);
    let (fragment, _) = seal_nested_store_owned_fragment(&source_domain.lease, &edge).unwrap();
    let shared = fragment.into_shared().unwrap();
    let source = PersistentRoot::from_fragment_group(shared.publish_roots().unwrap(), 0)
        .unwrap()
        .into_persistent_term_owned()
        .unwrap();
    let source_survivor = source.clone();

    let mut owned = Some(vec![source.clone()]);
    let original_batch = owned.as_ref().unwrap().as_ptr();
    let mut destination = RegionSetOwner::build_empty(&destination_domain.lease).unwrap();
    let before = owner_projection_state(&destination);
    let nonmoving = destination
        .try_install_same_vm_owned_term_import_batch(
            &destination_domain.lease,
            &mut owned,
            |_| -> Result<AtomIndex, Infallible> { unreachable!("map keys are immediate") },
            RegionSetFragmentInstallVHeapBase::default(),
        )
        .unwrap()
        .unwrap_err();
    assert_eq!(
        nonmoving.rejection,
        RegionSetFragmentInstallRejection::SourceVmMismatch
    );
    assert!(!nonmoving.retirement_incident);
    assert_eq!(owned.as_ref().unwrap().as_ptr(), original_batch);
    assert!(owned.as_ref().unwrap()[0].has_same_retained_root(&source_survivor));
    assert_eq!(owner_projection_state(&destination), before);

    let prepared = PreparedTermBuildPlan::build(1, |builder, roots| {
        let value = builder.existing(roots.get(0).unwrap())?;
        builder.select_result(value)
    })
    .unwrap()
    .prepare_same_vm_owned_term_term_build(vec![source.clone()], |atom| {
        Ok::<_, Infallible>(atom_registry::intern_atom(&atom))
    })
    .unwrap();
    let fused = destination
        .install_prepared_same_vm_owned_term_term_build(
            &destination_domain.lease,
            Box::new([]),
            prepared,
            RegionSetFragmentInstallVHeapBase::default(),
        )
        .unwrap_err();
    assert_eq!(
        fused.rejection,
        RegionSetFragmentInstallRejection::SourceVmMismatch
    );
    assert!(!fused.retirement_incident);
    assert_eq!(owner_projection_state(&destination), before);
    assert!(source.has_same_retained_root(&source_survivor));
    destination.close();
}

#[test]
fn ordinary_owned_inbox_fit_preserves_roots_aliases_and_refused_source() {
    let domain = Domain::new();
    let fragments = HamtFragmentDomain::new(&domain.vm);
    let (fragment, _) = fragments.sealed_two_root_alias_graph();
    let terms = fragment
        .into_owned_roots()
        .unwrap()
        .into_terms()
        .collect::<Vec<_>>();
    let mut owned = Some(vec![terms[0].clone(), terms[0].clone(), terms[1].clone()]);
    let original_seat = owned.as_ref().unwrap().as_ptr();
    let mut empty = RegionSetOwner::build_empty(&domain.lease).unwrap();
    let empty_before = owner_projection_state(&empty);
    assert!(
        empty
            .try_install_same_vm_owned_term_import_batch(
                &domain.lease,
                &mut owned,
                |_| -> Result<AtomIndex, core::convert::Infallible> { unreachable!() },
                RegionSetFragmentInstallVHeapBase::default(),
            )
            .unwrap()
            .unwrap()
            .is_none()
    );
    assert_eq!(owned.as_ref().unwrap().as_ptr(), original_seat);
    assert_eq!(owner_projection_state(&empty), empty_before);
    empty.close();

    let fixture = binary_graph_fixture(&domain);
    let descriptor = LiveB5Source::open(&fixture.owner).unwrap().descriptor;
    let grown = fixture
        .owner
        .grow_stopped(
            fixture.roots,
            B5Growth {
                young_capacity: descriptor.young_capacity + 32,
                old_capacity: descriptor.old_capacity,
                cold_capacity: descriptor.cold_capacity,
            },
        )
        .unwrap_or_else(|_| panic!("the original fixture grows"));
    let mut owner = grown.owner;
    let roots = grown.roots;
    let identity = owner.root_scan_identity(&domain.lease).unwrap();
    let before = owner_projection_state(&owner);
    let totals = owner.scan_binary_vheap(&roots).unwrap();
    let base = RegionSetFragmentInstallVHeapBase {
        young_binary_words: totals.young_words,
        old_binary_words: totals.old_words,
    };
    let failure = owner
        .try_install_same_vm_owned_term_import_batch_inner(
            &domain.lease,
            &mut owned,
            |_| -> Result<AtomIndex, core::convert::Infallible> { unreachable!() },
            base,
            OwnedTermImportBatchFaultSelector::selected(OwnedTermImportBatchFaultPoint::Copy(
                FragmentHeapCopyFaultPoint::BeforeSwap,
            )),
        )
        .unwrap()
        .unwrap_err();
    assert_eq!(
        failure.rejection,
        RegionSetFragmentInstallRejection::PreparationPanicked
    );
    assert_eq!(owned.as_ref().unwrap().as_ptr(), original_seat);
    assert_eq!(owner_projection_state(&owner), before);
    let commit = owner
        .try_install_same_vm_owned_term_import_batch(
            &domain.lease,
            &mut owned,
            |_| -> Result<AtomIndex, core::convert::Infallible> { unreachable!() },
            base,
        )
        .unwrap()
        .unwrap()
        .expect("the complete ordinary alias graph fits");
    assert!(owned.is_none());
    assert!(commit.rewritten_existing_roots.is_none());
    assert!(
        owner
            .root_scan_identity(&domain.lease)
            .unwrap()
            .same_publication(&identity)
    );
    for root in roots.iter().copied() {
        owner.shallow_validate_root_word(&identity, root).unwrap();
    }
    assert_eq!(commit.exported_roots[0], commit.exported_roots[1]);
    assert_ne!(commit.exported_roots[0], commit.exported_roots[2]);
    assert_eq!(commit.report.imported_allocation_words, 4);
    assert_eq!(
        commit.report.replacement_young_binary_words,
        base.young_binary_words
    );
    assert_eq!(
        commit.report.replacement_old_binary_words,
        base.old_binary_words
    );
    owner.close();
}

#[test]
fn production_owned_import_batch_commits_distinct_backings_and_same_backing_alias_once() {
    use core::convert::Infallible;

    let domain = Domain::new();
    // A zero-source root export is a typed refusal, whereas a public
    // all-inline owned batch publishes without physical object backing.
    let empty = RegionSetOwner::build_empty(&domain.lease).unwrap();
    let before = owner_projection_state(&empty);
    let base = RegionSetFragmentInstallVHeapBase {
        young_binary_words: 41,
        old_binary_words: 43,
    };
    let refusal = match empty.install_multi_fragment_copy_with_output(
        &domain.lease,
        Box::new([]),
        Vec::new(),
        MultiFragmentOutputPlan::ExportSelectedRoots {
            expected: 0,
            incoming_message_copy: None,
        },
        base,
        &OwnedTermImportBatchFaultSelector::default(),
    ) {
        Err(failure) => failure,
        Ok(_) => panic!("zero-source root export must refuse"),
    };
    assert_eq!(refusal.rejection, FragmentHeapCopyRejection::InvalidRoot);
    assert!(refusal.retirement_incident.is_none());
    let mut empty = refusal.owner;
    assert_eq!(owner_projection_state(&empty), before);
    let inline = OwnedTerm::prepare_same_vm_process_import_batch(
        vec![OwnedTerm::portable_small(37).unwrap()],
        |_| -> Result<AtomIndex, Infallible> { unreachable!() },
    )
    .unwrap();
    let inline = empty
        .install_prepared_same_vm_owned_term_import_batch(&domain.lease, Box::new([]), inline, base)
        .unwrap();
    assert_eq!(
        inline.exported_roots.as_ref(),
        [ExecutionWord::small(37).unwrap()]
    );
    assert!(inline.rewritten_existing_roots.is_none());
    assert_eq!(inline.report.replacement_young_binary_words, 41);
    assert_eq!(inline.report.replacement_old_binary_words, 43);
    assert!(!inline.retirement_incident);
    assert_eq!(owner_projection_state(&empty), before);
    empty.close();
    let fragments = HamtFragmentDomain::new(&domain.vm);
    let owner = RegionSetOwner::build_empty(&domain.lease).unwrap();
    let (existing_fragment, _) = fragments.sealed_two_root_alias_graph();
    let existing_transit = owner
        .prepare_fragment_heap_copy_transit(&domain.lease, existing_fragment)
        .unwrap();
    let existing = owner
        .install_fragment_copy(&domain.lease, Box::new([]), existing_transit)
        .unwrap_or_else(|_| panic!("direct destination roots must install"));
    let mut receiver = existing.owner;
    let stale_existing = existing.exported_roots.clone();

    let first_bytes: Arc<[u8]> = Arc::from(vec![0x81; 65]);
    let second_bytes: Arc<[u8]> = Arc::from(vec![0x82; 65]);
    let mut first_terms = fragments
        .sealed_leased_binary(
            BinaryStorage::ordinary(Arc::clone(&first_bytes)),
            ObjectKind::Binary,
            520,
            0,
            1,
        )
        .into_owned_roots()
        .unwrap()
        .into_terms();
    let first = first_terms.next().unwrap();
    assert!(first_terms.next().is_none());
    let first_survivor = first.clone();
    let first_alias = first.clone();
    let mut second_terms = fragments
        .sealed_leased_binary(
            BinaryStorage::ordinary(Arc::clone(&second_bytes)),
            ObjectKind::BitBinary,
            513,
            7,
            1,
        )
        .into_owned_roots()
        .unwrap()
        .into_terms();
    let second = second_terms.next().unwrap();
    assert!(second_terms.next().is_none());
    let second_survivor = second.clone();
    let prepared = OwnedTerm::prepare_same_vm_process_import_batch(
        vec![
            first,
            second,
            first_alias,
            OwnedTerm::portable_small(37).unwrap(),
        ],
        |_| -> Result<AtomIndex, Infallible> {
            unreachable!("the fixture contains no portable atom")
        },
    )
    .unwrap();
    let base = RegionSetFragmentInstallVHeapBase {
        young_binary_words: 19,
        old_binary_words: usize::MAX,
    };
    let commit = receiver
        .install_prepared_same_vm_owned_term_import_batch(
            &domain.lease,
            existing.exported_roots,
            prepared,
            base,
        )
        .unwrap();
    assert_eq!(commit.exported_roots.len(), 4);
    assert_eq!(commit.exported_roots[0], commit.exported_roots[2]);
    assert_ne!(commit.exported_roots[0], commit.exported_roots[1]);
    assert_eq!(
        commit.exported_roots[3].decode().unwrap(),
        DecodedExecutionWord::Small(37)
    );
    assert_eq!(commit.report.exported_roots, 3);
    assert_eq!(commit.report.imported_young_binary_leases, 2);
    assert_eq!(
        commit.report.imported_young_binary_words,
        2 * (65 / BEAM_WORD_BYTES)
    );
    assert_eq!(
        commit.report.replacement_young_binary_words,
        base.young_binary_words + 2 * (65 / BEAM_WORD_BYTES)
    );
    assert_eq!(
        commit.report.replacement_old_binary_words,
        base.old_binary_words
    );
    let rewritten = commit.rewritten_existing_roots.as_ref().unwrap();
    assert_eq!(rewritten.len(), 2);
    let identity = receiver.root_scan_identity(&domain.lease).unwrap();
    for root in rewritten.iter().copied() {
        receiver
            .shallow_validate_root_word(&identity, root)
            .unwrap();
    }
    for root in stale_existing {
        assert!(
            receiver
                .shallow_validate_root_word(&identity, root)
                .is_err()
        );
    }
    assert_eq!(Arc::strong_count(&first_bytes), 3);
    assert_eq!(Arc::strong_count(&second_bytes), 3);
    receiver.close();
    assert_eq!(Arc::strong_count(&first_bytes), 2);
    assert_eq!(Arc::strong_count(&second_bytes), 2);

    let mut first_receiver = RegionSetOwner::build_empty(&domain.lease).unwrap();
    first_receiver
        .install_prepared_same_vm_owned_term(
            &domain.lease,
            Box::new([]),
            first_survivor
                .prepare_same_vm_process_install(|_| -> Result<AtomIndex, Infallible> {
                    unreachable!("a shared root never resolves an atom")
                })
                .unwrap(),
            RegionSetFragmentInstallVHeapBase::default(),
        )
        .unwrap();
    let mut second_receiver = RegionSetOwner::build_empty(&domain.lease).unwrap();
    second_receiver
        .install_prepared_same_vm_owned_term(
            &domain.lease,
            Box::new([]),
            second_survivor
                .prepare_same_vm_process_install(|_| -> Result<AtomIndex, Infallible> {
                    unreachable!("a shared root never resolves an atom")
                })
                .unwrap(),
            RegionSetFragmentInstallVHeapBase::default(),
        )
        .unwrap();
    first_receiver.close();
    second_receiver.close();
    assert_eq!(Arc::strong_count(&first_bytes), 1);
    assert_eq!(Arc::strong_count(&second_bytes), 1);
}

#[test]
fn get_map_elements_mixed_roots_append_or_replace_one_complete_cohort() {
    for fitting in [true, false] {
        let domain = Domain::new();
        let fragments = HamtFragmentDomain::new(&domain.vm);
        let owner = RegionSetOwner::build(
            &domain.lease,
            FreshB5Input {
                young: direct_input(2, DirectStartShape::Cons),
                old: FreshDirectInput::empty(),
                resident_descriptors: Box::new([]),
                descriptor_capacity: 0,
            },
        )
        .unwrap();
        let resident = owner
            .direct_execution_word_for_test(DirectSpace::Young, 0, DirectKind::Cons)
            .unwrap();
        let (owner, roots): (RegionSetOwner, Box<[ExecutionWord]>) = if fitting {
            let grown = owner
                .grow_stopped(
                    Box::new([resident]),
                    B5Growth {
                        young_capacity: 16,
                        old_capacity: 0,
                        cold_capacity: 0,
                    },
                )
                .unwrap_or_else(|failure| {
                    panic!("the fitting receiver grows: {:?}", failure.rejection)
                });
            (grown.owner, grown.roots)
        } else {
            (owner, Box::new([resident]))
        };
        let current_resident = roots[0];
        let before = owner_projection_state(&owner);
        let base = RegionSetFragmentInstallVHeapBase {
            young_binary_words: 41,
            old_binary_words: 43,
        };
        let make_plan = || {
            MultiFragmentOutputPlan::GetMapElements(GetMapElementsBuildPlan {
                roots: Box::new([
                    GetMapElementsBuildRoot::Resident { root_ordinal: 0 },
                    GetMapElementsBuildRoot::Imported(PersistentMapPairBuildRoot::Fragment {
                        source: 0,
                        root: 0,
                    }),
                    GetMapElementsBuildRoot::Imported(PersistentMapPairBuildRoot::Inline(
                        ExecutionWord::small(97).unwrap(),
                    )),
                    GetMapElementsBuildRoot::Imported(PersistentMapPairBuildRoot::Fragment {
                        source: 0,
                        root: 0,
                    }),
                    GetMapElementsBuildRoot::Imported(PersistentMapPairBuildRoot::Fragment {
                        source: 0,
                        root: 1,
                    }),
                    GetMapElementsBuildRoot::Resident { root_ordinal: 0 },
                ]),
            })
        };
        if fitting {
            let transit = owner
                .prepare_fragment_heap_copy_transit(
                    &domain.lease,
                    fragments.sealed_two_root_alias_graph().0,
                )
                .unwrap();
            let failure = owner
                .install_multi_fragment_copy_with_output(
                    &domain.lease,
                    roots,
                    vec![transit],
                    make_plan(),
                    base,
                    &OwnedTermImportBatchFaultSelector::selected(
                        OwnedTermImportBatchFaultPoint::Copy(
                            FragmentHeapCopyFaultPoint::AfterCandidateValidation,
                        ),
                    ),
                )
                .err()
                .expect("precommit fault refuses without publishing");
            assert_eq!(owner_projection_state(&failure.owner), before);
            assert!(failure.retirement_incident.is_none());
            let owner = failure.owner;
            let transit = owner
                .prepare_fragment_heap_copy_transit(
                    &domain.lease,
                    fragments.sealed_two_root_alias_graph().0,
                )
                .unwrap();
            let result = owner
                .install_multi_fragment_copy_with_output(
                    &domain.lease,
                    Box::new([current_resident]),
                    vec![transit],
                    make_plan(),
                    base,
                    &OwnedTermImportBatchFaultSelector::default(),
                )
                .unwrap_or_else(|failure| {
                    panic!("the selected cohort fits: {:?}", failure.rejection)
                });
            assert_eq!(
                owner_projection_state(&result.owner).base_address,
                before.base_address
            );
            assert_eq!(result.existing_roots.as_ref(), &[current_resident]);
            assert_eq!(result.source_root_counts.as_ref(), &[2]);
            assert_eq!(result.exported_roots[0], current_resident);
            assert_eq!(result.exported_roots[0], result.exported_roots[5]);
            assert_eq!(result.exported_roots[2], ExecutionWord::small(97).unwrap());
            assert_eq!(result.exported_roots[1], result.exported_roots[3]);
            assert_ne!(result.exported_roots[1], result.exported_roots[4]);
            assert_eq!(result.imported_allocation_words, 4);
            assert_eq!(result.imported_binary_vheap, B5BinaryVHeapScan::default());
            assert_eq!(
                result.replacement_young_binary_words,
                base.young_binary_words
            );
            assert_eq!(result.replacement_old_binary_words, base.old_binary_words);
            result.owner.close();
        } else {
            let transit = owner
                .prepare_fragment_heap_copy_transit(
                    &domain.lease,
                    fragments.sealed_two_root_alias_graph().0,
                )
                .unwrap();
            let result = owner
                .install_multi_fragment_copy_with_output(
                    &domain.lease,
                    roots,
                    vec![transit],
                    make_plan(),
                    base,
                    &OwnedTermImportBatchFaultSelector::default(),
                )
                .unwrap_or_else(|failure| {
                    panic!("the selected cohort replaces: {:?}", failure.rejection)
                });
            assert_ne!(
                owner_projection_state(&result.owner).base_address,
                before.base_address
            );
            assert_eq!(result.exported_roots[0], result.existing_roots[0]);
            assert_eq!(result.exported_roots[0], result.exported_roots[5]);
            assert_eq!(result.exported_roots[2], ExecutionWord::small(97).unwrap());
            assert_eq!(result.exported_roots[1], result.exported_roots[3]);
            assert_ne!(result.exported_roots[1], result.exported_roots[4]);
            assert_eq!(result.source_root_counts.as_ref(), &[2]);
            assert_eq!(result.imported_allocation_words, 4);
            result.owner.close();
        }
    }
}

#[test]
fn production_owned_import_batch_faults_retire_every_source_before_publication() {
    use core::convert::Infallible;

    let domain = Domain::new();
    let fragments = HamtFragmentDomain::new(&domain.vm);
    let owner = RegionSetOwner::build_empty(&domain.lease).unwrap();
    let (existing_fragment, _) = fragments.sealed_two_root_alias_graph();
    let existing_transit = owner
        .prepare_fragment_heap_copy_transit(&domain.lease, existing_fragment)
        .unwrap();
    let existing = owner
        .install_fragment_copy(&domain.lease, Box::new([]), existing_transit)
        .unwrap_or_else(|_| panic!("direct destination roots must install"));
    let mut receiver = existing.owner;
    let existing_roots = existing.exported_roots;
    let base = RegionSetFragmentInstallVHeapBase {
        young_binary_words: 43,
        old_binary_words: usize::MAX,
    };
    let faults = [
        OwnedTermImportBatchFaultPoint::BeforeOutputScratch,
        OwnedTermImportBatchFaultPoint::BeforeSourceTransitScratch,
        OwnedTermImportBatchFaultPoint::BeforeSourceAdmission(2),
        OwnedTermImportBatchFaultPoint::AfterSourcePlan(1),
        OwnedTermImportBatchFaultPoint::AfterSourcePlan(2),
        OwnedTermImportBatchFaultPoint::AfterCumulativeLayout,
        OwnedTermImportBatchFaultPoint::Copy(FragmentHeapCopyFaultPoint::AfterExportedRoot(2)),
        OwnedTermImportBatchFaultPoint::Copy(FragmentHeapCopyFaultPoint::AfterCandidateValidation),
        OwnedTermImportBatchFaultPoint::Copy(FragmentHeapCopyFaultPoint::BeforeFinalMatch),
        OwnedTermImportBatchFaultPoint::Copy(FragmentHeapCopyFaultPoint::BeforeSwap),
    ];

    for (fault_index, fault) in faults.into_iter().enumerate() {
        let first_bytes: Arc<[u8]> = Arc::from(vec![0x91; 65]);
        let second_bytes: Arc<[u8]> = Arc::from(vec![0x92; 65]);
        let first = fragments
            .sealed_leased_binary(
                BinaryStorage::ordinary(Arc::clone(&first_bytes)),
                ObjectKind::Binary,
                520,
                0,
                1,
            )
            .into_owned_roots()
            .unwrap()
            .into_terms()
            .next()
            .unwrap();
        let second = fragments
            .sealed_leased_binary(
                BinaryStorage::ordinary(Arc::clone(&second_bytes)),
                ObjectKind::BitBinary,
                513,
                7,
                1,
            )
            .into_owned_roots()
            .unwrap()
            .into_terms()
            .next()
            .unwrap();
        let first_survivor = first.clone();
        let second_survivor = second.clone();
        let prepared = OwnedTerm::prepare_same_vm_process_import_batch(
            vec![first, second],
            |_| -> Result<AtomIndex, Infallible> {
                unreachable!("the fixture contains no portable atom")
            },
        )
        .unwrap();
        let owner_before = owner_projection_state(&receiver);
        let roots_before = existing_roots.clone();
        let lifecycle_before = fragments.fragment_domain.lifecycle_snapshot();
        let failure = match receiver.install_prepared_same_vm_owned_term_import_batch_with_fault(
            &domain.lease,
            existing_roots.clone(),
            prepared,
            base,
            fault,
        ) {
            Ok(_) => panic!("fault row {fault_index} committed unexpectedly: {fault:?}"),
            Err(failure) => failure,
        };
        assert!(matches!(
            failure.rejection,
            RegionSetFragmentInstallRejection::AllocationFailure
                | RegionSetFragmentInstallRejection::PreparationPanicked
        ));
        assert_eq!(
            owner_projection_state(&receiver),
            owner_before,
            "fault row {fault_index} changed the destination owner"
        );
        assert_eq!(existing_roots, roots_before);
        let lifecycle_after = fragments.fragment_domain.lifecycle_snapshot();
        assert_eq!(
            lifecycle_after.retirements, lifecycle_before.retirements,
            "fault row {fault_index} retired a surviving source backing"
        );
        assert_eq!(
            lifecycle_after.live_registrations,
            lifecycle_before.live_registrations
        );
        assert_eq!(
            lifecycle_after.live_backing_requested_bytes,
            lifecycle_before.live_backing_requested_bytes
        );
        assert_eq!(
            lifecycle_after.live_manifest_retained_binary_bytes,
            lifecycle_before.live_manifest_retained_binary_bytes
        );
        assert_eq!(Arc::strong_count(&first_bytes), 2);
        assert_eq!(Arc::strong_count(&second_bytes), 2);
        drop((first_survivor, second_survivor));
        assert_eq!(Arc::strong_count(&first_bytes), 1);
        assert_eq!(Arc::strong_count(&second_bytes), 1);
    }

    let projection_before_portable = owner_projection_state(&receiver);
    let portable = OwnedTerm::prepare_same_vm_process_import_batch(
        vec![
            OwnedTerm::portable_small(7).unwrap(),
            OwnedTerm::portable_nil(),
        ],
        |_| -> Result<AtomIndex, Infallible> { unreachable!("small and nil do not resolve atoms") },
    )
    .unwrap();
    let portable_commit = receiver
        .install_prepared_same_vm_owned_term_import_batch(
            &domain.lease,
            existing_roots.clone(),
            portable,
            base,
        )
        .unwrap();
    assert!(portable_commit.rewritten_existing_roots.is_none());
    assert_eq!(portable_commit.report.exported_roots, 0);
    assert_eq!(portable_commit.report.replacement_young_binary_words, 43);
    assert_eq!(
        portable_commit.report.replacement_old_binary_words,
        usize::MAX
    );
    assert_eq!(
        portable_commit.exported_roots[0].decode().unwrap(),
        DecodedExecutionWord::Small(7)
    );
    assert_eq!(
        portable_commit.exported_roots[1].decode().unwrap(),
        DecodedExecutionWord::Nil
    );
    assert_eq!(
        owner_projection_state(&receiver),
        projection_before_portable
    );

    let hostile_first = fragments
        .sealed_tuple(&[71])
        .0
        .into_owned_roots()
        .unwrap()
        .into_terms()
        .next()
        .unwrap();
    let hostile_second = fragments
        .sealed_tuple(&[72])
        .0
        .into_owned_roots()
        .unwrap()
        .into_terms()
        .next()
        .unwrap();
    let hostile_lifecycle_before = fragments.fragment_domain.lifecycle_snapshot();
    let hostile = OwnedTerm::prepare_same_vm_process_import_batch(
        vec![hostile_first, hostile_second],
        |_| -> Result<AtomIndex, Infallible> {
            unreachable!("the fixture contains no portable atom")
        },
    )
    .unwrap();
    let hostile_commit = receiver
        .install_prepared_same_vm_owned_term_import_batch_with_fault(
            &domain.lease,
            existing_roots,
            hostile,
            base,
            OwnedTermImportBatchFaultPoint::Copy(
                FragmentHeapCopyFaultPoint::PanicOnSourceRetirement,
            ),
        )
        .unwrap();
    assert!(hostile_commit.retirement_incident);
    assert_eq!(
        fragments.fragment_domain.lifecycle_snapshot().retirements,
        hostile_lifecycle_before.retirements + 2
    );
    receiver.close();
}

#[test]
fn incoming_owned_message_copies_each_child_and_role_occurrence() {
    let domain = Domain::new();
    let build = |capacity| {
        let mut young = FreshDirectInput::empty();
        young.capacity = capacity;
        RegionSetOwner::build(
            &domain.lease,
            FreshB5Input {
                young,
                old: FreshDirectInput::empty(),
                resident_descriptors: Box::new([]),
                descriptor_capacity: 0,
            },
        )
        .unwrap()
    };
    let mut sender = build(128);
    let plan = PreparedTermBuildPlan::build(0, |builder, _| {
        let item = builder.small(7)?;
        let mut list = builder.nil()?;
        for _ in 0..10 {
            list = builder.cons(item, list)?;
        }
        let pair = builder.tuple(&[list, list])?;
        builder.select_result(pair)
    })
    .unwrap()
    .prepare_same_vm_process_term_build_with_transient_pins(
        |_| -> Result<AtomIndex, core::convert::Infallible> { unreachable!() },
        0,
        0,
    )
    .unwrap();
    let base = RegionSetFragmentInstallVHeapBase::default();
    let root = sender
        .install_prepared_term_build(&domain.lease, Box::new([]), base, plan)
        .unwrap()
        .exported_root;
    assert_eq!(sender.heap_word_observation().young_words, 23);
    let detached = sender
        .detach_fragment_root_batch_for_test(&domain.lease, &[root])
        .result
        .unwrap();
    let owned = detached
        .fragment
        .into_owned_roots()
        .unwrap()
        .into_terms()
        .next()
        .unwrap();
    let source_before = owner_projection_state(&sender);
    // The same absent fit means ordinary Heap storage or an off-heap
    // Fragment according to the original copy purpose.
    for (capacity, message, fast, free, role_count, expected_words, expected_fragment) in [
        (128, false, false, None, 2, 23, 0),
        (128, true, false, Some(44), 1, 43, 0),
        (128, true, false, Some(43), 1, 43, 43),
        (128, true, false, Some(87), 2, 86, 0),
        (128, true, false, None, 2, 86, 86),
        (16, true, false, Some(44), 1, 43, 0),
        (128, true, true, Some(44), 1, 43, 0),
        (128, true, true, Some(43), 1, 43, 43),
        (128, true, true, None, 2, 86, 86),
        (16, true, true, Some(44), 1, 43, 0),
    ] {
        let mut receiver = build(capacity);
        let original = owner_projection_state(&receiver);
        let prepare = || {
            let prepared = OwnedTerm::prepare_same_vm_process_import_batch(
                vec![owned.clone(); role_count],
                |_| -> Result<AtomIndex, core::convert::Infallible> { unreachable!() },
            )
            .unwrap();
            if message {
                prepared.with_incoming_message_allocation(
                    free.map(RegionSetIncomingMessageAllocation::new),
                )
            } else {
                prepared
            }
        };
        if message && !fast && role_count == 2 {
            let before = owner_projection_state(&receiver);
            for fault in [
                FragmentHeapCopyFaultPoint::AfterImportedWord(4),
                FragmentHeapCopyFaultPoint::BeforeSwap,
            ] {
                assert!(
                    receiver
                        .install_prepared_same_vm_owned_term_import_batch_with_fault(
                            &domain.lease,
                            Box::new([]),
                            prepare(),
                            base,
                            OwnedTermImportBatchFaultPoint::Copy(fault),
                        )
                        .is_err()
                );
                assert_eq!(owner_projection_state(&receiver), before);
                assert_eq!(owner_projection_state(&sender), source_before);
            }
        }
        let commit = if fast {
            let mut retained = Some(vec![owned.clone(); role_count]);
            let original_seat = retained.as_ref().unwrap().as_ptr();
            let ready = receiver
                .try_install_same_vm_incoming_message_batch(
                    &domain.lease,
                    &mut retained,
                    |_| -> Result<AtomIndex, core::convert::Infallible> { unreachable!() },
                    free.map(RegionSetIncomingMessageAllocation::new),
                    base,
                )
                .unwrap()
                .unwrap();
            if capacity >= expected_words {
                assert!(retained.is_none());
                ready.expect("the complete Message occurrence graph fits")
            } else {
                assert!(ready.is_none());
                assert_eq!(retained.as_ref().unwrap().as_ptr(), original_seat);
                assert_eq!(owner_projection_state(&receiver), original);
                let prepared = OwnedTerm::prepare_same_vm_process_import_batch(
                    retained.take().unwrap(),
                    |_| -> Result<AtomIndex, core::convert::Infallible> { unreachable!() },
                )
                .unwrap()
                .with_incoming_message_allocation(
                    free.map(RegionSetIncomingMessageAllocation::new),
                );
                receiver
                    .install_prepared_same_vm_owned_term_import_batch(
                        &domain.lease,
                        Box::new([]),
                        prepared,
                        base,
                    )
                    .unwrap()
            }
        } else {
            receiver
                .install_prepared_same_vm_owned_term_import_batch(
                    &domain.lease,
                    Box::new([]),
                    prepare(),
                    base,
                )
                .unwrap()
        };
        let installed = owner_projection_state(&receiver);
        if capacity >= expected_words {
            assert_eq!(installed.base_address, original.base_address);
            assert_eq!(installed.requested_bytes, original.requested_bytes);
        } else {
            assert_ne!(installed.base_address, original.base_address);
        }
        assert_eq!(commit.exported_roots.len(), role_count);
        assert_eq!(receiver.heap_word_observation().young_words, expected_words);
        assert_eq!(commit.report.imported_allocation_words, expected_words);
        let source = LiveB5Source::open(&receiver).unwrap();
        assert_eq!(source.descriptor.young_fragment_words, expected_fragment);
        for root in commit.exported_roots.iter().copied() {
            receiver
                .with_term_ref(&domain.lease, root, |term| {
                    let first = term.tuple_element_word(0).unwrap().unwrap();
                    let second = term.tuple_element_word(1).unwrap().unwrap();
                    assert_eq!(first == second, !message);
                    assert_eq!(term.flat_copy_words(), Ok(43));
                })
                .unwrap();
        }
        if role_count == 2 {
            assert_eq!(
                commit.exported_roots[0] == commit.exported_roots[1],
                !message
            );
        }
        trace_b5_reachability(
            &LiveB5Source::open(&receiver).unwrap(),
            &commit.exported_roots,
        )
        .unwrap();
        receiver.close();
        assert_eq!(owner_projection_state(&sender), source_before);
    }
    sender.close();
}

#[test]
fn incoming_direct_hamt_message_numbers_term_links_without_controls() {
    let domain = Domain::new();
    let base = RegionSetFragmentInstallVHeapBase::default();
    let plan = PreparedTermBuildPlan::build(0, |builder, _| {
        let mut pairs = Vec::new();
        for number in 1..=64 {
            let element = builder.small(number)?;
            let key = builder.tuple(&[element])?;
            // Ordinary construction shares this tuple across both edges.
            pairs.push((key, key));
        }
        let map = builder.canonical_map_from_destination_ordered_roots(&pairs)?;
        builder.select_result(map)
    })
    .unwrap()
    .prepare_same_vm_process_term_build_with_transient_pins(
        |_| -> Result<AtomIndex, Infallible> { unreachable!() },
        0,
        0,
    )
    .unwrap();
    let mut flat_owner = RegionSetOwner::build_empty(&domain.lease).unwrap();
    let flat = flat_owner
        .install_prepared_term_build(&domain.lease, Box::new([]), base, plan)
        .unwrap()
        .exported_root;
    let flat_owned = flat_owner
        .detach_fragment_root_batch_for_test(&domain.lease, &[flat])
        .result
        .unwrap()
        .fragment
        .into_owned_roots()
        .unwrap()
        .into_terms()
        .next()
        .unwrap();
    flat_owner.close();

    // Canonical ordinary import selects the real direct HAMT producer.
    let prepared = OwnedTerm::prepare_same_vm_process_import_batch(
        vec![flat_owned],
        |_| -> Result<AtomIndex, Infallible> { unreachable!() },
    )
    .unwrap();
    let mut sender = RegionSetOwner::build_empty(&domain.lease).unwrap();
    let root = sender
        .install_prepared_same_vm_owned_term_import_batch(
            &domain.lease,
            Box::new([]),
            prepared,
            base,
        )
        .unwrap()
        .exported_roots[0];
    assert!(matches!(
        checked_map_root_kind(&sender, root),
        DirectMapAllocationKind::HamtHead { map_size: 64, .. }
    ));
    let source = LiveB5Source::open(&sender).unwrap();
    assert!((0..source.descriptor.young_len).any(|index| {
        super::map_allocation::DirectMapAllocationView::at(&source, DirectSpace::Young, index)
            .unwrap()
            .is_some_and(|view| matches!(view.kind(), DirectMapAllocationKind::Bitmap { .. }))
    }));
    sender
        .with_owner_term_ref(root, |term| {
            assert_eq!(
                term.visit_map_entries(|key, value| {
                    assert_eq!(key.execution_word(), value.execution_word());
                    true
                })
                .unwrap(),
                Some(64)
            );
        })
        .unwrap();
    let owned = sender
        .detach_fragment_root_batch_for_test(&domain.lease, &[root])
        .result
        .unwrap()
        .fragment
        .into_owned_roots()
        .unwrap()
        .into_terms()
        .next()
        .unwrap();
    let source_before = owner_projection_state(&sender);
    for nonmoving in [false, true] {
        let mut young = FreshDirectInput::empty();
        young.capacity = 4096;
        let mut receiver = RegionSetOwner::build(
            &domain.lease,
            FreshB5Input {
                young,
                old: FreshDirectInput::empty(),
                resident_descriptors: Box::new([]),
                descriptor_capacity: 0,
            },
        )
        .unwrap();
        let original = owner_projection_state(&receiver);
        let commit = if nonmoving {
            let mut retained = Some(vec![owned.clone(), owned.clone()]);
            let commit = receiver
                .try_install_same_vm_incoming_message_batch(
                    &domain.lease,
                    &mut retained,
                    |_| -> Result<AtomIndex, Infallible> { unreachable!() },
                    None,
                    base,
                )
                .unwrap()
                .unwrap()
                .expect("the complete direct HAMT message fits the original tail");
            assert!(retained.is_none());
            assert_eq!(
                owner_projection_state(&receiver).base_address,
                original.base_address
            );
            commit
        } else {
            let prepared = OwnedTerm::prepare_same_vm_process_import_batch(
                vec![owned.clone(), owned.clone()],
                |_| -> Result<AtomIndex, Infallible> { unreachable!() },
            )
            .unwrap()
            .with_incoming_message_allocation(None);
            receiver
                .install_prepared_same_vm_owned_term_import_batch(
                    &domain.lease,
                    Box::new([]),
                    prepared,
                    base,
                )
                .unwrap()
        };
        assert_ne!(commit.exported_roots[0], commit.exported_roots[1]);
        for root in commit.exported_roots.iter().copied() {
            receiver
                .with_owner_term_ref(root, |term| {
                    let mut seen = [false; 64];
                    assert_eq!(
                        term.visit_map_entries(|key, value| {
                            assert_ne!(key.execution_word(), value.execution_word());
                            assert_eq!(key.tuple_arity().unwrap(), Some(1));
                            assert_eq!(value.tuple_arity().unwrap(), Some(1));
                            let number = key
                                .with_tuple_element(0, |item| item.as_small())
                                .unwrap()
                                .unwrap()
                                .unwrap();
                            assert_eq!(
                                value.with_tuple_element(0, |item| item.as_small()).unwrap(),
                                Some(Some(number))
                            );
                            let index = usize::try_from(number - 1).unwrap();
                            assert!(!seen[index]);
                            seen[index] = true;
                            true
                        })
                        .unwrap(),
                        Some(64)
                    );
                    assert!(seen.into_iter().all(|entry| entry));
                })
                .unwrap();
        }
        trace_b5_reachability(
            &LiveB5Source::open(&receiver).unwrap(),
            &commit.exported_roots,
        )
        .unwrap();
        assert_eq!(owner_projection_state(&sender), source_before);
        receiver.close();
    }
    sender.close();
}

#[test]
fn incoming_cold_message_duplicates_integer_edges_and_uses_complete_fit() {
    let domain = Domain::new();
    let mut sender = RegionSetOwner::build_empty(&domain.lease).unwrap();
    let prepared = PreparedTermBuildPlan::build(0, |builder, _| {
        let big = builder.bigint(NumBigInt::from(1_u8) << 80_usize)?;
        let value = builder.tuple(&[big, big])?;
        builder.select_result(value)
    })
    .unwrap()
    .prepare_same_vm_process_term_build_with_transient_pins(
        |_| -> Result<AtomIndex, core::convert::Infallible> { unreachable!() },
        0,
        0,
    )
    .unwrap();
    let base = RegionSetFragmentInstallVHeapBase::default();
    let root = sender
        .install_prepared_term_build(&domain.lease, Box::new([]), base, prepared)
        .unwrap()
        .exported_root;
    assert_eq!(sender.heap_word_observation().young_words, 6);
    let detached = sender
        .detach_fragment_root_batch_for_test(&domain.lease, &[root])
        .result
        .unwrap();
    let owned = detached
        .fragment
        .into_owned_roots()
        .unwrap()
        .into_terms()
        .next()
        .unwrap();
    let before = owner_projection_state(&sender);
    for (message, free, expected_words, fragments) in [
        (false, None, 6, 0),
        (true, Some(10), 9, 0),
        (true, Some(9), 9, 9),
        (true, None, 9, 9),
    ] {
        let mut receiver = RegionSetOwner::build_empty(&domain.lease).unwrap();
        let prepared = OwnedTerm::prepare_same_vm_process_import_batch(
            vec![owned.clone()],
            |_| -> Result<AtomIndex, core::convert::Infallible> { unreachable!() },
        )
        .unwrap();
        let prepared = if message {
            prepared
                .with_incoming_message_allocation(free.map(RegionSetIncomingMessageAllocation::new))
        } else {
            prepared
        };
        let commit = receiver
            .install_prepared_same_vm_owned_term_import_batch(
                &domain.lease,
                Box::new([]),
                prepared,
                base,
            )
            .unwrap();
        let observation = receiver.heap_word_observation();
        assert_eq!(observation.young_words, expected_words);
        assert_eq!(observation.young_fragment_words, fragments);
        assert_eq!(
            receiver.generation_word_lens().0,
            if message { 11 } else { 7 },
            "direct bignums occupy inline header, sign, and limb words"
        );
        receiver
            .with_term_ref(&domain.lease, commit.exported_roots[0], |term| {
                let first = term.tuple_element_word(0).unwrap().unwrap();
                let second = term.tuple_element_word(1).unwrap().unwrap();
                assert_eq!(first == second, !message);
                assert_eq!(term.flat_copy_words(), Ok(9));
            })
            .unwrap();
        receiver.close();
        assert_eq!(owner_projection_state(&sender), before);
    }
    for free in [Some(12), Some(11), None] {
        let mut receiver = RegionSetOwner::build_empty(&domain.lease).unwrap();
        let prepared = PreparedTermBuildPlan::build(1, |builder, roots| {
            let reason = builder.existing(roots.get(0).unwrap())?;
            let envelope = builder.tuple(&[reason])?;
            builder.select_result(envelope)
        })
        .unwrap()
        .prepare_same_vm_owned_term_term_build(
            vec![owned.clone()],
            |_| -> Result<AtomIndex, core::convert::Infallible> { unreachable!() },
        )
        .unwrap()
        .with_incoming_message_allocation(free.map(RegionSetIncomingMessageAllocation::new));
        let commit = receiver
            .install_prepared_same_vm_owned_term_term_build(
                &domain.lease,
                Box::new([]),
                prepared,
                base,
            )
            .unwrap();
        let observation = receiver.heap_word_observation();
        assert_eq!(observation.young_words, 11);
        assert_eq!(
            observation.young_fragment_words,
            if free != Some(12) { 11 } else { 0 }
        );
        receiver
            .with_term_ref(&domain.lease, commit.exported_root, |term| {
                term.with_tuple_element(0, |reason| {
                    let first = reason.tuple_element_word(0).unwrap().unwrap();
                    let second = reason.tuple_element_word(1).unwrap().unwrap();
                    assert_ne!(first, second);
                    assert_eq!(reason.flat_copy_words(), Ok(9));
                })
                .unwrap();
            })
            .unwrap();
        receiver.close();
        assert_eq!(owner_projection_state(&sender), before);
    }
    let source_recipe = PreparedTermBuildPlan::build(1, |builder, roots| {
        let role = builder.existing(roots.get(0).unwrap())?;
        let big = builder.bigint((1_u128 << 80).into())?;
        let shared = builder.tuple(&[role, big])?;
        let result = builder.tuple(&[shared, shared])?;
        builder.select_result(result)
    })
    .unwrap();
    let original_values = semantic_graph(&source_recipe).values.as_ptr();
    let inputs = vec![owned.clone()];
    for (message, free, expected) in [
        (false, None, 15),
        (true, Some(34), 33),
        (true, Some(33), 33),
        (true, None, 33),
    ] {
        let (plan, roles) = if message {
            source_recipe
                .prepare_incoming_message_copy(&inputs)
                .unwrap()
        } else {
            (
                source_recipe
                    .try_duplicate_for_recoverable_preparation()
                    .unwrap(),
                inputs.clone(),
            )
        };
        assert_eq!(roles.len(), if message { 2 } else { 1 });
        let prepared = plan
            .prepare_same_vm_owned_term_term_build(
                roles,
                |_| -> Result<AtomIndex, core::convert::Infallible> { unreachable!() },
            )
            .unwrap();
        let prepared = if message {
            prepared
                .with_incoming_message_allocation(free.map(RegionSetIncomingMessageAllocation::new))
        } else {
            prepared
        };
        let mut receiver = RegionSetOwner::build_empty(&domain.lease).unwrap();
        let commit = receiver
            .install_prepared_same_vm_owned_term_term_build(
                &domain.lease,
                Box::new([]),
                prepared,
                base,
            )
            .unwrap();
        let observation = receiver.heap_word_observation();
        assert_eq!(observation.young_words, expected);
        assert_eq!(
            observation.young_fragment_words,
            if message && free != Some(34) { 33 } else { 0 }
        );
        receiver
            .with_term_ref(&domain.lease, commit.exported_root, |term| {
                let first = term.tuple_element_word(0).unwrap().unwrap();
                let second = term.tuple_element_word(1).unwrap().unwrap();
                assert_eq!(first == second, !message);
                assert_eq!(term.flat_copy_words(), Ok(33));
            })
            .unwrap();
        receiver.close();
        assert_eq!(
            semantic_graph(&source_recipe).values.as_ptr(),
            original_values
        );
        assert_eq!(owner_projection_state(&sender), before);
    }
    let overflowing = PreparedTermBuildPlan::build(1, |builder, roots| {
        let mut value = builder.existing(roots.get(0).unwrap())?;
        for _ in 0..64 {
            value = builder.tuple(&[value, value])?;
        }
        builder.select_result(value)
    })
    .unwrap();
    assert!(matches!(
        overflowing.prepare_incoming_message_copy(&inputs),
        Err(RegionSetTermBuildRejection::Capacity)
    ));
    assert_eq!(owner_projection_state(&sender), before);
    assert_eq!(
        semantic_graph(&source_recipe).values.as_ptr(),
        original_values
    );
    // The original builder rejects dead nodes, so no unused exponential DAG
    // can precede a tiny selected result in a sealed recipe.
    let dead = PreparedTermBuildPlan::build(0, |builder, _| {
        let small = builder.small(7)?;
        let _dead = builder.tuple(&[small, small])?;
        builder.select_result(small)
    });
    assert!(matches!(
        dead,
        Err(RegionSetTermBuildRejection::UnreachableNode)
    ));
    sender.close();
}

#[test]
fn ordinary_detach_transports_area_provenance_to_a_fresh_binding() {
    use crate::ResidentPersistentTermStoreVersion;
    use core::convert::Infallible;

    for persistent in [false, true] {
        let domain = Domain::new();
        let fragments = HamtFragmentDomain::new(&domain.vm);
        let literal = EtfTerm::Tuple(vec![EtfTerm::SmallInteger(17)]);
        let module = domain
            .lease
            .activate_module_literal_image(
                &[ModuleLiteralInput::etf(&literal)],
                module_literal_activation_identity(),
                |atom| Ok::<_, Infallible>(atom_registry::intern_atom(&atom)),
            )
            .unwrap();
        let mut original = RegionSetOwner::build_empty(&domain.lease).unwrap();
        let mut stored = None;
        let root = if persistent {
            let value = fragments
                .sealed_tuple(&[17])
                .0
                .into_owned_roots()
                .unwrap()
                .into_terms()
                .next()
                .unwrap();
            let version = publish_persistent_term_mutation(
                ResidentPersistentTermStoreVersion::new(domain.owner.fragment_publication_domain())
                    .put(OwnedTerm::portable_small(1).unwrap(), value)
                    .unwrap(),
            );
            let value = version
                .lookup(OwnedTerm::portable_small(1).unwrap())
                .unwrap()
                .unwrap();
            let prepared = OwnedTerm::prepare_same_vm_process_import_batch(
                vec![value],
                |_| -> Result<AtomIndex, Infallible> { unreachable!() },
            )
            .unwrap();
            let root = original
                .install_prepared_same_vm_owned_term_import_batch(
                    &domain.lease,
                    Box::new([]),
                    prepared,
                    RegionSetFragmentInstallVHeapBase::default(),
                )
                .unwrap()
                .exported_roots[0];
            stored = Some(version);
            root
        } else {
            original
                .install_prepared_same_vm_module_literal_batch(
                    &domain.lease,
                    Box::new([]),
                    prepare_module_literal_batch(&module, &[0], &domain.lease),
                    RegionSetFragmentInstallVHeapBase::default(),
                )
                .unwrap()
                .exported_roots[0]
        };
        let previous_area = {
            let source = LiveB5Source::open(&original).unwrap();
            match root.decode().unwrap() {
                DecodedExecutionWord::External(reference) => {
                    let (_, area) = source
                        .literal_area_binding(reference, RelocationWordLocation::Root(0))
                        .unwrap();
                    let coordinate = area
                        .resolve_external_root(reference)
                        .expect("the imported root resolves in its exact area binding");
                    assert!(area.contains_public_root(coordinate));
                    Some(area.clone())
                }
                DecodedExecutionWord::Direct(_) => None,
                _ => panic!("the selected literal root is direct or area-bound"),
            }
        };
        assert_eq!(
            previous_area.is_some(),
            persistent,
            "only the published persistent input is area-bound"
        );
        let detached = original
            .detach_fragment_root_batch_for_test(&domain.lease, &[root])
            .result
            .unwrap();
        assert_eq!(
            detached
                .report
                .literal_origin_metadata_requested_allocations,
            usize::from(previous_area.is_some()),
            "ordinary detach copies the admitted area root's exact provenance"
        );
        let value = detached
            .fragment
            .into_owned_roots()
            .unwrap()
            .into_terms()
            .next()
            .unwrap();
        let key = fragments
            .sealed_tuple(&[19])
            .0
            .into_owned_roots()
            .unwrap()
            .into_terms()
            .next()
            .unwrap();
        let binding = publish_persistent_term_mutation(
            ResidentPersistentTermStoreVersion::new(domain.owner.fragment_publication_domain())
                .put(key, value)
                .unwrap(),
        );
        let (_, value) = binding.snapshot().unwrap().pop().unwrap();
        let prepared = OwnedTerm::prepare_same_vm_process_import_batch(
            vec![value.clone(), value],
            |_| -> Result<AtomIndex, Infallible> { unreachable!() },
        )
        .unwrap();
        let mut imported = original
            .install_prepared_same_vm_owned_term_import_batch(
                &domain.lease,
                Box::new([root]),
                prepared,
                RegionSetFragmentInstallVHeapBase::default(),
            )
            .unwrap();
        drop(std::mem::take(&mut imported.literal_area_admissions));
        let retained = imported.rewritten_existing_roots.unwrap();
        assert_ne!(
            imported.exported_roots[0], retained[0],
            "the fresh persistent binding has a different root from the retained source"
        );
        assert_eq!(imported.exported_roots[0], imported.exported_roots[1]);
        let source = LiveB5Source::open(&original).unwrap();
        if let Some(previous_area) = previous_area.as_ref() {
            let DecodedExecutionWord::External(retained_reference) = retained[0].decode().unwrap()
            else {
                panic!("the retained persistent root keeps its original area coordinate")
            };
            let (_, retained_area) = source
                .literal_area_binding(retained_reference, RelocationWordLocation::Root(0))
                .unwrap();
            assert!(retained_area.same_source(previous_area));
            let coordinate = retained_area
                .resolve_external_root(retained_reference)
                .expect("the retained root keeps its exact area coordinate");
            assert!(retained_area.contains_public_root(coordinate));
        } else {
            assert!(matches!(
                retained[0].decode().unwrap(),
                DecodedExecutionWord::Direct(_)
            ));
        }
        let DecodedExecutionWord::External(reference) =
            imported.exported_roots[0].decode().unwrap()
        else {
            panic!("the newly published persistent value uses its literal area")
        };
        let (_, current_area) = source
            .literal_area_binding(reference, RelocationWordLocation::Root(0))
            .unwrap();
        let current_coordinate = current_area
            .resolve_external_root(reference)
            .expect("the imported root resolves in the current binding area");
        assert!(current_area.contains_public_root(current_coordinate));
        if let Some(previous_area) = previous_area.as_ref() {
            assert!(!current_area.same_source(previous_area));
        }
        original
            .with_owner_term_ref(imported.exported_roots[0], |value| {
                assert_eq!(
                    value
                        .with_tuple_element(0, |value| value.as_small())
                        .unwrap(),
                    Some(Some(17))
                );
            })
            .unwrap();
        drop((binding, stored));
        original.close();
    }
}

#[test]
fn copied_store_map_reuses_its_original_binary_shell() {
    imported_store_map_reuses_its_original_binary_shell(false, false, true);
}

#[test]
fn persistent_store_map_borrows_its_original_binary_shell() {
    imported_store_map_reuses_its_original_binary_shell(true, true, false);
}

#[test]
fn generic_store_map_reuses_its_original_binary_shell() {
    imported_store_map_reuses_its_original_binary_shell(false, false, false);
}

fn imported_store_map_reuses_its_original_binary_shell(
    persistent: bool,
    borrowed: bool,
    message: bool,
) {
    let domain = Domain::new();
    let fragments = HamtFragmentDomain::new(&domain.vm);
    let binary = fragments.leased_binary_root(
        BinaryStorage::ordinary(Arc::from(vec![7; 1024])),
        ObjectKind::Binary,
        8192,
        0,
    );
    let mut pairs = vec![(persistent_small(0), binary)];
    pairs.extend((1..40).map(|value| (persistent_small(value), persistent_small(value))));
    let store =
        Arc::new(PersistentMapStore::from_hamt_pairs_last_wins(domain.vm.clone(), pairs).unwrap());
    let edge = PersistentNestedStoreEdge::from_shared(store);
    let (fragment, _) = seal_nested_store_owned_fragment(&domain.lease, &edge).unwrap();
    let roles = fragment.into_owned_roots().unwrap().into_terms().collect();
    let (version, roles) = if persistent {
        let mut roles: Vec<OwnedTerm> = roles;
        let version = publish_persistent_term_mutation(
            crate::ResidentPersistentTermStoreVersion::new(
                domain.owner.fragment_publication_domain(),
            )
            .put(
                OwnedTerm::portable_small(777).unwrap(),
                roles.pop().unwrap(),
            )
            .unwrap(),
        );
        assert!(roles.is_empty());
        let value = version
            .lookup(OwnedTerm::portable_small(777).unwrap())
            .unwrap()
            .unwrap();
        (Some(version), vec![value])
    } else {
        (None, roles)
    };
    let prepared = OwnedTerm::prepare_same_vm_process_import_batch(
        roles,
        |_| -> Result<AtomIndex, core::convert::Infallible> { unreachable!() },
    )
    .unwrap();
    let prepared = if !message {
        prepared
    } else {
        prepared
            .with_incoming_message_allocation(Some(RegionSetIncomingMessageAllocation::new(10_000)))
    };
    let mut owner = RegionSetOwner::build_empty(&domain.lease).unwrap();
    let commit = owner
        .install_prepared_same_vm_owned_term_import_batch(
            &domain.lease,
            Box::new([]),
            prepared,
            RegionSetFragmentInstallVHeapBase::default(),
        )
        .unwrap();
    let mut roots = vec![commit.exported_roots[0], ExecutionWord::small(0).unwrap()];
    let original_binary_root = owner
        .with_owner_term_ref(roots[0], |map| {
            let mut original = None;
            assert_eq!(
                map.visit_map_entries(|key, value| {
                    if key.as_small() == Some(0) {
                        original = Some(value.word);
                    }
                    true
                })
                .unwrap(),
                Some(40)
            );
            original.expect("the map keeps the original binary value role")
        })
        .unwrap();
    if borrowed {
        assert_eq!(commit.report.imported_allocation_words, 0);
        assert_eq!(commit.report.imported_young_binary_words, 0);
    }
    for kind in [
        RegionSetCollectionKind::Full,
        RegionSetCollectionKind::Minor,
    ] {
        owner
            .compact_stopped_roots(&domain.lease, kind, &mut roots)
            .unwrap();
    }
    if let Some(version) = version.as_ref() {
        let value = version
            .lookup(OwnedTerm::portable_small(777).unwrap())
            .unwrap()
            .unwrap();
        let prepared = OwnedTerm::prepare_same_vm_process_import_batch(
            vec![value],
            |_| -> Result<AtomIndex, core::convert::Infallible> { unreachable!() },
        )
        .unwrap();
        let commit = owner
            .install_prepared_same_vm_owned_term_import_batch(
                &domain.lease,
                roots.into_boxed_slice(),
                prepared,
                RegionSetFragmentInstallVHeapBase::default(),
            )
            .unwrap();
        roots = commit.rewritten_existing_roots.unwrap().into_vec();
        if borrowed {
            assert_eq!(commit.exported_roots[0], roots[0]);
            assert_eq!(commit.report.imported_allocation_words, 0);
            assert_eq!(commit.report.imported_young_binary_words, 0);
        } else {
            assert_ne!(commit.exported_roots[0], roots[0]);
            assert_eq!(commit.report.imported_young_binary_words, 128);
            roots.push(commit.exported_roots[0]);
            let (_, release) = version
                .erase(OwnedTerm::portable_small(777).unwrap())
                .unwrap()
                .into_parts();
            let release = release.unwrap();
            assert!(!release.requires_literal_collection());
            assert_eq!(release.original_area_words(), Ok(None));
            release.retire();
            assert_eq!(
                owner.contains_retired_persistent_literal_references(
                    &domain.lease,
                    &roots,
                    &release
                ),
                Ok(false)
            );
        }
    }
    let qualification = domain
        .lease
        .activate_module_literal_image(
            &[ModuleLiteralInput::etf(&EtfTerm::Nil)],
            module_literal_activation_identity(),
            |atom| Ok::<_, core::convert::Infallible>(atom_registry::intern_atom(&atom)),
        )
        .unwrap();
    let capability = qualification.lexical_semantic_capability();
    for generation in [71, 72] {
        let mut workspace = PreparedMapUpdateCandidateSemanticWorkspace::new();
        let mut found = false;
        for _ in 0..4096 {
            use PreparedMapUpdateCandidateSemanticProgress as Progress;
            let progress = owner
                .start_or_resume_map_update_semantic_pair(
                    &domain.lease,
                    generation,
                    &mut workspace,
                    PreparedMapUpdateResidentRootSet::new(&roots, &[]),
                    &capability,
                    PreparedLexicalSemanticPurpose::GetMapElements,
                    PreparedLexicalSemanticOperandRef::Resident(roots[0]),
                    Some(0),
                    None,
                    PreparedLexicalSemanticOperandRef::Resident(roots[1]),
                    Some(1),
                    None,
                    64,
                )
                .unwrap();
            if let Some(prefix) = workspace.routed_lookup_retained_root_prefix() {
                roots.truncate(prefix);
            }
            match progress {
                Progress::Pending { .. } => {}
                Progress::NeedPairCapacity { .. } => {
                    workspace.try_reserve_pending_pair_capacity().unwrap()
                }
                Progress::NeedHashCapacity { .. } => {
                    workspace.try_reserve_pending_hash_capacity().unwrap()
                }
                Progress::NeedResidentIdentityCapacity { .. } => workspace
                    .try_reserve_pending_resident_identity_capacity()
                    .unwrap(),
                Progress::NeedMapScheduleCapacity { .. } => workspace
                    .try_reserve_pending_map_schedule_capacity()
                    .unwrap(),
                Progress::NeedResidentSemanticRoot { need, .. } => {
                    let mut child = ExecutionWord::nil();
                    owner
                        .fulfill_lexical_map_update_resident_semantic_root(
                            &domain.lease,
                            &capability,
                            roots[need.source_role()],
                            generation,
                            need.source_role(),
                            &need,
                            &mut child,
                        )
                        .unwrap();
                    let role = roots.len();
                    roots.push(child);
                    workspace.bind_resident_semantic_root(&need, role).unwrap();
                }
                Progress::RetireDuplicateResidentRoot { duplicate_role, .. } => {
                    assert_eq!(duplicate_role + 1, roots.len());
                    roots.pop();
                }
                Progress::ReadyRoutedMembership { found: matched, .. } => {
                    found = matched;
                    break;
                }
                Progress::ReadyMembership { selected, .. } => {
                    found = selected.is_some();
                    break;
                }
                other => panic!("the original map lookup returned {other:?}"),
            }
        }
        assert!(found, "the original binary entry remains present");
        let selected = owner
            .finish_map_update_get_map_elements_selection(
                &domain.lease,
                generation,
                &mut workspace,
                PreparedMapUpdateResidentRootSet::new(&roots, &[]),
                &capability,
                PreparedLexicalSemanticOperandRef::Resident(roots[0]),
                Some(0),
                None,
            )
            .unwrap();
        let selected = match owner
            .try_install_resident_get_map_elements_selection(&domain.lease, selected)
            .unwrap_or_else(|_| panic!("the original selected map value remains qualified"))
        {
            Ok(words) => words[0],
            Err(selected) => {
                let totals = owner.scan_binary_vheap(&roots).unwrap();
                let commit = owner
                    .install_get_map_elements_selection(
                        &domain.lease,
                        roots.len(),
                        roots.iter().copied(),
                        selected,
                        |atom| {
                            Ok::<_, core::convert::Infallible>(atom_registry::intern_atom(&atom))
                        },
                        RegionSetFragmentInstallVHeapBase {
                            young_binary_words: totals.young_words,
                            old_binary_words: totals.old_words,
                        },
                    )
                    .unwrap();
                if let Some(rewritten) = commit.rewritten_existing_roots {
                    roots.copy_from_slice(&rewritten);
                }
                commit.exported_roots[0]
            }
        };
        if borrowed {
            assert_eq!(
                selected, original_binary_root,
                "the borrowed field keeps its exact original area coordinate"
            );
        }
        let selected_bytes = owner
            .with_owner_term_ref(selected, |binary| {
                assert_eq!(binary.bitstring_bit_len().unwrap(), Some(8192));
                let mut bytes = [0; 1024];
                assert!(binary.copy_binary_window(0, &mut bytes).unwrap());
                bytes.to_vec()
            })
            .unwrap();
        assert_eq!(selected_bytes, vec![7; 1024]);
        roots.push(selected);
    }
    assert_eq!(roots[roots.len() - 2], roots[roots.len() - 1]);
    assert_eq!(
        owner.scan_binary_vheap(&roots).unwrap(),
        if borrowed {
            B5BinaryVHeapScan::default()
        } else if persistent {
            B5BinaryVHeapScan {
                young_words: 128,
                old_words: 128,
                young_leases: 1,
                old_leases: 1,
            }
        } else {
            B5BinaryVHeapScan {
                young_words: 0,
                old_words: 128,
                young_leases: 0,
                old_leases: 1,
            }
        }
    );
    owner.close();
}

#[test]
fn incoming_float_message_copies_numeric_edges_and_strict_fit() {
    let domain = Domain::new();
    let base = RegionSetFragmentInstallVHeapBase::default();
    for value in [-0.0_f64, 13.25] {
        let recipe = PreparedTermBuildPlan::build(0, |builder, _| {
            let number = builder.float(value)?;
            let pair = builder.tuple(&[number, number])?;
            builder.select_result(pair)
        })
        .unwrap();
        let mut sender = RegionSetOwner::build_empty(&domain.lease).unwrap();
        let root = sender
            .install_prepared_term_build(
                &domain.lease,
                Box::new([]),
                base,
                recipe
                    .try_duplicate_for_recoverable_preparation()
                    .unwrap()
                    .prepare_same_vm_process_term_build_with_transient_pins(
                        |_| -> Result<AtomIndex, core::convert::Infallible> { unreachable!() },
                        0,
                        0,
                    )
                    .unwrap(),
            )
            .unwrap()
            .exported_root;
        assert_eq!(sender.heap_word_observation().young_words, 5);
        let detached = sender
            .detach_fragment_root_batch_for_test(&domain.lease, &[root])
            .result
            .unwrap();
        let owned = detached
            .fragment
            .into_owned_roots()
            .unwrap()
            .into_terms()
            .next()
            .unwrap();
        let before = owner_projection_state(&sender);
        for (message, free, words, fragments) in [
            (false, None, 5, 0),
            (true, Some(8), 7, 0),
            (true, Some(7), 7, 7),
            (true, None, 7, 7),
        ] {
            let mut receiver = RegionSetOwner::build_empty(&domain.lease).unwrap();
            let prepared = OwnedTerm::prepare_same_vm_process_import_batch(
                vec![owned.clone()],
                |_| -> Result<AtomIndex, core::convert::Infallible> { unreachable!() },
            )
            .unwrap();
            let prepared = if message {
                prepared.with_incoming_message_allocation(
                    free.map(RegionSetIncomingMessageAllocation::new),
                )
            } else {
                prepared
            };
            let commit = receiver
                .install_prepared_same_vm_owned_term_import_batch(
                    &domain.lease,
                    Box::new([]),
                    prepared,
                    base,
                )
                .unwrap();
            let observation = receiver.heap_word_observation();
            assert_eq!(
                (observation.young_words, observation.young_fragment_words),
                (words, fragments)
            );
            assert_eq!(
                receiver.generation_word_lens().0,
                if message { 7 } else { 5 },
                "no physical filler words"
            );
            let (first, second) = receiver
                .with_term_ref(&domain.lease, commit.exported_roots[0], |term| {
                    assert_eq!(term.flat_copy_words(), Ok(7));
                    (
                        term.tuple_element_word(0).unwrap().unwrap(),
                        term.tuple_element_word(1).unwrap().unwrap(),
                    )
                })
                .unwrap();
            assert_eq!(first == second, !message);
            for number in [first, second] {
                receiver
                    .with_term_ref(&domain.lease, number, |term| {
                        assert_eq!(
                            term.exact_f64().unwrap().unwrap().to_bits(),
                            value.to_bits()
                        );
                    })
                    .unwrap();
            }
            receiver.close();
            assert_eq!(owner_projection_state(&sender), before);
        }
        // Generated numeric nodes use the same original recipe copier and
        // canonical writer, independently of imported-role duplication.
        let (expanded, roles) = recipe.prepare_incoming_message_copy(&[]).unwrap();
        assert!(roles.is_empty());
        let prepared = expanded
            .prepare_same_vm_process_term_build_with_transient_pins(
                |_| -> Result<AtomIndex, core::convert::Infallible> { unreachable!() },
                0,
                0,
            )
            .unwrap()
            .with_incoming_message_allocation(Some(RegionSetIncomingMessageAllocation::new(7)));
        let mut receiver = RegionSetOwner::build_empty(&domain.lease).unwrap();
        let commit = receiver
            .install_prepared_term_build(&domain.lease, Box::new([]), base, prepared)
            .unwrap();
        let words = receiver.heap_word_observation();
        assert_eq!((words.young_words, words.young_fragment_words), (7, 7));
        receiver
            .with_term_ref(&domain.lease, commit.exported_root, |term| {
                assert_ne!(
                    term.tuple_element_word(0).unwrap(),
                    term.tuple_element_word(1).unwrap()
                );
            })
            .unwrap();
        receiver.close();
        assert_eq!(owner_projection_state(&sender), before);
        sender.close();
    }
}

#[test]
fn incoming_identity_message_copies_shells_and_strict_fit() {
    let domain = Domain::new();
    let node = Atom::known("message-copy@identity.test");
    let identities = [
        LocalIdentityMaterialization::Pid(domain.vm.mint_pid(17, 3).unwrap()),
        LocalIdentityMaterialization::Port(domain.vm.mint_port(19).unwrap()),
        LocalIdentityMaterialization::Ref(domain.vm.mint_ref_words(&[23, 29, 31]).unwrap()),
        LocalIdentityMaterialization::Ref(
            domain.vm.mint_pid_ref([17, 1 << 16, 0, 0x43, 0]).unwrap(),
        ),
        LocalIdentityMaterialization::Pid(Pid::external(erly_symbols::Pid::new(
            node.clone(),
            37,
            3,
            41,
        ))),
        LocalIdentityMaterialization::Port(Port::external(erly_symbols::Port::new(
            node.clone(),
            43,
            41,
        ))),
        LocalIdentityMaterialization::Ref(Ref::external(
            erly_symbols::Ref::new(node, 41, &[47, 53, 59]).unwrap(),
        )),
    ];
    let base = RegionSetFragmentInstallVHeapBase::default();
    for identity in identities {
        let immediate_pid =
            matches!(&identity, LocalIdentityMaterialization::Pid(pid) if pid.is_internal());
        let direct_leaf_words = match &identity {
            LocalIdentityMaterialization::Ref(value) if value.is_internal() => {
                if value.ids().len() > 3 { 4 } else { 3 }
            }
            _ => 0,
        };
        let leaf_words = match &identity {
            LocalIdentityMaterialization::Pid(value) => value.beam_heap_words(),
            LocalIdentityMaterialization::Port(value) => value.beam_heap_words(),
            LocalIdentityMaterialization::Ref(value) => value.beam_heap_words(),
        } as usize;
        let recipe = PreparedTermBuildPlan::build(0, |builder, _| {
            let value = match &identity {
                LocalIdentityMaterialization::Pid(value) => builder.pid(value.clone())?,
                LocalIdentityMaterialization::Port(value) => builder.port(value.clone())?,
                LocalIdentityMaterialization::Ref(value) => builder.reference(value.clone())?,
            };
            let pair = builder.tuple(&[value, value])?;
            builder.select_result(pair)
        })
        .unwrap();
        let mut sender = RegionSetOwner::build_empty(&domain.lease).unwrap();
        let root = sender
            .install_prepared_term_build(
                &domain.lease,
                Box::new([]),
                base,
                recipe
                    .try_duplicate_for_recoverable_preparation()
                    .unwrap()
                    .prepare_same_vm_process_term_build_with_transient_pins(
                        |_| -> Result<AtomIndex, core::convert::Infallible> { unreachable!() },
                        0,
                        0,
                    )
                    .unwrap(),
            )
            .unwrap()
            .exported_root;
        assert_eq!(sender.heap_word_observation().young_words, 3 + leaf_words);
        let detached = sender
            .detach_fragment_root_batch_for_test(&domain.lease, &[root])
            .result
            .unwrap();
        let owned = detached
            .fragment
            .into_owned_roots()
            .unwrap()
            .into_terms()
            .next()
            .unwrap();
        let before = owner_projection_state(&sender);
        let copied = 3 + 2 * leaf_words;
        for (message, free, words, fragments) in [
            (false, None, 3 + leaf_words, 0),
            (true, Some(copied + 1), copied, 0),
            (true, Some(copied), copied, copied),
            (true, None, copied, copied),
        ] {
            let mut receiver = RegionSetOwner::build_empty(&domain.lease).unwrap();
            let prepared = OwnedTerm::prepare_same_vm_process_import_batch(
                vec![owned.clone()],
                |_| -> Result<AtomIndex, core::convert::Infallible> { unreachable!() },
            )
            .unwrap();
            let prepared = if message {
                prepared.with_incoming_message_allocation(
                    free.map(RegionSetIncomingMessageAllocation::new),
                )
            } else {
                prepared
            };
            let commit = receiver
                .install_prepared_same_vm_owned_term_import_batch(
                    &domain.lease,
                    Box::new([]),
                    prepared,
                    base,
                )
                .unwrap();
            let observation = receiver.heap_word_observation();
            assert_eq!(
                (observation.young_words, observation.young_fragment_words),
                (words, fragments)
            );
            assert_eq!(
                receiver.generation_word_lens().0,
                3 + direct_leaf_words * if message { 2 } else { 1 },
                "only actual direct objects occupy physical words"
            );
            let (first, second) = receiver
                .with_term_ref(&domain.lease, commit.exported_roots[0], |term| {
                    assert_eq!(term.flat_copy_words(), Ok(copied as u64));
                    let first = term.tuple_element_word(0).unwrap().unwrap();
                    let second = term.tuple_element_word(1).unwrap().unwrap();
                    // Local PIDs have one immediate value even across copied occurrences.
                    assert_eq!(first == second, !message || immediate_pid);
                    (first, second)
                })
                .unwrap();
            receiver
                .with_owner_term_ref_pair(first, second, |left, right| {
                    assert_eq!(
                        left.same_tagged_word(&right).unwrap(),
                        !message || leaf_words == 0
                    );
                })
                .unwrap();
            receiver.close();
            assert_eq!(owner_projection_state(&sender), before);
        }
        let (expanded, roles) = recipe.prepare_incoming_message_copy(&[]).unwrap();
        assert!(roles.is_empty());
        let mut receiver = RegionSetOwner::build_empty(&domain.lease).unwrap();
        let prepared = expanded
            .prepare_same_vm_process_term_build_with_transient_pins(
                |_| -> Result<AtomIndex, core::convert::Infallible> { unreachable!() },
                0,
                0,
            )
            .unwrap()
            .with_incoming_message_allocation(Some(RegionSetIncomingMessageAllocation::new(
                copied,
            )));
        receiver
            .install_prepared_term_build(&domain.lease, Box::new([]), base, prepared)
            .unwrap();
        let words = receiver.heap_word_observation();
        assert_eq!(
            (words.young_words, words.young_fragment_words),
            (copied, copied)
        );
        receiver.close();
        sender.close();
    }
}

#[test]
fn generic_store_map_fields_share_original_external_roots_in_both_orders() {
    for external_first in [false, true] {
        let domain = Domain::new();
        // The copy-only Fragment source contains two equal binaries at
        // distinct loci. Repeated field roles name only the first locus
        // through the qualified shared-cohort constructor.
        let image = domain
            .lease
            .activate_module_literal_image(
                &[ModuleLiteralInput::etf(&EtfTerm::Map(
                    (0_u8..40)
                        .map(|key| {
                            (
                                EtfTerm::SmallInteger(key),
                                if key < 2 {
                                    EtfTerm::Binary(vec![7; 1024])
                                } else {
                                    EtfTerm::SmallInteger(key)
                                },
                            )
                        })
                        .collect(),
                ))],
                module_literal_activation_identity(),
                |atom| Ok::<_, core::convert::Infallible>(atom_registry::intern_atom(&atom)),
            )
            .unwrap();
        let (_, shared) = prepare_module_literal_batch(&image, &[0], &domain.lease)
            .into_module_literal_batch_parts();
        let source = shared
            .into_vec()
            .pop()
            .unwrap()
            .into_nonmoving_copy_source();
        let map_root = source.resolve_root(0).unwrap();
        let projection = source
            .storage()
            .structural_map_projection(map_root)
            .unwrap();
        let mut cursor = projection.cursor().unwrap();
        let mut binary_roots = [None, None];
        for _ in 0..40 {
            let (key, value) = cursor
                .next_pair(source.storage())
                .unwrap()
                .expect("the 40-pair module map has another semantic entry");
            let DecodedFragmentStorageWord::Small(key) = key.decode().unwrap() else {
                panic!("the selected map keys are small integers")
            };
            if key < 2 {
                let DecodedFragmentStorageWord::Local(reference) = value.decode().unwrap() else {
                    panic!("the selected binary value retains its original locus")
                };
                binary_roots[key as usize] =
                    Some(source.storage().resolve_reference(reference).unwrap());
            }
        }
        let root = binary_roots[0].expect("key zero selects the first binary locus");
        let distinct = binary_roots[1].expect("key one selects the distinct equal-bytes locus");
        assert_ne!(root, distinct);
        let field = |root| {
            crate::execution_word::persistent_map_store::module_literal_fragment_persistent_root(
                &source, root,
            )
            .unwrap()
        };
        let binary = field(root);
        let mut pairs = vec![
            (persistent_small(0), field(root)),
            (persistent_small(1), field(root)),
            (persistent_small(2), field(distinct)),
        ];
        pairs.extend((3..40).map(|value| (persistent_small(value), persistent_small(value))));
        let store = crate::execution_word::persistent_map_store::build_module_literal_hamt_store(
            &source, pairs,
        )
        .unwrap();
        let edge = PersistentNestedStoreEdge::from_shared(store);
        let (fragment, _) = seal_nested_store_owned_fragment(&domain.lease, &edge).unwrap();
        let map = fragment
            .into_owned_roots()
            .unwrap()
            .into_terms()
            .next()
            .unwrap();
        let PersistentMapPairRoot::Fragment(external) = binary.into_map_pair_root() else {
            panic!("the leased fixture retains one original Fragment root");
        };
        let external = OwnedTerm::from_persistent_map_pair_fragment(external);
        let inputs = if external_first {
            vec![external, map]
        } else {
            vec![map, external]
        };
        let prepared = OwnedTerm::prepare_same_vm_process_import_batch(
            inputs,
            |_| -> Result<AtomIndex, core::convert::Infallible> { unreachable!() },
        )
        .unwrap();
        let mut owner = RegionSetOwner::build_empty(&domain.lease).unwrap();
        let installed = owner
            .install_prepared_same_vm_owned_term_import_batch(
                &domain.lease,
                Box::new([]),
                prepared,
                RegionSetFragmentInstallVHeapBase::default(),
            )
            .unwrap();
        assert_eq!(
            installed.exported_roots.len(),
            2,
            "map fields are discovery roots, never caller outputs"
        );
        let mut roots = installed.exported_roots.into_vec();
        let map_index = usize::from(external_first);
        let external_index = 1 - map_index;
        for kind in [
            None,
            Some(RegionSetCollectionKind::Minor),
            Some(RegionSetCollectionKind::Full),
        ] {
            if let Some(kind) = kind {
                owner
                    .compact_stopped_roots(&domain.lease, kind, &mut roots)
                    .unwrap();
            }
            let mut seen = 0;
            let count = owner
                .with_owner_term_ref(roots[map_index], |map| {
                    map.visit_map_entries(|key, value| {
                        match key.as_small() {
                            Some(0 | 1) => {
                                assert_eq!(
                                    value.word, roots[external_index],
                                    "the original shared locus owns one binary shell"
                                );
                                seen += 1;
                            }
                            Some(2) => {
                                assert_ne!(
                                    value.word, roots[external_index],
                                    "equal payload bytes do not merge distinct original loci"
                                );
                                assert_eq!(value.as_binary_bytes().unwrap(), Some(vec![7; 1024]));
                                seen += 1;
                            }
                            _ => {}
                        }
                        true
                    })
                })
                .unwrap()
                .unwrap();
            assert_eq!(count, Some(40));
            assert_eq!(seen, 3);
            let binaries = owner.scan_binary_vheap(&roots).unwrap();
            // The repeated map fields share one copied shell, while the
            // distinct equal-bytes locus retains its own copied shell.
            assert_eq!(
                (
                    binaries.young_words + binaries.old_words,
                    binaries.young_leases + binaries.old_leases
                ),
                (256, 2)
            );
        }
        owner.close();
    }
}

#[test]
fn etf_raw_direct_hamt_walk_matches_canonical_reverse_route() {
    let domain = Domain::new();
    let hashes = persistent_store(&domain);
    for width in [33_i64, 64] {
        let pairs = (0..width).map(|key| (key, key + 1000)).collect::<Vec<_>>();
        let mut expected = pairs
            .iter()
            .map(|(key, _)| {
                let hash = hashes
                    .map_update_hash_for_test(&persistent_small(*key))
                    .unwrap();
                (
                    crate::otp_hamt::selected_map_iteration_route_order(hash),
                    *key,
                )
            })
            .collect::<Vec<_>>();
        expected.sort_unstable_by(|left, right| right.cmp(left));
        let expected = expected.into_iter().map(|(_, key)| key).collect::<Vec<_>>();
        let mut owner = RegionSetOwner::build_empty(&domain.lease).unwrap();
        let mut roots = Vec::new();
        let index = super::map_semantic::append_canonical_direct_map(
            &mut owner, &domain, &mut roots, &pairs,
        );
        let root = roots[index];
        let mut cursor = RegionSetEtfEncodeMapCursor::default();
        let mut actual = Vec::new();
        loop {
            let next = owner.with_owner_term_read_loan(|reader| {
                let source = reader.etf_encode_source(root).unwrap();
                reader
                    .etf_encode_map_next(&source, &mut cursor)
                    .unwrap()
                    .map(|(key, _)| reader.etf_encode_small(&key).unwrap().unwrap())
            });
            let Some(key) = next else {
                break;
            };
            actual.push(key);
        }
        assert_eq!(actual, expected);
        assert_ne!(actual, (0..width).collect::<Vec<_>>());
        owner.close();
    }
}

#[test]
fn etf_raw_imported_fragment_map_uses_canonical_route_order() {
    let domain = Domain::new();
    let fragments = HamtFragmentDomain::new(&domain.vm);
    let pairs = (0..64)
        .rev()
        .map(|key| (key, key + 1000))
        .collect::<Vec<_>>();
    let hashes = persistent_store(&domain);
    let mut expected = pairs
        .iter()
        .map(|(key, _)| {
            let hash = hashes
                .map_update_hash_for_test(&persistent_small(*key))
                .unwrap();
            (
                crate::otp_hamt::selected_map_iteration_route_order(hash),
                *key,
            )
        })
        .collect::<Vec<_>>();
    expected.sort_unstable_by(|left, right| right.cmp(left));
    let expected = expected.into_iter().map(|(_, key)| key).collect::<Vec<_>>();
    let shared = fragments.sealed_hamt_map(&pairs).0.into_shared().unwrap();
    let fragment = PersistentRoot::from_fragment_group(shared.publish_roots().unwrap(), 0).unwrap();
    drop(shared);
    let store = Arc::new(
        PersistentMapStore::from_hamt_pairs_last_wins(
            domain.vm.clone(),
            vec![(persistent_small(0), fragment)],
        )
        .unwrap(),
    );
    let edge = PersistentNestedStoreEdge::from_shared(store);
    let (outer_fragment, _) = seal_nested_store_owned_fragment(&domain.lease, &edge).unwrap();
    let terms = outer_fragment
        .into_owned_roots()
        .unwrap()
        .into_terms()
        .collect();
    let prepared = OwnedTerm::prepare_same_vm_process_import_batch(
        terms,
        |_| -> Result<AtomIndex, core::convert::Infallible> { unreachable!() },
    )
    .unwrap();
    let mut owner = RegionSetOwner::build_empty(&domain.lease).unwrap();
    let imported = owner
        .install_prepared_same_vm_owned_term_import_batch(
            &domain.lease,
            Box::new([]),
            prepared,
            RegionSetFragmentInstallVHeapBase::default(),
        )
        .unwrap();
    owner.with_owner_term_read_loan(|reader| {
        let outer = reader
            .etf_encode_source(imported.exported_roots[0])
            .unwrap();
        let (_, nested) = reader
            .etf_encode_map_next(&outer, &mut RegionSetEtfEncodeMapCursor::default())
            .unwrap()
            .unwrap();
        let mut cursor = RegionSetEtfEncodeMapCursor::default();
        let mut actual = Vec::new();
        while let Some((key, _)) = reader.etf_encode_map_next(&nested, &mut cursor).unwrap() {
            actual.push(reader.etf_encode_small(&key).unwrap().unwrap());
        }
        assert_eq!(actual, expected);
        assert_ne!(
            actual,
            pairs.iter().map(|(key, _)| *key).collect::<Vec<_>>()
        );
    });
    owner.close();
}

#[test]
fn ordinary_flat_map_import_preserves_direct_node_format() {
    let domain = Domain::new();
    let fragments = HamtFragmentDomain::new(&domain.vm);
    let pairs = (0..40_i64)
        .rev()
        .map(|key| (key, key * 10))
        .collect::<Vec<_>>();
    let proof = execution_word_proof();
    let segment = SegmentId::new(1).unwrap();
    let root_offset = pairs.len() + 1;
    let mut words = vec![
        proof
            .fragment_header(ObjectKind::Tuple, u64::try_from(pairs.len()).unwrap())
            .unwrap(),
    ];
    words.extend(
        pairs
            .iter()
            .map(|(key, _)| proof.fragment_small(*key).unwrap()),
    );
    words.extend([
        proof
            .fragment_header(ObjectKind::FlatMap, u64::try_from(pairs.len() + 2).unwrap())
            .unwrap(),
        FragmentStorageWord::from_region_set_scalar(u64::try_from(pairs.len()).unwrap()),
        proof.fragment_local(
            FragmentReferenceKind::Boxed,
            segment,
            WordOffset::new(0).unwrap(),
        ),
    ]);
    for (key, value) in &pairs {
        words.push(if *key == 17 {
            proof.fragment_empty_tuple()
        } else {
            proof.fragment_small(*value).unwrap()
        });
    }
    let structural = proof.structural_fragment_segment(
        segment,
        WordCount::new(u64::try_from(words.len()).unwrap()).unwrap(),
        words,
        vec![
            proof.fragment_object_start(WordOffset::new(0).unwrap(), FragmentObjectShape::Tuple),
            proof.fragment_object_start(
                WordOffset::new(u64::try_from(root_offset).unwrap()).unwrap(),
                FragmentObjectShape::FlatMap,
            ),
        ],
    );
    let root = proof.fragment_root_location(
        FragmentRootShape::Boxed,
        segment,
        WordOffset::new(u64::try_from(root_offset).unwrap()).unwrap(),
    );
    let mut candidate = proof.fragment_storage_seal_candidate(vec![structural], vec![root]);
    let drop_probe = Arc::new(());
    let probe = Arc::downgrade(&drop_probe);
    candidate.install_drop_probe(drop_probe);
    let (storage, _) = candidate.seal().unwrap().into_parts();
    let fragment = fragments
        .fragment_domain
        .begin_local(
            storage,
            fragments.fragment_domain.empty_local_manifest().unwrap(),
        )
        .unwrap()
        .seal()
        .unwrap();
    let original = fragment
        .into_owned_roots()
        .unwrap()
        .into_terms()
        .next()
        .unwrap();
    let prepared = OwnedTerm::prepare_same_vm_process_import_batch(
        vec![original.clone(), original],
        |_| -> Result<AtomIndex, core::convert::Infallible> { unreachable!("small map fields") },
    )
    .unwrap();
    let mut owner = RegionSetOwner::build_empty(&domain.lease).unwrap();
    let installed = owner
        .install_prepared_same_vm_owned_term_import_batch(
            &domain.lease,
            Box::new([]),
            prepared,
            RegionSetFragmentInstallVHeapBase::default(),
        )
        .unwrap();
    assert!(probe.upgrade().is_none());
    assert_eq!(installed.exported_roots[0], installed.exported_roots[1]);
    let root = installed.exported_roots[0];
    owner
        .with_owner_term_ref(root, |term| {
            let mut saw_empty = false;
            assert_eq!(
                term.visit_map_entries(|key, value| {
                    if key.as_small() == Some(17) {
                        assert_eq!(value.word, ExecutionWord::empty_tuple());
                        saw_empty = true;
                    } else {
                        assert_eq!(value.as_small(), key.as_small().map(|key| key * 10));
                    }
                    true
                })
                .unwrap(),
                Some(40)
            );
            assert!(saw_empty);
        })
        .unwrap();
    let collected = owner
        .collect_stopped(installed.exported_roots)
        .unwrap_or_else(|_| panic!("copied map collects"));
    assert_eq!(collected.roots[0], collected.roots[1]);
    collected
        .owner
        .with_owner_term_ref(collected.roots[0], |term| {
            let mut saw_empty = false;
            assert_eq!(
                term.visit_map_entries(|key, value| {
                    if key.as_small() == Some(17) {
                        assert_eq!(value.word, ExecutionWord::empty_tuple());
                        saw_empty = true;
                    } else {
                        assert_eq!(value.as_small(), key.as_small().map(|key| key * 10));
                    }
                    true
                })
                .unwrap(),
                Some(40)
            );
            assert!(saw_empty);
        })
        .unwrap();
}

#[test]
fn copied_persistent_map_key_snapshot_import_preserves_threshold_and_owners() {
    for count in [32_i64, 33] {
        let domain = Domain::new();
        let fragments = HamtFragmentDomain::new(&domain.vm);
        let pairs = (0..count).map(|key| (key, key * 10)).collect::<Vec<_>>();
        let (fragment, probe) = fragments.sealed_flat_map(&pairs);
        let original = fragment
            .into_owned_roots()
            .unwrap()
            .into_terms()
            .next()
            .unwrap();
        let first = publish_persistent_term_mutation(
            crate::ResidentPersistentTermStoreVersion::new(
                domain.owner.fragment_publication_domain(),
            )
            .put(OwnedTerm::portable_small(1).unwrap(), original)
            .unwrap(),
        );
        let inherited = first
            .lookup(OwnedTerm::portable_small(1).unwrap())
            .unwrap()
            .unwrap();
        let second = publish_persistent_term_mutation(
            crate::ResidentPersistentTermStoreVersion::new(
                domain.owner.fragment_publication_domain(),
            )
            .put(inherited, OwnedTerm::portable_small(7).unwrap())
            .unwrap(),
        );
        let (_, release) = first
            .erase(OwnedTerm::portable_small(1).unwrap())
            .unwrap()
            .into_parts();
        let release = release.unwrap();
        let expected_store = PersistentMapStore::from_hamt_pairs_last_wins(
            domain.vm.clone(),
            pairs
                .iter()
                .map(|(key, value)| (persistent_small(*key), persistent_small(*value)))
                .collect(),
        )
        .unwrap();
        let expected_words = expected_store
            .flat_copy_hamt_words(std::iter::empty())
            .unwrap();
        release.retire();
        drop((release, first));
        assert!(
            probe.upgrade().is_none(),
            "new key cannot retain the old binding"
        );
        let equal = fragments
            .sealed_flat_map(&pairs)
            .0
            .into_owned_roots()
            .unwrap()
            .into_terms()
            .next()
            .unwrap();
        assert_eq!(
            second
                .lookup(equal)
                .unwrap_or_else(|failure| panic!("threshold {count}: {failure:?}"))
                .unwrap()
                .as_portable_small(),
            Some(7)
        );
        let mut snapshot = second.clone().begin_snapshot();
        let crate::ResidentPersistentTermSnapshotStep::Pair {
            key,
            value,
            has_more: false,
        } = snapshot.next().unwrap()
        else {
            panic!("one actual stored key")
        };
        assert_eq!(value.as_portable_small(), Some(7));
        let prepared = OwnedTerm::prepare_same_vm_process_import_batch(
            vec![key],
            |_| -> Result<AtomIndex, core::convert::Infallible> { unreachable!("small fields") },
        )
        .unwrap();
        drop((snapshot, second));
        let mut owner = RegionSetOwner::build_empty(&domain.lease).unwrap();
        let installed = owner
            .install_prepared_same_vm_owned_term_import_batch(
                &domain.lease,
                Box::new([]),
                prepared,
                RegionSetFragmentInstallVHeapBase::default(),
            )
            .unwrap();
        let root = installed.exported_roots[0];
        if count == 32 {
            assert!(matches!(
                checked_map_root_kind(&owner, root),
                DirectMapAllocationKind::FlatMap { pair_count: 32 }
            ));
            // OTP copy.c counts the map header and values, then its key tuple.
            assert_eq!(expected_words, 68);
        } else {
            assert!(matches!(
                checked_map_root_kind(&owner, root),
                DirectMapAllocationKind::HamtHead { map_size, .. }
                    if map_size == count as usize
            ));
        }
        owner
            .with_owner_term_ref(root, |term| {
                assert_eq!(
                    term.visit_map_entries(|_, _| true).unwrap(),
                    Some(count as usize)
                );
                assert_eq!(term.flat_copy_words(), Ok(expected_words));
            })
            .unwrap();
    }
}

fn assert_raw_large_map_key_routes_include_actual_opaque_store_children(count: u64) {
    let domain = Domain::new();
    let proof = execution_word_proof();
    let segment = SegmentId::new(1).unwrap();
    let pair_count = usize::try_from(count).unwrap();
    let outer_root_offset = pair_count + 1;
    let opaque_offset = outer_root_offset + pair_count + 3;
    let opaque = proof.fragment_local(
        FragmentReferenceKind::Boxed,
        segment,
        WordOffset::new(u64::try_from(opaque_offset).unwrap()).unwrap(),
    );
    let mut words = vec![proof.fragment_header(ObjectKind::Tuple, count).unwrap()];
    words.push(opaque);
    for key in 1..count {
        words.push(proof.fragment_small(key as i64).unwrap());
    }
    words.extend([
        proof
            .fragment_header(ObjectKind::FlatMap, count + 2)
            .unwrap(),
        FragmentStorageWord::from_region_set_scalar(count),
        proof.fragment_local(
            FragmentReferenceKind::Boxed,
            segment,
            WordOffset::new(0).unwrap(),
        ),
    ]);
    for key in 0..count {
        words.push(proof.fragment_small(key as i64).unwrap());
    }
    words.extend([
        proof.fragment_header(ObjectKind::HamtMap, 2).unwrap(),
        FragmentStorageWord::from_region_set_scalar(
            crate::execution_word::structural_fragment::FRAGMENT_PERSISTENT_MAP_MARKER,
        ),
        FragmentStorageWord::from_region_set_scalar(1),
    ]);
    let structural = proof.structural_fragment_segment(
        segment,
        WordCount::new(u64::try_from(words.len()).unwrap()).unwrap(),
        words,
        vec![
            proof.fragment_object_start(WordOffset::new(0).unwrap(), FragmentObjectShape::Tuple),
            proof.fragment_object_start(
                WordOffset::new(u64::try_from(outer_root_offset).unwrap()).unwrap(),
                FragmentObjectShape::FlatMap,
            ),
            proof.fragment_object_start(
                WordOffset::new(u64::try_from(opaque_offset).unwrap()).unwrap(),
                FragmentObjectShape::HamtMap,
            ),
        ],
    );
    let root = proof.fragment_root_location(
        FragmentRootShape::Boxed,
        segment,
        WordOffset::new(u64::try_from(outer_root_offset).unwrap()).unwrap(),
    );
    let (storage, _) = proof
        .fragment_storage_seal_candidate(vec![structural], vec![root])
        .seal()
        .unwrap()
        .into_parts();
    let store = Arc::new(
        PersistentMapStore::from_hamt_pairs_last_wins(
            domain.vm.clone(),
            (0..40)
                .map(|key| (persistent_small(key), persistent_small(key * 10)))
                .collect(),
        )
        .unwrap(),
    );
    let weak = Arc::downgrade(&store);
    let manifest = vec![RegionSetDetachBinaryManifestEntry::persistent_map(
        store,
        segment,
        WordOffset::new(u64::try_from(opaque_offset + 2).unwrap()).unwrap(),
    )]
    .into_boxed_slice();
    let original = domain
        .lease
        .seal_region_set_detach(storage, manifest)
        .unwrap()
        .into_owned_roots()
        .unwrap()
        .into_terms()
        .next()
        .unwrap();
    let prepared = OwnedTerm::prepare_same_vm_process_import_batch(
        vec![original],
        |_| -> Result<AtomIndex, core::convert::Infallible> { unreachable!("small fields") },
    )
    .unwrap();
    let mut owner = RegionSetOwner::build_empty(&domain.lease).unwrap();
    let installed = owner
        .install_prepared_same_vm_owned_term_import_batch(
            &domain.lease,
            Box::new([]),
            prepared,
            RegionSetFragmentInstallVHeapBase::default(),
        )
        .unwrap();
    assert!(
        weak.upgrade().is_none(),
        "copied rows own children rather than the original Store"
    );
    owner
        .with_owner_term_ref(installed.exported_roots[0], |term| {
            let mut nested = 0;
            assert_eq!(
                term.visit_map_entries(|key, _| {
                    let mut copied_keys = 0_u64;
                    if key
                        .visit_map_entries(|nested_key, nested_value| {
                            let item = nested_key.as_small().unwrap();
                            assert!((0..40).contains(&item));
                            assert_eq!(nested_value.as_small(), Some(item * 10));
                            copied_keys |= 1_u64 << item;
                            true
                        })
                        .unwrap()
                        == Some(40)
                    {
                        assert_eq!(copied_keys, (1_u64 << 40) - 1);
                        nested += 1;
                    }
                    true
                })
                .unwrap(),
                Some(count as usize)
            );
            assert_eq!(nested, 1);
        })
        .unwrap();
}

#[test]
fn raw_flat3_map_key_routes_include_actual_opaque_store_children() {
    assert_raw_large_map_key_routes_include_actual_opaque_store_children(3);
}

#[test]
fn raw_flat32_map_key_routes_include_actual_opaque_store_children() {
    assert_raw_large_map_key_routes_include_actual_opaque_store_children(32);
}

#[test]
fn raw_hamt33_map_key_routes_include_actual_opaque_store_children() {
    assert_raw_large_map_key_routes_include_actual_opaque_store_children(33);
}

#[test]
fn native_lookup_source_keeps_independent_original_resource_and_magic_keys() {
    for magic in [false, true] {
        let domain = Domain::new();
        let fragments = HamtFragmentDomain::new(&domain.vm);
        let (key, query, erase, drops, closes) = if magic {
            let identity = domain.vm.mint_ref_words(&[71, 73, 79]).unwrap();
            let (payload, _, drops) = tracked_magic_payload(None);
            let key = fragments.sealed_magic(identity.clone(), payload.clone(), 1);
            let query = fragments.sealed_magic(identity.clone(), payload.clone(), 1);
            let erase = fragments.sealed_magic(identity, payload, 1);
            (key, query, erase, drops, None)
        } else {
            let (resource, closes, drops) = resource_fixture(None);
            let key = fragments.sealed_resource(resource.clone(), 1);
            let query = fragments.sealed_resource(resource.clone(), 1);
            let erase = fragments.sealed_resource(resource, 1);
            (key, query, erase, drops, Some(closes))
        };
        let owned = |fragment: SealedUniqueFragment| {
            fragment
                .into_owned_roots()
                .unwrap()
                .into_terms()
                .next()
                .unwrap()
        };
        let value = owned(fragments.sealed_tuple(&[17]).0);
        let version = publish_persistent_term_mutation(
            crate::ResidentPersistentTermStoreVersion::new(
                domain.owner.fragment_publication_domain(),
            )
            .put(owned(key), value)
            .unwrap(),
        );
        let retained = version.lookup(owned(query)).unwrap().unwrap();
        let (next, release) = version.erase(owned(erase)).unwrap().into_parts();
        let release = release.unwrap();
        assert!(release.requires_literal_collection());
        assert_eq!(release.original_area_words(), Ok(Some(8)));
        release.retire();
        drop((release, next, version));
        assert_eq!(retained.persistent_value_is_published(), Some(false));
        assert_eq!(
            drops.load(Ordering::SeqCst),
            0,
            "Source-only holder retains its complete original area"
        );
        let alias = retained.clone();
        drop(retained);
        assert_eq!(drops.load(Ordering::SeqCst), 0);
        drop(alias);
        assert_eq!(drops.load(Ordering::SeqCst), 1);
        if let Some(closes) = closes {
            assert_eq!(closes.load(Ordering::SeqCst), 0);
        }
    }
}

#[test]
fn native_lookup_source_keeps_shared_cohort_resource_key_until_final_drop() {
    let domain = Domain::new();
    let fragments = HamtFragmentDomain::new(&domain.vm);
    let (resource, closes, resource_drops) = resource_fixture(None);
    let query = fragments
        .sealed_resource(resource.clone(), 1)
        .into_owned_roots()
        .unwrap()
        .into_terms()
        .next()
        .unwrap();
    let identity = domain.vm.mint_ref_words(&[83, 89, 97]).unwrap();
    let (payload, _, magic_drops) = tracked_magic_payload(None);
    let cohort = fragments
        .sealed_resource_magic(resource, identity, payload, false)
        .into_owned_roots()
        .unwrap()
        .into_terms()
        .collect::<Vec<_>>();
    let version = publish_persistent_term_mutation(
        crate::ResidentPersistentTermStoreVersion::new(domain.owner.fragment_publication_domain())
            .put_cohort(crate::OwnedTermCohort::new(cohort).unwrap())
            .unwrap_or_else(|_| panic!("actual shared key/value cohort")),
    );
    let retained = version.lookup(query).unwrap().unwrap();
    let mut releases = version.prepare_all_releases().unwrap();
    let release = releases.pop().unwrap();
    assert!(releases.is_empty());
    assert_eq!(release.original_area_words(), Ok(Some(9)));
    release.retire();
    drop((release, releases, version));
    assert_eq!(resource_drops.load(Ordering::SeqCst), 0);
    assert_eq!(magic_drops.load(Ordering::SeqCst), 0);
    drop(retained);
    assert_eq!(resource_drops.load(Ordering::SeqCst), 1);
    assert_eq!(magic_drops.load(Ordering::SeqCst), 1);
    assert_eq!(closes.load(Ordering::SeqCst), 0);
}

#[test]
fn original_native_binding_copy_retains_definition_after_source_retirement() {
    let domain = Domain::new();
    let fragments = HamtFragmentDomain::new(&domain.vm);
    let (original, probe) = fragments.sealed_native_record_graph_with_probe();
    let mut originals = original.into_owned_roots().unwrap().into_terms();
    let value = originals.next().unwrap();
    drop(originals);
    let seed_value = fragments
        .sealed_tuple(&[71])
        .0
        .into_owned_roots()
        .unwrap()
        .into_terms()
        .next()
        .unwrap();
    let seed = publish_persistent_term_mutation(
        crate::ResidentPersistentTermStoreVersion::new(domain.owner.fragment_publication_domain())
            .put(OwnedTerm::portable_small(17).unwrap(), seed_value)
            .unwrap(),
    );
    let inherited_key = seed
        .lookup(OwnedTerm::portable_small(17).unwrap())
        .unwrap()
        .unwrap();
    let table = publish_persistent_term_mutation(
        crate::ResidentPersistentTermStoreVersion::new(domain.owner.fragment_publication_domain())
            .put(inherited_key, value)
            .unwrap(),
    );
    assert!(
        probe.upgrade().is_none(),
        "the pair copier retires the original Native backing"
    );
    drop(seed);
    let (_, copied) = table.snapshot().unwrap().pop().unwrap();
    drop(table);
    let prepared = OwnedTerm::prepare_same_vm_process_import_batch(
        vec![copied],
        |_| -> Result<AtomIndex, core::convert::Infallible> { unreachable!() },
    )
    .unwrap();
    let mut owner = RegionSetOwner::build_empty(&domain.lease).unwrap();
    let imported = owner
        .install_prepared_same_vm_owned_term_import_batch(
            &domain.lease,
            Box::new([]),
            prepared,
            RegionSetFragmentInstallVHeapBase::default(),
        )
        .unwrap();
    owner
        .with_owner_term_ref(imported.exported_roots[0], |term| {
            term.with_native_record(|record| {
                assert_eq!(record.module().as_str(), "fragment_record_module");
                assert_eq!(record.name().as_str(), "fragment_record_name");
                assert!(record.is_exported());
                assert_eq!(record.field_count(), 3);
                assert_eq!(
                    record.field_name(0).map(Atom::as_str),
                    Some("fragment_record_field_high")
                );
                assert_eq!(
                    record.field_name(1).map(Atom::as_str),
                    Some("fragment_record_field_low")
                );
                assert_eq!(
                    record.field_name(2).map(Atom::as_str),
                    Some("fragment_record_field_high")
                );
            })
            .unwrap()
            .unwrap();
        })
        .unwrap();
    let mut fields = [ExecutionWord::nil(); 3];
    owner
        .with_owner_term_ref(imported.exported_roots[0], |record| {
            for (index, field) in fields.iter_mut().enumerate() {
                *field = record
                    .with_native_record_field_at(index, |value| value.word)
                    .unwrap()
                    .unwrap();
            }
        })
        .unwrap();
    assert_eq!(fields[1], ExecutionWord::small(42).unwrap());
    assert_eq!(
        fields[0], fields[2],
        "duplicate declaration fields retain their shared child"
    );
    let mut children = [ExecutionWord::nil(); 2];
    for (index, child) in children.iter_mut().enumerate() {
        *child = owner
            .with_owner_term_ref(fields[0], |tuple| {
                tuple.tuple_element_word(index).unwrap().unwrap()
            })
            .unwrap();
    }
    assert_eq!(
        children[0],
        ExecutionWord::atom(atom_registry::intern("fragment_record_value_atom").index()).unwrap()
    );
    assert_eq!(children[1], ExecutionWord::nil());
    owner.close();
}

#[test]
fn original_empty_tuple_binding_copy_imports_without_storage() {
    let domain = Domain::new();
    let table = publish_persistent_term_mutation(
        crate::ResidentPersistentTermStoreVersion::new(domain.owner.fragment_publication_domain())
            .put(
                OwnedTerm::portable_empty_tuple(),
                OwnedTerm::portable_empty_tuple(),
            )
            .unwrap(),
    );
    let (key, value) = table.snapshot().unwrap().pop().unwrap();
    drop(table);
    let prepared = OwnedTerm::prepare_same_vm_process_import_batch(
        vec![key, value],
        |_| -> Result<AtomIndex, core::convert::Infallible> { unreachable!() },
    )
    .unwrap();
    let mut owner = RegionSetOwner::build_empty(&domain.lease).unwrap();
    let imported = owner
        .install_prepared_same_vm_owned_term_import_batch(
            &domain.lease,
            Box::new([]),
            prepared,
            RegionSetFragmentInstallVHeapBase::default(),
        )
        .unwrap();
    assert_eq!(
        &*imported.exported_roots,
        &[ExecutionWord::empty_tuple(); 2]
    );
    assert_eq!(imported.report.imported_allocation_words, 0);
    owner.close();

    let fragments = HamtFragmentDomain::new(&domain.vm);
    let seed_value = fragments
        .sealed_tuple(&[71])
        .0
        .into_owned_roots()
        .unwrap()
        .into_terms()
        .next()
        .unwrap();
    let seed = publish_persistent_term_mutation(
        crate::ResidentPersistentTermStoreVersion::new(domain.owner.fragment_publication_domain())
            .put(OwnedTerm::portable_small(17).unwrap(), seed_value)
            .unwrap(),
    );
    let inherited_key = seed
        .lookup(OwnedTerm::portable_small(17).unwrap())
        .unwrap()
        .unwrap();
    let (legacy, probe) = fragments.sealed_tuple(&[]);
    let legacy = legacy
        .into_owned_roots()
        .unwrap()
        .into_terms()
        .next()
        .unwrap();
    let table = publish_persistent_term_mutation(
        crate::ResidentPersistentTermStoreVersion::new(domain.owner.fragment_publication_domain())
            .put(inherited_key, legacy)
            .unwrap(),
    );
    assert!(
        probe.upgrade().is_none(),
        "normalization retires the legacy tuple shell"
    );
    drop(seed);
    let (_, value) = table.snapshot().unwrap().pop().unwrap();
    drop(table);
    let prepared = OwnedTerm::prepare_same_vm_process_import_batch(
        vec![value],
        |_| -> Result<AtomIndex, core::convert::Infallible> { unreachable!() },
    )
    .unwrap();
    let mut owner = RegionSetOwner::build_empty(&domain.lease).unwrap();
    let imported = owner
        .install_prepared_same_vm_owned_term_import_batch(
            &domain.lease,
            Box::new([]),
            prepared,
            RegionSetFragmentInstallVHeapBase::default(),
        )
        .unwrap();
    assert_eq!(&*imported.exported_roots, &[ExecutionWord::empty_tuple()]);
    assert_eq!(imported.report.imported_allocation_words, 0);
    owner.close();
}

#[test]
#[ignore = "matched owning-term literal provenance import fixed-work consumer"]
fn measure_literal_origin_owned_import() {
    use core::convert::Infallible;

    let case = std::env::var("DREAMVM_LITERAL_IMPORT_CASE").unwrap_or_else(|_| "small".into());
    let (source_count, width, populated) = match case.as_str() {
        "small" => (2, 2, false),
        "medium" => (8, 16, false),
        "populated" => (8, 16, true),
        "large" => (8, 256, true),
        _ => panic!("unknown literal import case"),
    };
    let width = std::env::var("DREAMVM_LITERAL_IMPORT_WIDTH")
        .map(|value| value.parse::<usize>().unwrap())
        .unwrap_or(width);
    assert!((1..=256).contains(&width));
    let owners = std::env::var("DREAMVM_LITERAL_IMPORT_OWNERS").unwrap_or_else(|_| "shared".into());
    assert!(matches!(owners.as_str(), "shared" | "independent"));
    let repetitions = std::env::var("DREAMVM_LITERAL_IMPORT_REPS")
        .map(|value| value.parse::<usize>().unwrap())
        .unwrap_or(100);
    assert!((1..=10_000).contains(&repetitions));

    let domain = Domain::new();
    let initial = domain.lease.fragment_lifecycle_snapshot_for_test();
    let fragments = HamtFragmentDomain::new(&domain.vm);
    let literal = EtfTerm::Tuple(
        (0..width)
            .map(|index| EtfTerm::Tuple(vec![EtfTerm::SmallInteger(index as u8)]))
            .collect(),
    );
    let activate = || {
        let cohort = domain
            .lease
            .activate_module_literal_image(
                &[ModuleLiteralInput::etf(&literal)],
                module_literal_activation_identity(),
                |_| -> Result<AtomIndex, Infallible> { unreachable!("integer tuple fixture") },
            )
            .unwrap();
        let mut owner = RegionSetOwner::build_empty(&domain.lease).unwrap();
        let root = owner
            .install_prepared_same_vm_module_literal_batch(
                &domain.lease,
                Box::new([]),
                prepare_module_literal_batch(&cohort, &[0], &domain.lease),
                RegionSetFragmentInstallVHeapBase::default(),
            )
            .unwrap()
            .exported_roots[0];
        (cohort, owner, root)
    };
    let detach = |owner: &mut RegionSetOwner, root| {
        let detached = owner
            .detach_fragment_root_batch_for_test(&domain.lease, &[root])
            .result
            .unwrap();
        assert!(detached.report.literal_origin_metadata_requested_bytes > 0);
        detached
            .fragment
            .into_owned_roots()
            .unwrap()
            .into_terms()
            .next()
            .unwrap()
    };
    let mut cohorts = Vec::with_capacity(source_count + 2);
    let mut inputs = Vec::with_capacity(source_count + 2);
    if owners == "shared" {
        let (cohort, mut owner, root) = activate();
        for _ in 0..source_count {
            inputs.push(detach(&mut owner, root));
        }
        owner.close();
        cohorts.push(cohort);
    } else {
        for _ in 0..source_count {
            let (cohort, mut owner, root) = activate();
            inputs.push(detach(&mut owner, root));
            owner.close();
            cohorts.push(cohort);
        }
    }
    // Two equal-value, separately activated images must remain distinct.
    for _ in 0..2 {
        let (cohort, mut owner, root) = activate();
        inputs.push(detach(&mut owner, root));
        owner.close();
        cohorts.push(cohort);
    }
    let retained = domain.lease.fragment_lifecycle_snapshot_for_test();
    let mut work_digest = 0_usize;
    for _ in 0..repetitions {
        let mut receiver = RegionSetOwner::build_empty(&domain.lease).unwrap();
        let existing_roots = if populated {
            let values = (0..width).map(|index| index as i64).collect::<Vec<_>>();
            let (fragment, _) = fragments.sealed_tuple(&values);
            receiver
                .install_fragment_root_batch(
                    &domain.lease,
                    Box::new([]),
                    fragment,
                    1,
                    RegionSetFragmentInstallVHeapBase::default(),
                )
                .unwrap()
                .exported_roots
        } else {
            Box::new([])
        };
        let prepared = OwnedTerm::prepare_same_vm_process_import_batch(
            inputs.clone(),
            |_| -> Result<AtomIndex, Infallible> { unreachable!("integer tuple fixture") },
        )
        .unwrap();
        let commit = receiver
            .install_prepared_same_vm_owned_term_import_batch(
                &domain.lease,
                existing_roots,
                prepared,
                RegionSetFragmentInstallVHeapBase::default(),
            )
            .unwrap();
        assert!(!commit.retirement_incident);
        assert_eq!(commit.exported_roots.len(), source_count + 2);
        assert_eq!(commit.report.exported_roots, source_count + 2);
        if populated {
            let retained_roots = commit.rewritten_existing_roots.as_ref().unwrap();
            assert_eq!(retained_roots.len(), 1);
            receiver
                .with_owner_term_ref(retained_roots[0], |term| {
                    assert_eq!(term.tuple_arity().unwrap(), Some(width));
                    for index in 0..width {
                        assert_eq!(
                            term.with_tuple_element(index, |child| child.as_small())
                                .unwrap(),
                            Some(Some(index as i64))
                        );
                    }
                })
                .unwrap();
        } else {
            assert!(commit.rewritten_existing_roots.as_ref().unwrap().is_empty());
        }
        for (index, root) in commit.exported_roots.iter().copied().enumerate() {
            assert_eq!(
                root == commit.exported_roots[0],
                index == 0 || (owners == "shared" && index < source_count)
            );
            receiver
                .with_owner_term_ref(root, |term| {
                    assert_eq!(term.tuple_arity().unwrap(), Some(width));
                    for child_index in 0..width {
                        term.with_tuple_element(child_index, |child| {
                            assert_eq!(child.tuple_arity().unwrap(), Some(1));
                            assert_eq!(
                                child
                                    .with_tuple_element(0, |value| value.as_small())
                                    .unwrap(),
                                Some(Some(child_index as i64))
                            );
                        })
                        .unwrap()
                        .unwrap();
                    }
                })
                .unwrap();
        }
        let control_left = commit.exported_roots[source_count];
        let control_right = commit.exported_roots[source_count + 1];
        assert_ne!(control_left, control_right);
        receiver
            .with_owner_term_ref_pair(control_left, control_right, |left, right| {
                assert!(left.exact_equal(&right).unwrap());
            })
            .unwrap();
        work_digest = work_digest
            .wrapping_mul(31)
            .wrapping_add(commit.report.imported_allocation_words)
            .wrapping_add(commit.report.exported_roots)
            .wrapping_add(width);
        receiver.close();
        let after = domain.lease.fragment_lifecycle_snapshot_for_test();
        assert_eq!(after.live_registrations, retained.live_registrations);
        assert_eq!(
            after.live_backing_requested_bytes,
            retained.live_backing_requested_bytes
        );
        assert_eq!(
            after.live_backing_requested_allocations,
            retained.live_backing_requested_allocations
        );
        assert_eq!(
            after.live_manifest_requested_bytes,
            retained.live_manifest_requested_bytes
        );
        assert_eq!(
            after.live_manifest_requested_allocations,
            retained.live_manifest_requested_allocations
        );
        assert_eq!(
            after.live_manifest_retained_binary_bytes,
            retained.live_manifest_retained_binary_bytes
        );
    }
    drop((inputs, cohorts));
    let retired = domain.lease.fragment_lifecycle_snapshot_for_test();
    assert_eq!(retired.live_registrations, initial.live_registrations);
    assert_eq!(
        retired.live_backing_requested_bytes,
        initial.live_backing_requested_bytes
    );
    assert_eq!(
        retired.live_backing_requested_allocations,
        initial.live_backing_requested_allocations
    );
    assert_eq!(
        retired.live_manifest_requested_bytes,
        initial.live_manifest_requested_bytes
    );
    assert_eq!(
        retired.live_manifest_requested_allocations,
        initial.live_manifest_requested_allocations
    );
    assert_eq!(
        retired.live_manifest_retained_binary_bytes,
        initial.live_manifest_retained_binary_bytes
    );
    println!("work_digest={work_digest}");
}

#[test]
fn incoming_magic_reference_carrier_retains_complete_semantic_extent() {
    let domain = Domain::new();
    let mut sender = RegionSetOwner::build_empty(&domain.lease).unwrap();
    let plan = PreparedTermBuildPlan::build(0, |builder, _| {
        let first = builder.magic_reference(
            domain.vm.mint_ref([11, 13, 17]).unwrap(),
            MagicPayload::new(Arc::new(23_u64)),
        )?;
        let second = builder.magic_reference(
            domain.vm.mint_ref([29, 31, 37]).unwrap(),
            MagicPayload::new(Arc::new(41_u64)),
        )?;
        let message = builder.tuple(&[first, second])?;
        builder.select_result(message)
    })
    .unwrap()
    .prepare_same_vm_process_term_build_with_transient_pins(
        |_| -> Result<AtomIndex, core::convert::Infallible> { unreachable!() },
        0,
        0,
    )
    .unwrap();
    let base = RegionSetFragmentInstallVHeapBase::default();
    let root = sender
        .install_prepared_term_build(&domain.lease, Box::new([]), base, plan)
        .unwrap()
        .exported_root;
    let owned = sender
        .detach_fragment_root_batch_for_test(&domain.lease, &[root])
        .result
        .unwrap()
        .fragment
        .into_owned_roots()
        .unwrap()
        .into_terms()
        .next()
        .unwrap();
    let prepared = OwnedTerm::prepare_same_vm_process_import_batch(
        vec![owned],
        |_| -> Result<AtomIndex, core::convert::Infallible> { unreachable!() },
    )
    .unwrap()
    .with_incoming_message_allocation(None);
    let mut receiver = RegionSetOwner::build_empty(&domain.lease).unwrap();
    let commit = receiver
        .install_prepared_same_vm_owned_term_import_batch(
            &domain.lease,
            Box::new([]),
            prepared,
            base,
        )
        .unwrap();
    // OTP erl_term.h gives each magic-reference shell three words. Both
    // shells belong to this carrier even though ordinary occupancy omits them.
    assert_eq!(commit.report.imported_allocation_words, 9);
    let fragment = commit.fragment_span.as_ref().unwrap();
    let source = LiveB5Source::open(&receiver).unwrap();
    let mut direct_words = 0;
    let mut cold_words = 0;
    literal_area_scan::visit_fragment_allocations(
        &source,
        fragment,
        |error| error,
        |allocation| {
            match allocation {
                literal_area_scan::FragmentAllocation::Direct { start, end, .. } => {
                    direct_words += collection::direct_object_heap_words(
                        &source,
                        DirectSpace::Young,
                        start,
                        end,
                    )?;
                }
                literal_area_scan::FragmentAllocation::Cold { record, .. } => {
                    assert_eq!(record.kind(), DescriptorRecordKind::ResidentMagicRef);
                    cold_words += ERTS_MAGIC_REF_WORDS;
                }
            }
            Ok(())
        },
    )
    .unwrap();
    assert_eq!(direct_words, 3);
    assert_eq!(cold_words, 6);
    assert_eq!(
        commit.report.imported_allocation_words,
        direct_words + cold_words
    );
    receiver.close();
    sender.close();
}

#[test]
fn imported_mixed_cold_shells_keep_extent_and_refusal_across_copy_purposes() {
    let domain = Domain::new();
    let base = RegionSetFragmentInstallVHeapBase::default();
    let (resource, _close_calls, _drops) = resource_fixture(None);
    let mut sender = RegionSetOwner::build_empty(&domain.lease).unwrap();
    let plan = PreparedTermBuildPlan::build(0, |builder, _| {
        let magic = builder.magic_reference(
            domain.vm.mint_ref([43, 47, 53]).unwrap(),
            MagicPayload::new(Arc::new(59_u64)),
        )?;
        let resource = builder.resource(resource)?;
        let number = builder.float(13.25)?;
        let integer = builder.bigint(NumBigInt::from(1_u8) << 80_usize)?;
        let module = builder.atom(Atom::known("copy_extent"))?;
        let name = builder.atom(Atom::known("record"))?;
        let field = builder.atom(Atom::known("value"))?;
        let record = builder.native_record(module, name, true, &[(field, number)])?;
        let fun = builder.local_fun(
            Atom::known("copy_extent"),
            domain.vm.mint_pid(0, 0).unwrap(),
            0,
            1,
            0,
            0,
            [0x5a; 16],
            &[number, integer],
        )?;
        let message = builder.tuple(&[magic, resource, number, integer, record, fun])?;
        builder.select_result(message)
    })
    .unwrap();
    // Root tuple, magic and resource shells, boxed numeric values, native
    // record instance and definition, and local fun with its environment.
    let expected_words = 7 + 3 + 3 + 2 + 3 + 12 + 4;
    assert_eq!(semantic_graph(&plan).allocation_words, expected_words);
    let prepared = plan
        .prepare_same_vm_process_term_build_with_transient_pins(
            |atom| Ok::<_, core::convert::Infallible>(atom_registry::intern_atom(&atom)),
            0,
            0,
        )
        .unwrap();
    let root = sender
        .install_prepared_term_build(&domain.lease, Box::new([]), base, prepared)
        .unwrap()
        .exported_root;
    let owned = sender
        .detach_fragment_root_batch_for_test(&domain.lease, &[root])
        .result
        .unwrap()
        .fragment
        .into_owned_roots()
        .unwrap()
        .into_terms()
        .next()
        .unwrap();

    // The scan needs a retired area, but its complete allocation extent does
    // not depend on whether this particular carrier references that area.
    let fragments = HamtFragmentDomain::new(&domain.vm);
    let (unrelated, _probe) = fragments.tuple_root(&[7]);
    let version = publish_persistent_term_mutation(
        crate::ResidentPersistentTermStoreVersion::new(domain.owner.fragment_publication_domain())
            .put(
                OwnedTerm::portable_small(1).unwrap(),
                unrelated.into_persistent_term_owned().unwrap(),
            )
            .unwrap(),
    );
    let (_, release) = version
        .erase(OwnedTerm::portable_small(1).unwrap())
        .unwrap()
        .into_parts();
    let release = release.unwrap();
    release.retire();

    for message in [false, true] {
        let mut receiver = RegionSetOwner::build_empty(&domain.lease).unwrap();
        let prepare = || {
            let prepared =
                OwnedTerm::prepare_same_vm_process_import_batch(vec![owned.clone()], |atom| {
                    Ok::<_, core::convert::Infallible>(atom_registry::intern_atom(&atom))
                })
                .unwrap();
            if message {
                prepared.with_incoming_message_allocation(None)
            } else {
                prepared
            }
        };
        let before = owner_projection_state(&receiver);
        let source_before = owner_projection_state(&sender);
        assert!(
            receiver
                .install_prepared_same_vm_owned_term_import_batch_with_fault(
                    &domain.lease,
                    Box::new([]),
                    prepare(),
                    base,
                    OwnedTermImportBatchFaultPoint::Copy(FragmentHeapCopyFaultPoint::BeforeSwap),
                )
                .is_err()
        );
        assert_eq!(owner_projection_state(&receiver), before);
        assert_eq!(owner_projection_state(&sender), source_before);
        let commit = receiver
            .install_prepared_same_vm_owned_term_import_batch(
                &domain.lease,
                Box::new([]),
                prepare(),
                base,
            )
            .unwrap();
        assert_eq!(commit.report.imported_allocation_words, expected_words);
        assert_eq!(commit.report.placed_in_fragment, message);
        if message {
            let scan = receiver
                .inspect_literal_area_fragment_span(
                    &domain.lease,
                    commit.fragment_span.as_ref().unwrap(),
                    release.area().unwrap(),
                    false,
                )
                .unwrap();
            assert_eq!(scan.semantic_words, expected_words as u64);
            assert!(!scan.references_area);
        } else {
            assert!(commit.fragment_span.is_none());
        }
        receiver.close();
    }
    sender.close();
}

#[test]
fn retired_literal_area_preserves_local_pid_float_and_ref_leaves() {
    use crate::ResidentPersistentTermStoreVersion;
    let domain = Domain::new();
    let local = domain.vm.mint_pid(17, u32::MAX).unwrap();
    let remote = Pid::external(erly_symbols::Pid::new(
        Atom::known("literal-release-pid@identity.test"),
        29,
        31,
        37,
    ));
    let references = (1..=5)
        .map(|len| {
            let mut ids = vec![0; len];
            ids[0] = 8;
            if len > 3 {
                ids[3] = u32::MAX;
            }
            domain.vm.mint_ref_words(&ids).unwrap()
        })
        .collect::<Vec<_>>();
    let mut seed = RegionSetOwner::build_empty(&domain.lease).unwrap();
    let plan = PreparedTermBuildPlan::build(0, |builder, _| {
        let local = builder.pid(local.clone())?;
        let remote = builder.pid(remote.clone())?;
        let positive_zero = builder.float(0.0)?;
        let negative_zero = builder.float(-0.0)?;
        let mut fields = vec![local, local, remote, remote, positive_zero, negative_zero];
        for identity in &references {
            let reference = builder.reference(identity.clone())?;
            fields.extend([reference, reference]);
        }
        let tuple = builder.tuple(&fields)?;
        builder.select_result(tuple)
    })
    .unwrap()
    .prepare_same_vm_process_term_build_with_transient_pins(
        |_| -> Result<AtomIndex, core::convert::Infallible> { unreachable!() },
        0,
        0,
    )
    .unwrap();
    let built = seed
        .install_prepared_term_build(
            &domain.lease,
            Box::new([]),
            RegionSetFragmentInstallVHeapBase::default(),
            plan,
        )
        .unwrap();
    let value = seed
        .detach_fragment_root_batch_for_test(&domain.lease, &[built.exported_root])
        .result
        .unwrap()
        .fragment
        .into_owned_roots()
        .unwrap()
        .into_terms()
        .next()
        .unwrap();
    seed.close();
    let key = || OwnedTerm::portable_small(1).unwrap();
    let version = publish_persistent_term_mutation(
        ResidentPersistentTermStoreVersion::new(domain.owner.fragment_publication_domain())
            .put(key(), value)
            .unwrap(),
    );
    let prepared = OwnedTerm::prepare_same_vm_process_import_batch(
        vec![version.lookup(key()).unwrap().unwrap()],
        |_| -> Result<AtomIndex, core::convert::Infallible> { unreachable!() },
    )
    .unwrap();
    let mut owner = RegionSetOwner::build_empty(&domain.lease).unwrap();
    let mut imported = owner
        .install_prepared_same_vm_owned_term_import_batch(
            &domain.lease,
            Box::new([]),
            prepared,
            RegionSetFragmentInstallVHeapBase::default(),
        )
        .unwrap();
    let mut roots = imported.exported_roots.into_vec();
    let literal_fields = owner
        .with_owner_term_ref(roots[0], |term| {
            (6..16)
                .map(|index| term.tuple_element_word(index).unwrap().unwrap())
                .collect::<Vec<_>>()
        })
        .unwrap();
    for (index, identity) in references.iter().enumerate() {
        assert_eq!(
            super::detach::selected_scalar_copy_prices(&owner, &domain, literal_fields[index * 2]),
            [0, identity.beam_heap_words() as usize]
        );
    }
    drop(core::mem::take(&mut imported.literal_area_admissions));
    let (_, release) = version.erase(key()).unwrap().into_parts();
    let release = release.unwrap();
    release.retire();
    owner
        .compact_stopped_roots(&domain.lease, RegionSetCollectionKind::Full, &mut roots)
        .unwrap();
    owner
        .copy_retired_persistent_literals(&domain.lease, &mut roots, &release)
        .unwrap();
    assert!(!owner.may_reference_literal_area(release.area().unwrap()));
    let fields = owner
        .with_owner_term_ref(roots[0], |term| {
            (0..16)
                .map(|index| term.tuple_element_word(index).unwrap().unwrap())
                .collect::<Vec<_>>()
        })
        .unwrap();
    assert_eq!(fields[0], fields[1]);
    assert_eq!(fields[2], fields[3]);
    assert_resident_pid(&owner, fields[0], &local);
    assert_resident_pid(&owner, fields[2], &remote);
    assert!(matches!(
        fields[0].decode().unwrap(),
        DecodedExecutionWord::LocalPid {
            id: 17,
            serial: u32::MAX
        }
    ));
    for (word, expected) in [(fields[4], 0.0_f64), (fields[5], -0.0_f64)] {
        owner.with_owner_term_ref(word, |term| {
            assert!(matches!(term.as_number().unwrap(), Some(RegionSetNumber::Float(value)) if value.to_bits() == expected.to_bits()));
        }).unwrap();
    }
    owner
        .with_owner_term_ref_pair(fields[4], fields[5], |left, right| {
            assert!(!left.exact_equal(&right).unwrap());
            assert!(left.equivalent_equal(&right).unwrap());
        })
        .unwrap();
    for (index, identity) in references.iter().enumerate() {
        let first = fields[6 + index * 2];
        assert_eq!(first, fields[7 + index * 2]);
        assert!(matches!(
            first.decode().unwrap(),
            DecodedExecutionWord::Direct(_)
        ));
        owner
            .with_owner_term_ref(first, |term| {
                term.with_ordinary_ref(|reference| assert_eq!(reference.ids(), identity.ids()))
                    .unwrap()
                    .unwrap();
                assert_eq!(term.flat_copy_words().unwrap(), identity.beam_heap_words());
            })
            .unwrap();
    }
    assert_heap_stock_matches_census(&owner);
    let source = LiveB5Source::open(&owner).unwrap();
    assert_eq!(source.descriptor.cold_len, 1);
    assert_eq!(
        source.core.cold[0].record.kind(),
        DescriptorRecordKind::ResidentPid
    );
}

#[test]
fn literal_area_index_tracks_reused_seats_and_moving_collections() {
    let domain = Domain::new();
    let cohorts = (0_u8..9)
        .map(|value| {
            let literal = EtfTerm::Tuple(vec![EtfTerm::SmallInteger(value)]);
            let cohort = domain
                .lease
                .activate_module_literal_image(
                    &[ModuleLiteralInput::etf(&literal)],
                    module_literal_activation_identity(),
                    |atom| Ok::<_, core::convert::Infallible>(atom_registry::intern_atom(&atom)),
                )
                .unwrap();
            cohort.enable_literal_area_admission_for_test();
            cohort
        })
        .collect::<Vec<_>>();
    let mut owner = RegionSetOwner::build_empty(&domain.lease).unwrap();
    assert_eq!(
        owner.live_header().unwrap().literal_area_slots.capacity(),
        0
    );
    let mut roots = Vec::new();
    for index in 0..6 {
        let mut commit = owner
            .install_prepared_same_vm_module_literal_batch(
                &domain.lease,
                roots.clone().into_boxed_slice(),
                prepare_module_literal_batch(&cohorts[index], &[0], &domain.lease),
                RegionSetFragmentInstallVHeapBase::default(),
            )
            .unwrap();
        if let Some(rewritten) = commit.rewritten_existing_roots.take() {
            roots = rewritten.into_vec();
        }
        roots.push(commit.exported_roots[0]);
        assert_eq!(
            owner.live_header().unwrap().literal_area_slots.len(),
            index + 1
        );
        for (prior, &root) in roots.iter().enumerate() {
            let selection = cohorts[prior]
                .select_role(&cohorts[prior].roles()[0])
                .unwrap();
            assert_eq!(owner.reused_module_literal_word(&selection), Some(root));
        }
    }
    // More than four Areas exercise the sorted search. Dead Fresh bindings
    // become stable directory holes; later imports reuse those exact seats.
    roots = roots.into_iter().step_by(2).collect();
    let initial_extent = owner.live_header().unwrap().descriptor.cold_len;
    owner
        .compact_stopped_roots(&domain.lease, RegionSetCollectionKind::Minor, &mut roots)
        .unwrap();
    assert_eq!(
        owner.live_header().unwrap().descriptor.cold_len,
        initial_extent
    );
    assert_eq!(owner.live_header().unwrap().literal_area_slots.len(), 3);
    assert_eq!(owner.live_header().unwrap().free_cold_slots.len(), 3);
    for cohort in &cohorts[6..] {
        let mut commit = owner
            .install_prepared_same_vm_module_literal_batch(
                &domain.lease,
                roots.clone().into_boxed_slice(),
                prepare_module_literal_batch(cohort, &[0], &domain.lease),
                RegionSetFragmentInstallVHeapBase::default(),
            )
            .unwrap();
        if let Some(rewritten) = commit.rewritten_existing_roots.take() {
            roots = rewritten.into_vec();
        }
        roots.push(commit.exported_roots[0]);
    }
    assert_eq!(
        owner.live_header().unwrap().descriptor.cold_len,
        initial_extent
    );
    assert!(owner.live_header().unwrap().free_cold_slots.is_empty());
    for kind in [
        RegionSetCollectionKind::Minor,
        RegionSetCollectionKind::Full,
        RegionSetCollectionKind::Hibernate,
    ] {
        owner
            .compact_stopped_roots(&domain.lease, kind, &mut roots)
            .unwrap();
        assert_eq!(owner.live_header().unwrap().literal_area_slots.len(), 6);
        for (index, cohort) in cohorts.iter().enumerate() {
            let selection = cohort.select_role(&cohort.roles()[0]).unwrap();
            let position = [0, 2, 4, 6, 7, 8].iter().position(|&live| live == index);
            assert_eq!(
                owner.reused_module_literal_word(&selection),
                position.map(|i| roots[i])
            );
        }
    }
    roots.clear();
    owner
        .compact_stopped_roots(&domain.lease, RegionSetCollectionKind::Full, &mut roots)
        .unwrap();
    assert!(owner.live_header().unwrap().literal_area_slots.is_empty());
    for cohort in &cohorts {
        let selection = cohort.select_role(&cohort.roles()[0]).unwrap();
        assert_eq!(owner.reused_module_literal_word(&selection), None);
    }
    owner.close();
}
