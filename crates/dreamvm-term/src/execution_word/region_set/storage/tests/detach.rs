//! Fragment detach tests.

use super::*;

#[test]
fn persistent_detach_flattens_literal_edges_and_preserves_runtime_aliases() {
    fn fields(owner: &RegionSetOwner, root: ExecutionWord) -> Vec<ExecutionWord> {
        owner
            .with_owner_term_ref(root, |term| {
                let arity = term
                    .tuple_arity()
                    .unwrap()
                    .expect("the selected object is a tuple");
                (0..arity)
                    .map(|index| term.tuple_element_word(index).unwrap().unwrap())
                    .collect()
            })
            .unwrap()
    }
    let domain = Domain::new();
    let bytes = vec![0x5a; 1024];
    let cohort = domain
        .lease
        .activate_module_literal_image(
            &[ModuleLiteralInput::etf(&EtfTerm::Tuple(vec![
                EtfTerm::Binary(bytes.clone()),
            ]))],
            module_literal_activation_identity(),
            |atom| Ok::<_, core::convert::Infallible>(atom_registry::intern_atom(&atom)),
        )
        .unwrap();
    let area = cohort
        .resident_literal_area()
        .expect("the activated module owns one immutable literal area")
        .clone();
    area.enable_admission().unwrap();
    let mut owner = RegionSetOwner::build_empty(&domain.lease).unwrap();
    let literal = owner
        .install_prepared_same_vm_module_literal_batch(
            &domain.lease,
            Box::new([]),
            prepare_module_literal_batch(&cohort, &[0], &domain.lease),
            RegionSetFragmentInstallVHeapBase::default(),
        )
        .unwrap()
        .exported_roots[0];
    {
        let source = LiveB5Source::open_region_set_detach(&owner).unwrap();
        let DecodedExecutionWord::External(reference) = literal.decode().unwrap() else {
            panic!("the published literal root uses its area's cold binding");
        };
        let (_, bound_area) = source
            .literal_area_binding(reference, RelocationWordLocation::Root(0))
            .unwrap();
        assert!(bound_area.same_source(&area));
        let coordinate = bound_area
            .resolve_external_root(reference)
            .expect("the checked word names the public literal tuple");
        assert_eq!(bound_area.root_coordinate(0), Some(coordinate));
    }
    let plan = PreparedTermBuildPlan::build(1, |builder, roots| {
        let literal = builder.existing(roots.get(0).unwrap())?;
        let small = builder.small(37)?;
        let leaf = builder.tuple(&[small])?;
        let runtime = builder.tuple(&[leaf, leaf])?;
        let root = builder.tuple(&[literal, literal, runtime, runtime])?;
        builder.select_result(root)
    })
    .unwrap()
    .prepare_same_vm_process_term_build(
        |_| -> Result<AtomIndex, core::convert::Infallible> { unreachable!() },
        TermBuildRootMap::from_complete_inventory_ordinals(1, Box::new([0])).unwrap(),
    )
    .unwrap();
    let root = owner
        .install_prepared_term_build(
            &domain.lease,
            Box::new([literal]),
            RegionSetFragmentInstallVHeapBase::default(),
            plan,
        )
        .unwrap()
        .exported_root;
    let before = owner_projection_state(&owner);
    for copy_literals in [false, true] {
        for fault in [
            None,
            Some(RegionSetFragmentDetachFaultPoint::AfterManifestOwnerClone(
                1,
            )),
        ] {
            let source = LiveB5Source::open_region_set_detach(&owner).unwrap();
            let traversal = trace_region_set_detach_cohort(
                &source,
                &[root],
                RegionSetFragmentDetachFaultSelector::default(),
                copy_literals,
            )
            .unwrap();
            let detached = seal_region_set_detach_traversal(
                &owner,
                &domain.lease,
                &[root],
                traversal,
                fault.map_or_else(
                    RegionSetFragmentDetachFaultSelector::default,
                    RegionSetFragmentDetachFaultSelector::selected,
                ),
            );
            assert_eq!(owner_projection_state(&owner), before);
            if fault.is_some() {
                assert!(matches!(
                    detached,
                    Err(RegionSetFragmentDetachRejection::AllocationFailure)
                ));
                continue;
            }
            let detached = detached.unwrap();
            assert_eq!(
                detached.report.copied_objects,
                if copy_literals { 7 } else { 5 }
            );
            assert_eq!(
                detached.report.segment_live_words,
                if copy_literals { 24 } else { 17 }
            );
            assert_eq!(
                detached.report.manifest_leases,
                if copy_literals { 2 } else { 1 }
            );
            let terms = detached
                .fragment
                .into_owned_roots()
                .unwrap()
                .into_terms()
                .collect();
            let prepared = OwnedTerm::prepare_same_vm_process_import_batch(
                terms,
                |_| -> Result<AtomIndex, core::convert::Infallible> { unreachable!() },
            )
            .unwrap();
            let mut target = RegionSetOwner::build_empty(&domain.lease).unwrap();
            let copied = target
                .install_prepared_same_vm_owned_term_import_batch(
                    &domain.lease,
                    Box::new([]),
                    prepared,
                    RegionSetFragmentInstallVHeapBase::default(),
                )
                .unwrap()
                .exported_roots[0];
            let copied = fields(&target, copied);
            assert_eq!(copied[0] == copied[1], !copy_literals);
            assert_eq!(copied[2], copied[3]);
            let runtime = fields(&target, copied[2]);
            assert_eq!(runtime[0], runtime[1]);
            target
                .with_owner_term_ref(runtime[0], |tuple| {
                    assert_eq!(
                        tuple
                            .with_tuple_element(0, |value| value.as_small())
                            .unwrap(),
                        Some(Some(37))
                    );
                })
                .unwrap();
            let binaries = [fields(&target, copied[0])[0], fields(&target, copied[1])[0]];
            assert_eq!(binaries[0] == binaries[1], !copy_literals);
            for binary in binaries {
                target
                    .with_owner_term_ref(binary, |value| {
                        assert_eq!(value.as_binary_bytes().unwrap(), Some(bytes.clone()));
                    })
                    .unwrap();
            }
        }
    }
}

#[test]
fn persistent_area_bit_window_detach_keeps_carrier_and_runtime_aliases() {
    use crate::ResidentPersistentTermStoreVersion;

    let domain = Domain::new();
    let fragments = HamtFragmentDomain::new(&domain.vm);
    let bytes: Arc<[u8]> = Arc::from(vec![0xa5; 65]);
    let value = fragments
        .sealed_leased_binary(
            BinaryStorage::ordinary(Arc::clone(&bytes)),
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
    let binary = imported.exported_roots[0];
    let DecodedExecutionWord::External(reference) = binary.decode().unwrap() else {
        panic!("the imported value retains its literal-area binding");
    };
    let source = LiveB5Source::open_region_set_detach(&owner).unwrap();
    let (_, area) = source
        .literal_area_binding(reference, RelocationWordLocation::Root(0))
        .unwrap();
    assert!(area.resolve_external_root(reference).is_some());
    assert!(owner.has_persistent_literal_origins());
    drop(std::mem::take(&mut imported.literal_area_admissions));

    let plan = PreparedTermBuildPlan::build(1, |builder, roots| {
        let binary = builder.existing(roots.get(0).unwrap())?;
        let shell = builder.tuple(&[binary])?;
        let envelope = builder.tuple(&[shell, shell])?;
        builder.select_result(envelope)
    })
    .unwrap()
    .prepare_same_vm_process_term_build(
        |_| -> Result<AtomIndex, core::convert::Infallible> { unreachable!() },
        TermBuildRootMap::from_complete_inventory_ordinals(1, Box::new([0])).unwrap(),
    )
    .unwrap();
    let built = owner
        .install_prepared_term_build(
            &domain.lease,
            Box::new([binary]),
            RegionSetFragmentInstallVHeapBase::default(),
            plan,
        )
        .unwrap();
    let mut roots = built.rewritten_existing_roots.unwrap().into_vec();
    roots.push(built.exported_root);
    let before = owner_projection_state(&owner);
    for fault in [
        Some(RegionSetFragmentDetachFaultPoint::AfterManifestOwnerClone(
            1,
        )),
        None,
    ] {
        let source = LiveB5Source::open_region_set_detach(&owner).unwrap();
        let traversal = trace_region_set_detach_cohort(
            &source,
            &[roots[1]],
            RegionSetFragmentDetachFaultSelector::default(),
            true,
        )
        .unwrap();
        let detached = seal_region_set_detach_traversal(
            &owner,
            &domain.lease,
            &[roots[1]],
            traversal,
            fault.map_or_else(
                RegionSetFragmentDetachFaultSelector::default,
                RegionSetFragmentDetachFaultSelector::selected,
            ),
        );
        assert_eq!(owner_projection_state(&owner), before);
        if fault.is_some() {
            assert!(matches!(
                detached,
                Err(RegionSetFragmentDetachRejection::AllocationFailure)
            ));
            continue;
        }
        let detached = detached.unwrap();
        assert_eq!(detached.report.manifest_leases, 1);
        let terms = detached
            .fragment
            .into_owned_roots()
            .unwrap()
            .into_terms()
            .collect();
        let prepared = OwnedTerm::prepare_same_vm_process_import_batch(
            terms,
            |_| -> Result<AtomIndex, core::convert::Infallible> { unreachable!() },
        )
        .unwrap();
        let mut receiver = RegionSetOwner::build_empty(&domain.lease).unwrap();
        let copied = receiver
            .install_prepared_same_vm_owned_term_import_batch(
                &domain.lease,
                Box::new([]),
                prepared,
                RegionSetFragmentInstallVHeapBase::default(),
            )
            .unwrap()
            .exported_roots[0];
        let (left, right) = receiver
            .with_owner_term_ref(copied, |term| {
                (
                    term.tuple_element_word(0).unwrap().unwrap(),
                    term.tuple_element_word(1).unwrap().unwrap(),
                )
            })
            .unwrap();
        assert_eq!(left, right);
        let binary = receiver
            .with_owner_term_ref(left, |term| term.tuple_element_word(0).unwrap().unwrap())
            .unwrap();
        receiver
            .with_owner_term_ref(binary, |term| {
                let window = term.prepare_binary_match_source().unwrap().unwrap();
                assert_eq!(window.bit_len, 513);
                assert_eq!(window.backing_bit_start(), 7);
                assert!(std::ptr::eq(window.bytes(), bytes.as_ref()));
            })
            .unwrap();
        receiver.close();
    }

    let (_, release) = version.erase(key()).unwrap().into_parts();
    let release = release.unwrap();
    let unrelated = domain
        .lease
        .activate_module_literal_image(
            &[ModuleLiteralInput::etf(&EtfTerm::Tuple(vec![
                EtfTerm::SmallInteger(9),
            ]))],
            module_literal_activation_identity(),
            |atom| Ok::<_, core::convert::Infallible>(atom_registry::intern_atom(&atom)),
        )
        .unwrap();
    assert!(owner.may_reference_literal_area(release.area().unwrap()));
    assert!(!owner.may_reference_literal_area(unrelated.resident_literal_area().unwrap()));
    release.retire();
    owner
        .compact_stopped_roots(&domain.lease, RegionSetCollectionKind::Full, &mut roots)
        .unwrap();
    owner
        .copy_retired_persistent_literals(&domain.lease, &mut roots, &release)
        .unwrap();
    assert!(!owner.has_persistent_literal_origins());
    assert!(!owner.may_reference_literal_area(release.area().unwrap()));
    owner.close();
}

#[test]
fn persistent_literal_detach_rejects_flat_dag_overflow_before_expansion() {
    let domain = Domain::new();
    let plan = PreparedTermBuildPlan::build(0, |builder, _| {
        let small = builder.small(7)?;
        let mut value = builder.tuple(&[small])?;
        for _ in 0..64 {
            value = builder.tuple(&[value, value])?;
        }
        builder.select_result(value)
    })
    .unwrap()
    .prepare_same_vm_process_term_build(
        |_| -> Result<AtomIndex, core::convert::Infallible> { unreachable!() },
        TermBuildRootMap::from_complete_inventory_ordinals(0, Box::new([])).unwrap(),
    )
    .unwrap();
    let mut seed = RegionSetOwner::build_empty(&domain.lease).unwrap();
    let root = seed
        .install_prepared_term_build(
            &domain.lease,
            Box::new([]),
            RegionSetFragmentInstallVHeapBase::default(),
            plan,
        )
        .unwrap()
        .exported_root;
    let value = seed
        .detach_fragment_root_batch_for_test(&domain.lease, &[root])
        .result
        .unwrap()
        .fragment
        .into_owned_roots()
        .unwrap()
        .into_terms()
        .next()
        .unwrap();
    drop(seed);
    {
        let forest = PersistentSemanticForest::from_persistent_binding_roots(
            PersistentRoot::inline(PortableImmediate::small(1).unwrap()),
            value.clone_persistent_root_for_semantics(),
        )
        .expect("the compact DAG prepares its complete original forest");
        crate::execution_word::persistent_map_store::persistent_literal_area_words(&forest)
            .expect("the compact DAG has a bounded sharing-preserving original area");
    }
    let version = publish_persistent_term_mutation(
        crate::ResidentPersistentTermStoreVersion::new(domain.owner.fragment_publication_domain())
            .put(OwnedTerm::portable_small(1).unwrap(), value)
            .unwrap(),
    );
    let prepared = OwnedTerm::prepare_same_vm_process_import_batch(
        vec![
            version
                .lookup(OwnedTerm::portable_small(1).unwrap())
                .unwrap()
                .unwrap(),
        ],
        |_| -> Result<AtomIndex, core::convert::Infallible> { unreachable!() },
    )
    .unwrap();
    let mut owner = RegionSetOwner::build_empty(&domain.lease).unwrap();
    let root = owner
        .install_prepared_same_vm_owned_term_import_batch(
            &domain.lease,
            Box::new([]),
            prepared,
            RegionSetFragmentInstallVHeapBase::default(),
        )
        .unwrap()
        .exported_roots[0];
    let before = owner_projection_state(&owner);
    let source = LiveB5Source::open_region_set_detach(&owner).unwrap();
    let traversal = trace_region_set_detach_cohort(
        &source,
        &[root],
        RegionSetFragmentDetachFaultSelector::default(),
        true,
    )
    .unwrap();
    assert_eq!(traversal.nodes.len(), 65);
    assert!(matches!(
        seal_region_set_detach_traversal(
            &owner,
            &domain.lease,
            &[root],
            traversal,
            RegionSetFragmentDetachFaultSelector::default()
        ),
        Err(RegionSetFragmentDetachRejection::Capacity)
    ));
    assert_eq!(owner_projection_state(&owner), before);
    let ordinary = owner
        .detach_fragment_root_batch_for_test(&domain.lease, &[root])
        .result
        .unwrap();
    assert_eq!(ordinary.report.copied_objects, 65);
    assert_eq!(owner_projection_state(&owner), before);
}

#[test]
fn production_b5_root_batch_detaches_without_source_authority() {
    let domain = Domain::new();
    let fixture_fragments = HamtFragmentDomain::new(&domain.vm);
    let source = RegionSetOwner::build_empty(&domain.lease).unwrap();
    let (fixture, fixture_probe) = fixture_fragments.sealed_two_root_alias_graph();
    let transit = source
        .prepare_fragment_heap_copy_transit(&domain.lease, fixture)
        .unwrap();
    let installed = source
        .install_fragment_copy(&domain.lease, Box::new([]), transit)
        .unwrap_or_else(|_| panic!("source fixture must install"));
    assert!(fixture_probe.upgrade().is_none());
    let mut source_owner = installed.owner;
    let mut source_roots = installed.exported_roots;
    let source_before = owner_projection_state(&source_owner);
    let source_identity = source_owner.root_scan_identity(&domain.lease).unwrap();
    for root in source_roots.iter().copied() {
        source_owner
            .shallow_validate_root_word(&source_identity, root)
            .unwrap();
    }

    let lifecycle_before_detach = domain.lease.fragment_lifecycle_snapshot_for_test();
    let detached = source_owner
        .detach_fragment_root_batch_for_test(&domain.lease, &source_roots)
        .result
        .unwrap();
    let lifecycle_with_detached = domain.lease.fragment_lifecycle_snapshot_for_test();
    assert_eq!(detached.report.source_projection_plan_capacity, 0);
    assert_eq!(detached.report.source_projection_requested_bytes, 0);
    assert_eq!(detached.report.exported_roots, 2);
    assert_eq!(detached.report.copied_objects, 2);
    assert_eq!(detached.report.segment_live_words, 4);
    assert_eq!(detached.report.manifest_leases, 0);
    assert_eq!(detached.report.structural.seal_attempts, 1);
    assert_eq!(detached.report.structural.seal_successes, 1);
    assert_eq!(detached.report.structural.segments_checked, 1);
    assert_eq!(detached.report.structural.roots_checked, 2);
    assert_eq!(detached.report.structural.objects_indexed, 2);
    assert_eq!(detached.report.structural.segment_live_words, 4);
    assert_eq!(
        detached
            .report
            .structural
            .retained_temporary_requested_bytes,
        0
    );
    assert_eq!(detached.report.traversal_work_peak_len, 1);
    assert!(
        detached.report.planner_vec_payload_requested_bytes_peak
            >= detached.report.structural.segment_capacity_requested_bytes as usize
    );
    assert!(detached.report.retained_structural_requested_bytes > 0);
    assert!(detached.report.retained_structural_requested_allocations > 0);
    assert_eq!(
        lifecycle_with_detached.builds,
        lifecycle_before_detach.builds + 1
    );
    assert_eq!(
        lifecycle_with_detached.seals,
        lifecycle_before_detach.seals + 1
    );
    assert_eq!(
        lifecycle_with_detached.live_registrations,
        lifecycle_before_detach.live_registrations + 1
    );
    assert_eq!(
        lifecycle_with_detached.live_backing_requested_bytes,
        lifecycle_before_detach.live_backing_requested_bytes
            + detached.report.retained_structural_requested_bytes
    );
    assert_eq!(
        lifecycle_with_detached.live_backing_requested_allocations,
        lifecycle_before_detach.live_backing_requested_allocations
            + detached.report.retained_structural_requested_allocations
    );
    assert_eq!(
        lifecycle_with_detached.live_manifest_requested_bytes,
        lifecycle_before_detach.live_manifest_requested_bytes
            + detached.report.retained_manifest_requested_bytes
    );
    assert_eq!(
        lifecycle_with_detached.live_manifest_requested_allocations,
        lifecycle_before_detach.live_manifest_requested_allocations
            + detached.report.retained_manifest_requested_allocations
    );
    assert_eq!(
        lifecycle_with_detached.live_manifest_retained_binary_bytes,
        lifecycle_before_detach.live_manifest_retained_binary_bytes
            + detached.report.retained_manifest_binary_bytes
    );
    assert_eq!(owner_projection_state(&source_owner), source_before);
    for root in source_roots.iter().copied() {
        source_owner
            .shallow_validate_root_word(&source_identity, root)
            .unwrap();
    }
    let stale_source_roots = source_roots.clone();
    source_owner
        .compact_stopped_roots(
            &domain.lease,
            RegionSetCollectionKind::Full,
            &mut source_roots,
        )
        .unwrap();
    let collected_identity = source_owner.root_scan_identity(&domain.lease).unwrap();
    for root in source_roots.iter().copied() {
        source_owner
            .shallow_validate_root_word(&collected_identity, root)
            .unwrap();
    }
    for stale in stale_source_roots.iter().copied() {
        assert!(
            source_owner
                .shallow_validate_root_word(&collected_identity, stale)
                .is_err(),
            "source collection must rewrite every direct root after detach"
        );
    }
    assert!(matches!(
        source_owner
            .detach_fragment_root_batch_for_test(&domain.lease, &stale_source_roots)
            .result,
        Err(RegionSetFragmentDetachRejection::Root { .. })
    ));
    let collected_source = LiveB5Source::open(&source_owner).unwrap();
    let DecodedExecutionWord::Direct(tuple) = source_roots[0].decode().unwrap() else {
        panic!("collected source payload must remain a tuple")
    };
    let (tuple_space, tuple_index, _) = collected_source
        .direct_coordinate(tuple, RelocationWordLocation::Root(0))
        .unwrap();
    assert_eq!(
        collected_source
            .word(tuple_space, tuple_index + 1)
            .unwrap()
            .decode_execution()
            .unwrap(),
        source_roots[1]
    );
    source_owner.close();

    let mut receiver = RegionSetOwner::build_empty(&domain.lease).unwrap();
    let received = receiver
        .install_fragment_root_batch(
            &domain.lease,
            Box::new([]),
            detached.fragment,
            2,
            RegionSetFragmentInstallVHeapBase::default(),
        )
        .unwrap();
    let lifecycle_after_import = domain.lease.fragment_lifecycle_snapshot_for_test();
    assert_eq!(
        lifecycle_after_import.live_registrations,
        lifecycle_before_detach.live_registrations
    );
    assert_eq!(
        lifecycle_after_import.live_backing_requested_bytes,
        lifecycle_before_detach.live_backing_requested_bytes
    );
    assert_eq!(
        lifecycle_after_import.live_backing_requested_allocations,
        lifecycle_before_detach.live_backing_requested_allocations
    );
    assert_eq!(
        lifecycle_after_import.live_manifest_requested_bytes,
        lifecycle_before_detach.live_manifest_requested_bytes
    );
    assert_eq!(
        lifecycle_after_import.live_manifest_requested_allocations,
        lifecycle_before_detach.live_manifest_requested_allocations
    );
    assert_eq!(
        lifecycle_after_import.live_manifest_retained_binary_bytes,
        lifecycle_before_detach.live_manifest_retained_binary_bytes
    );
    assert_eq!(
        lifecycle_after_import.retirements,
        lifecycle_before_detach.retirements + 1
    );
    assert_eq!(received.exported_roots.len(), 2);
    let source = LiveB5Source::open(&receiver).unwrap();
    let DecodedExecutionWord::Direct(tuple) = received.exported_roots[0].decode().unwrap() else {
        panic!("detached payload root must remain a tuple")
    };
    let (space, index, kind) = source
        .direct_coordinate(tuple, RelocationWordLocation::Root(0))
        .unwrap();
    assert_eq!(kind, DirectKind::Boxed);
    assert_eq!(
        source
            .word(space, index + 1)
            .unwrap()
            .decode_execution()
            .unwrap(),
        received.exported_roots[1],
        "one detached root batch must preserve cross-root alias identity"
    );
    let DecodedExecutionWord::Direct(cons) = received.exported_roots[1].decode().unwrap() else {
        panic!("detached alias root must remain a cons")
    };
    let (cons_space, cons_index, cons_kind) = source
        .direct_coordinate(cons, RelocationWordLocation::Root(1))
        .unwrap();
    assert_eq!(cons_kind, DirectKind::Cons);
    assert_eq!(
        source
            .word(cons_space, cons_index)
            .unwrap()
            .decode_execution()
            .unwrap(),
        ExecutionWord::small(29).unwrap()
    );
    assert_eq!(
        source
            .word(cons_space, cons_index + 1)
            .unwrap()
            .decode_execution()
            .unwrap(),
        ExecutionWord::nil()
    );
    assert_eq!(stale_source_roots.len(), received.exported_roots.len());
    receiver.close();
}

#[test]
fn production_b5_inverse_detach_round_trips_every_descriptor_family() {
    let domain = Domain::new();
    let fixtures = HamtFragmentDomain::new(&domain.vm);

    let (numeric, roots) =
        inverse_detach_round_trip(&domain, fixtures.sealed_alias_numeric_graph());
    assert_eq!(roots.len(), 5);
    assert_eq!(roots[0], roots[1]);
    assert!(matches!(
        roots[3].decode().unwrap(),
        DecodedExecutionWord::Direct(_)
    ));
    assert!(matches!(
        roots[4].decode().unwrap(),
        DecodedExecutionWord::External(_)
    ));
    numeric
        .with_owner_term_ref(roots[3], |term| {
            assert_eq!(
                term.exact_f64().unwrap().unwrap().to_bits(),
                (-0.0_f64).to_bits()
            );
        })
        .unwrap();
    match numeric
        .project_descriptor(
            numeric
                .descriptor_reference(NonZeroU32::new(1).unwrap())
                .unwrap(),
        )
        .unwrap()
    {
        ResidentDescriptorView::BigInt(value) => {
            assert_eq!(value.sign, ResidentBigIntSign::Negative);
            assert_eq!(value.limbs.as_ref(), &[9, 1]);
        }
        _ => panic!("the round-trip must preserve BigInt descriptor kind"),
    }
    numeric.close();

    let (local_identity, roots) =
        inverse_detach_round_trip(&domain, fixtures.sealed_local_identity_graph());
    assert_eq!(roots.len(), 6);
    assert_eq!(roots[0], roots[1]);
    assert_resident_ref(
        &local_identity,
        roots[2],
        &Ref::from_internal(
            domain.vm.clone(),
            &[(1 << 18) - 1, (1 << 16) | (1 << 17), u32::MAX, 0x43, 0],
        ),
    );
    assert_resident_port(
        &local_identity,
        roots[3],
        &domain.vm.mint_port((1 << 60) - 1).unwrap(),
    );
    assert_resident_pid(
        &local_identity,
        roots[4],
        &domain.vm.mint_pid((1 << 28) - 1, u32::MAX).unwrap(),
    );
    local_identity.close();

    let (external_fragment, probe, lease, node, creation) =
        fixtures.sealed_external_identity_graph();
    let (external_identity, roots) = inverse_detach_round_trip(&domain, external_fragment);
    assert!(probe.upgrade().is_none());
    assert_eq!(roots[0], roots[1]);
    for root in &roots[2..] {
        let DecodedExecutionWord::External(reference) = root.decode().unwrap() else {
            panic!("external identities remain resident descriptors");
        };
        match external_identity
            .project_descriptor(
                external_identity
                    .descriptor_reference(NonZeroU32::new(reference.owner_slot()).unwrap())
                    .unwrap(),
            )
            .unwrap()
        {
            ResidentDescriptorView::Ref(value) => {
                assert_eq!(value.identity.node_atom().as_str(), node.as_str());
                assert_eq!(value.identity.creation(), creation);
            }
            ResidentDescriptorView::Port(value) => {
                assert_eq!(value.identity.node_atom().as_str(), node.as_str());
                assert_eq!(value.identity.creation(), creation);
            }
            ResidentDescriptorView::Pid(value) => {
                assert_eq!(value.identity.node_atom().as_str(), node.as_str());
                assert_eq!(value.identity.creation(), creation);
            }
            _ => panic!("the external identity descriptor kind is closed"),
        }
    }
    drop(lease);
    external_identity.close();

    let (fun_fragment, fun_probe) = fixtures.sealed_fun_with_aliased_tuple();
    let (fun_owner, roots) = inverse_detach_round_trip(&domain, fun_fragment);
    assert!(fun_probe.upgrade().is_none());
    assert_eq!(roots.len(), 2);
    let local = fun_owner
        .project_fun_descriptor(root_descriptor_reference(&fun_owner, roots[0]))
        .unwrap();
    assert_eq!(local.kind, FunKind::Local);
    assert_eq!(local.environment[0], local.environment[1]);
    let external = fun_owner
        .project_fun_descriptor(root_descriptor_reference(&fun_owner, roots[1]))
        .unwrap();
    assert_eq!(external.kind, FunKind::External);
    assert!(external.environment.is_empty());
    fun_owner.close();

    let (flat_fragment, flat_probe) = fixtures.sealed_flat_map(&[(3, 5), (7, 11)]);
    let (flat_owner, roots) = inverse_detach_round_trip(&domain, flat_fragment);
    assert!(flat_probe.upgrade().is_none());
    assert!(matches!(
        roots[0].decode().unwrap(),
        DecodedExecutionWord::Direct(_)
    ));
    assert_eq!(
        resident_map_pairs(&flat_owner, roots[0]),
        vec![
            (
                ExecutionWord::small(3).unwrap(),
                ExecutionWord::small(5).unwrap(),
            ),
            (
                ExecutionWord::small(7).unwrap(),
                ExecutionWord::small(11).unwrap(),
            ),
        ]
    );
    flat_owner.close();

    let (record_owner, roots) =
        inverse_detach_round_trip(&domain, fixtures.sealed_native_record_graph());
    assert_eq!(roots.len(), 4);
    assert_eq!(roots[0], roots[1]);
    match record_owner
        .project_descriptor(root_descriptor_reference(&record_owner, roots[0]))
        .unwrap()
    {
        ResidentDescriptorView::NativeRecord(record) => {
            with_native_record_definition(&record_owner, record, |definition| {
                assert!(definition.is_exported());
                assert_eq!(record.field_count(), 3);
                assert_eq!(
                    record.values()[definition.value_index(0).unwrap()],
                    record.values()[definition.value_index(2).unwrap()]
                );
            });
        }
        _ => panic!("the round-trip must preserve NativeRecord descriptor kind"),
    }
    record_owner.close();

    let (resource_ref, close_calls, drops) = resource_fixture(None);
    let resource_alias = resource_ref.clone();
    let (resource_owner, roots) =
        inverse_detach_round_trip(&domain, fixtures.sealed_resource(resource_ref, 2));
    assert_eq!(roots[0], roots[1]);
    match resource_owner
        .project_descriptor(root_descriptor_reference(&resource_owner, roots[0]))
        .unwrap()
    {
        ResidentDescriptorView::Resource(resource) => {
            assert!(resource.resource.ptr_eq(&resource_alias));
        }
        _ => panic!("the round-trip must preserve Resource owner identity"),
    }
    resource_owner.close();
    assert_eq!(close_calls.load(Ordering::SeqCst), 0);
    assert_eq!(drops.load(Ordering::SeqCst), 0);
    drop(resource_alias);
    assert_eq!(drops.load(Ordering::SeqCst), 1);

    let magic_identity = domain.vm.mint_ref([149, 151, 157]).unwrap();
    let (magic_payload, saves, magic_drops) = tracked_magic_payload(None);
    let (magic_owner, roots) = inverse_detach_round_trip(
        &domain,
        fixtures.sealed_magic(magic_identity.clone(), magic_payload, 2),
    );
    assert_eq!(roots[0], roots[1]);
    match magic_owner
        .project_descriptor(root_descriptor_reference(&magic_owner, roots[0]))
        .unwrap()
    {
        ResidentDescriptorView::MagicRef(magic) => {
            assert_eq!(magic.identity, magic_identity);
        }
        _ => panic!("the round-trip must preserve MagicRef identity"),
    }
    assert_eq!(saves.load(Ordering::SeqCst), 0);
    assert_eq!(magic_drops.load(Ordering::SeqCst), 0);
    magic_owner.close();
    assert_eq!(magic_drops.load(Ordering::SeqCst), 1);
}

#[test]
fn owned_visitor_walks_nested_alias_numeric_graphs_without_source_authority() {
    let domain = Domain::new();
    let fixtures = HamtFragmentDomain::new(&domain.vm);
    let roots = fixtures
        .sealed_alias_numeric_graph()
        .into_owned_roots()
        .unwrap();
    let mut summary = OwnedVisitSummary::default();
    for term in roots.into_terms() {
        term.visit_consuming(&mut summary)
            .unwrap_or_else(|_| panic!("the sealed graph must visit"));
    }
    assert_eq!(summary.tuples, 2);
    assert_eq!(summary.conses, 5);
    assert_eq!(summary.smalls, 5);
    assert_eq!(summary.nils, 5);
    assert_eq!(summary.floats, 3);
    assert_eq!(summary.bigints, 1);
    assert_eq!(summary.ends, 7);
}

#[test]
fn owned_visitor_rejects_resource_and_saves_magic_reference_once() {
    let domain = Domain::new();
    let fixtures = HamtFragmentDomain::new(&domain.vm);
    let (resource, close_calls, resource_drops) = resource_fixture(None);
    let mut resource_terms = fixtures
        .sealed_resource(resource, 1)
        .into_owned_roots()
        .unwrap()
        .into_terms();
    let resource = resource_terms.next().unwrap();
    drop(resource_terms);
    let mut resource_visitor = OwnedVisitSummary::default();
    assert!(matches!(
        resource.visit_consuming(&mut resource_visitor),
        Err(OwnedTermVisitFailure::Resource)
    ));
    assert_eq!(close_calls.load(Ordering::SeqCst), 0);
    assert_eq!(resource_drops.load(Ordering::SeqCst), 1);

    let identity = domain.vm.mint_ref([163, 167, 173]).unwrap();
    let (payload, saves, magic_drops) = tracked_magic_payload(None);
    let mut magic_terms = fixtures
        .sealed_magic(identity, payload, 1)
        .into_owned_roots()
        .unwrap()
        .into_terms();
    let magic = magic_terms.next().unwrap();
    drop(magic_terms);
    let mut magic_visitor = OwnedVisitSummary::default();
    magic
        .visit_consuming(&mut magic_visitor)
        .unwrap_or_else(|_| panic!("MagicRef must visit as a reference"));
    assert_eq!(magic_visitor.references, 1);
    assert_eq!(saves.load(Ordering::SeqCst), 1);
    assert_eq!(magic_drops.load(Ordering::SeqCst), 1);
}

#[test]
fn production_b5_binary_detach_preserves_qualified_slot_aliasing_and_rollback() {
    let domain = Domain::new();
    let mut fixture = binary_graph_fixture(&domain);
    let young_binary = fixture
        .owner
        .direct_execution_word_for_test(
            DirectSpace::Young,
            fixture.young_binary_index,
            DirectKind::Boxed,
        )
        .unwrap();
    let young_bit_binary = fixture
        .owner
        .direct_execution_word_for_test(
            DirectSpace::Young,
            fixture.young_bit_binary_index,
            DirectKind::Boxed,
        )
        .unwrap();
    let old_binary = fixture
        .owner
        .direct_execution_word_for_test(
            DirectSpace::Old,
            fixture.old_binary_index,
            DirectKind::Boxed,
        )
        .unwrap();
    let source_before = owner_projection_state(&fixture.owner);
    assert_eq!(Arc::strong_count(&fixture.payload), 3);
    assert_eq!(
        fixture
            .owner
            .detach_fragment_root_batch_for_test(&domain.lease, &[external_word(3)])
            .result
            .unwrap_err(),
        RegionSetFragmentDetachRejection::UnsupportedFamily(TermFamily::MatchContext,)
    );
    assert_eq!(owner_projection_state(&fixture.owner), source_before);

    for (fault, expected) in [
        (
            RegionSetFragmentDetachFaultPoint::BinaryCarrierIndexAllocation,
            RegionSetFragmentDetachRejection::AllocationFailure,
        ),
        (
            RegionSetFragmentDetachFaultPoint::ManifestPlanAllocation,
            RegionSetFragmentDetachRejection::AllocationFailure,
        ),
        (
            RegionSetFragmentDetachFaultPoint::AfterManifestOwnerClone(1),
            RegionSetFragmentDetachRejection::AllocationFailure,
        ),
        (
            RegionSetFragmentDetachFaultPoint::LifecycleManifestAllocation,
            RegionSetFragmentDetachRejection::Fragment(FragmentBuildRejection::ManifestStorage),
        ),
        (
            RegionSetFragmentDetachFaultPoint::LifecycleAfterJoin,
            RegionSetFragmentDetachRejection::Fragment(FragmentBuildRejection::DomainClosed),
        ),
        (
            RegionSetFragmentDetachFaultPoint::LifecycleSealPublication,
            RegionSetFragmentDetachRejection::Fragment(FragmentBuildRejection::VmTerminal),
        ),
    ] {
        let lifecycle_before = domain.lease.fragment_lifecycle_snapshot_for_test();
        assert_eq!(
            fixture
                .owner
                .detach_fragment_root_batch_with_fault(
                    &domain.lease,
                    &[young_binary, old_binary],
                    fault,
                )
                .unwrap_err(),
            expected
        );
        assert_eq!(owner_projection_state(&fixture.owner), source_before);
        assert_eq!(Arc::strong_count(&fixture.payload), 3);
        let lifecycle_after = domain.lease.fragment_lifecycle_snapshot_for_test();
        assert_eq!(
            lifecycle_after.live_backing_requested_bytes,
            lifecycle_before.live_backing_requested_bytes
        );
        assert_eq!(
            lifecycle_after.live_backing_requested_allocations,
            lifecycle_before.live_backing_requested_allocations
        );
        assert_eq!(
            lifecycle_after.live_manifest_requested_bytes,
            lifecycle_before.live_manifest_requested_bytes
        );
        assert_eq!(
            lifecycle_after.live_manifest_requested_allocations,
            lifecycle_before.live_manifest_requested_allocations
        );
        assert_eq!(
            lifecycle_after.live_manifest_retained_binary_bytes,
            lifecycle_before.live_manifest_retained_binary_bytes
        );
    }

    let lifecycle_before = domain.lease.fragment_lifecycle_snapshot_for_test();
    let detached = fixture
        .owner
        .detach_fragment_root_batch_for_test(
            &domain.lease,
            &[young_binary, young_bit_binary, young_binary],
        )
        .result
        .unwrap();
    assert_eq!(detached.report.exported_roots, 3);
    assert_eq!(detached.report.copied_objects, 2);
    assert_eq!(detached.report.manifest_leases, 1);
    assert!(detached.report.binary_carrier_index_capacity >= 1);
    assert_eq!(detached.report.binary_manifest_plan_capacity, 1);
    assert!(detached.report.retained_structural_requested_bytes > 0);
    assert!(detached.report.retained_manifest_requested_bytes > 0);
    assert!(detached.report.retained_manifest_requested_allocations > 0);
    assert_eq!(
        detached.report.retained_manifest_binary_bytes,
        u64::try_from(fixture.payload.len()).unwrap()
    );
    assert_eq!(Arc::strong_count(&fixture.payload), 4);
    let lifecycle_detached = domain.lease.fragment_lifecycle_snapshot_for_test();
    assert_eq!(lifecycle_detached.builds, lifecycle_before.builds + 1);
    assert_eq!(lifecycle_detached.seals, lifecycle_before.seals + 1);
    assert_eq!(
        lifecycle_detached.live_backing_requested_bytes,
        lifecycle_before.live_backing_requested_bytes
            + detached.report.retained_structural_requested_bytes
    );
    assert_eq!(
        lifecycle_detached.live_backing_requested_allocations,
        lifecycle_before.live_backing_requested_allocations
            + detached.report.retained_structural_requested_allocations
    );
    assert_eq!(
        lifecycle_detached.live_manifest_requested_bytes,
        lifecycle_before.live_manifest_requested_bytes
            + detached.report.retained_manifest_requested_bytes
    );
    assert_eq!(
        lifecycle_detached.live_manifest_requested_allocations,
        lifecycle_before.live_manifest_requested_allocations
            + detached.report.retained_manifest_requested_allocations
    );
    assert_eq!(
        lifecycle_detached.live_manifest_retained_binary_bytes,
        lifecycle_before.live_manifest_retained_binary_bytes
            + detached.report.retained_manifest_binary_bytes
    );
    let stale_source_roots = [young_binary, young_bit_binary, young_binary];
    let mut collected_source_roots = stale_source_roots.to_vec();
    fixture
        .owner
        .compact_stopped_roots(
            &domain.lease,
            RegionSetCollectionKind::Full,
            &mut collected_source_roots,
        )
        .unwrap();
    assert_eq!(
        fixture
            .owner
            .scan_binary_vheap(&collected_source_roots)
            .unwrap(),
        B5BinaryVHeapScan {
            young_words: 128,
            young_leases: 1,
            ..Default::default()
        }
    );
    let collected_identity = fixture.owner.root_scan_identity(&domain.lease).unwrap();
    for root in collected_source_roots {
        fixture
            .owner
            .shallow_validate_root_word(&collected_identity, root)
            .unwrap();
    }
    for stale in stale_source_roots {
        assert!(
            fixture
                .owner
                .shallow_validate_root_word(&collected_identity, stale)
                .is_err()
        );
    }
    assert_eq!(Arc::strong_count(&fixture.payload), 3);
    fixture.owner.close();
    assert_eq!(Arc::strong_count(&fixture.payload), 2);

    let mut receiver = RegionSetOwner::build_empty(&domain.lease).unwrap();
    let installed = receiver
        .install_fragment_root_batch(
            &domain.lease,
            Box::new([]),
            detached.fragment,
            3,
            RegionSetFragmentInstallVHeapBase::default(),
        )
        .unwrap();
    assert_eq!(installed.exported_roots[0], installed.exported_roots[2]);
    assert_ne!(installed.exported_roots[0], installed.exported_roots[1]);
    let installed_source = LiveB5Source::open(&receiver).unwrap();
    let installed_windows = installed
        .exported_roots
        .iter()
        .take(2)
        .enumerate()
        .map(|(root_index, word)| {
            let DecodedExecutionWord::Direct(reference) = word.decode().unwrap() else {
                panic!("installed binary window must be direct")
            };
            let (space, index, _) = installed_source
                .direct_coordinate(reference, RelocationWordLocation::Root(root_index))
                .unwrap();
            let header = match installed_source
                .word(space, index)
                .unwrap()
                .decode_control()
                .unwrap()
            {
                ObjectStorageControl::Header(header) => header,
                _ => panic!("installed binary window must retain its header"),
            };
            let window = installed_source
                .validate_binary_window(space, index, header)
                .unwrap();
            (
                window.lease.unwrap().slot_index,
                window.bit_len,
                window.bit_start,
            )
        })
        .collect::<Vec<_>>();
    assert_eq!(installed_windows, [(0, 1024, Some(0)), (0, 701, Some(3))]);
    assert_eq!(
        receiver
            .scan_binary_vheap(&installed.exported_roots)
            .unwrap(),
        B5BinaryVHeapScan {
            young_words: 128,
            young_leases: 1,
            ..Default::default()
        }
    );
    assert_eq!(Arc::strong_count(&fixture.payload), 2);
    receiver.close();
    assert_eq!(Arc::strong_count(&fixture.payload), 1);
    let lifecycle_retired = domain.lease.fragment_lifecycle_snapshot_for_test();
    assert_eq!(
        lifecycle_retired.live_backing_requested_bytes,
        lifecycle_before.live_backing_requested_bytes
    );
    assert_eq!(
        lifecycle_retired.live_manifest_requested_bytes,
        lifecycle_before.live_manifest_requested_bytes
    );
    assert_eq!(
        lifecycle_retired.live_manifest_retained_binary_bytes,
        lifecycle_before.live_manifest_retained_binary_bytes
    );

    let mut rollback = binary_graph_fixture(&domain);
    let rollback_binary = rollback
        .owner
        .direct_execution_word_for_test(
            DirectSpace::Young,
            rollback.young_binary_index,
            DirectKind::Boxed,
        )
        .unwrap();
    let rollback_alias = rollback
        .owner
        .direct_execution_word_for_test(
            DirectSpace::Young,
            rollback.young_bit_binary_index,
            DirectKind::Boxed,
        )
        .unwrap();
    let rollback_lifecycle_before = domain.lease.fragment_lifecycle_snapshot_for_test();
    let detached = rollback
        .owner
        .detach_fragment_root_batch_for_test(&domain.lease, &[rollback_binary, rollback_alias])
        .result
        .unwrap();
    assert_eq!(Arc::strong_count(&rollback.payload), 4);
    rollback.owner.close();
    assert_eq!(Arc::strong_count(&rollback.payload), 2);
    let mut rollback_receiver = RegionSetOwner::build_empty(&domain.lease).unwrap();
    let rollback_receiver_before = owner_projection_state(&rollback_receiver);
    let failure = rollback_receiver
        .install_fragment_root_batch_with_fault(
            &domain.lease,
            Box::new([]),
            detached.fragment,
            2,
            RegionSetFragmentInstallVHeapBase::default(),
            FragmentHeapCopyFaultPoint::AfterCandidateValidation,
        )
        .unwrap_err();
    assert_eq!(
        failure.rejection,
        RegionSetFragmentInstallRejection::PreparationPanicked
    );
    assert!(!failure.retirement_incident);
    assert_eq!(
        owner_projection_state(&rollback_receiver),
        rollback_receiver_before
    );
    assert_eq!(Arc::strong_count(&rollback.payload), 1);
    let rollback_lifecycle_after = domain.lease.fragment_lifecycle_snapshot_for_test();
    assert_eq!(
        rollback_lifecycle_after.live_backing_requested_bytes,
        rollback_lifecycle_before.live_backing_requested_bytes
    );
    assert_eq!(
        rollback_lifecycle_after.live_manifest_requested_bytes,
        rollback_lifecycle_before.live_manifest_requested_bytes
    );
    assert_eq!(
        rollback_lifecycle_after.live_manifest_retained_binary_bytes,
        rollback_lifecycle_before.live_manifest_retained_binary_bytes
    );
    rollback_receiver.close();

    let mut distinct = binary_graph_fixture(&domain);
    let young = distinct
        .owner
        .direct_execution_word_for_test(
            DirectSpace::Young,
            distinct.young_binary_index,
            DirectKind::Boxed,
        )
        .unwrap();
    let old = distinct
        .owner
        .direct_execution_word_for_test(
            DirectSpace::Old,
            distinct.old_binary_index,
            DirectKind::Boxed,
        )
        .unwrap();
    let detached = distinct
        .owner
        .detach_fragment_root_batch_for_test(&domain.lease, &[young, old])
        .result
        .unwrap();
    assert_eq!(detached.report.manifest_leases, 2);
    assert_eq!(detached.report.binary_manifest_plan_capacity, 2);
    distinct.owner.close();
    let mut receiver = RegionSetOwner::build_empty(&domain.lease).unwrap();
    let installed = receiver
        .install_fragment_root_batch(
            &domain.lease,
            Box::new([]),
            detached.fragment,
            2,
            RegionSetFragmentInstallVHeapBase::default(),
        )
        .unwrap();
    assert_eq!(
        receiver
            .scan_binary_vheap(&installed.exported_roots)
            .unwrap(),
        B5BinaryVHeapScan {
            young_words: 256,
            young_leases: 2,
            ..Default::default()
        }
    );
    let projection = owner_projection_state(&receiver);
    assert_eq!(
        projection
            .descriptors
            .iter()
            .filter(|descriptor| matches!(
                descriptor,
                DescriptorProjectionState::BinaryLease { .. }
            ))
            .count(),
        2
    );
    receiver.close();
    assert_eq!(Arc::strong_count(&distinct.payload), 1);
}

#[test]
fn selected_binary_reply_excludes_unselected_manifest_owners_and_charge() {
    let domain = Domain::new();
    let mut distinct = binary_graph_fixture(&domain);
    let young = distinct
        .owner
        .direct_execution_word_for_test(
            DirectSpace::Young,
            distinct.young_binary_index,
            DirectKind::Boxed,
        )
        .unwrap();
    let old = distinct
        .owner
        .direct_execution_word_for_test(
            DirectSpace::Old,
            distinct.old_binary_index,
            DirectKind::Boxed,
        )
        .unwrap();
    let lifecycle_before = domain.lease.fragment_lifecycle_snapshot_for_test();
    let detached = distinct
        .owner
        .detach_fragment_root_batch_for_test(&domain.lease, &[young, old])
        .result
        .unwrap();
    assert_eq!(detached.report.manifest_leases, 2);
    assert_eq!(Arc::strong_count(&distinct.payload), 5);
    let selected = RegionSetDetachedMessageCommit {
        fragment: Some(detached.fragment),
        report: Some(detached.report),
        payload: RegionSetDetachedMessageRole::FragmentRoot(1),
        live_label: None,
        io_reply: Some(RegionSetDetachedIoReply {
            reply_as: domain.vm.mint_ref([31, 37, 41]).unwrap(),
            body: RegionSetDetachedMessageRole::FragmentRoot(0),
            positive_integer: false,
        }),
    }
    .into_selected_reply()
    .unwrap();
    distinct.owner.close();
    assert_eq!(Arc::strong_count(&distinct.payload), 3);
    let (_, detached, positive_integer, report) = selected;
    assert!(!positive_integer);
    assert_eq!(report.unwrap().manifest_leases, 2);

    let mut receiver = RegionSetOwner::build_empty(&domain.lease).unwrap();
    let installed = receiver
        .install_detached_term(
            &domain.lease,
            Box::new([]),
            detached,
            RegionSetFragmentInstallVHeapBase::default(),
        )
        .unwrap();
    assert_eq!(installed.report.exported_roots, 1);
    assert_eq!(installed.report.imported_young_binary_words, 128);
    assert_eq!(installed.report.imported_young_binary_leases, 1);
    assert_eq!(
        receiver
            .scan_binary_vheap(&[installed.exported_root])
            .unwrap(),
        B5BinaryVHeapScan {
            young_words: 128,
            young_leases: 1,
            ..Default::default()
        }
    );
    assert_eq!(Arc::strong_count(&distinct.payload), 2);
    receiver.close();
    assert_eq!(Arc::strong_count(&distinct.payload), 1);
    let lifecycle_after = domain.lease.fragment_lifecycle_snapshot_for_test();
    assert_eq!(
        lifecycle_after.live_backing_requested_bytes,
        lifecycle_before.live_backing_requested_bytes
    );
    assert_eq!(
        lifecycle_after.live_manifest_requested_bytes,
        lifecycle_before.live_manifest_requested_bytes
    );
    assert_eq!(
        lifecycle_after.live_manifest_retained_binary_bytes,
        lifecycle_before.live_manifest_retained_binary_bytes
    );
    assert_eq!(
        lifecycle_after.retirements,
        lifecycle_before.retirements + 1
    );

    let mut alias = binary_graph_fixture(&domain);
    let carrier = alias
        .owner
        .direct_execution_word_for_test(
            DirectSpace::Young,
            alias.young_binary_index,
            DirectKind::Boxed,
        )
        .unwrap();
    let alias_window = alias
        .owner
        .direct_execution_word_for_test(
            DirectSpace::Young,
            alias.young_bit_binary_index,
            DirectKind::Boxed,
        )
        .unwrap();
    let detached = alias
        .owner
        .detach_fragment_root_batch_for_test(&domain.lease, &[carrier, alias_window])
        .result
        .unwrap();
    assert_eq!(detached.report.manifest_leases, 1);
    assert_eq!(Arc::strong_count(&alias.payload), 4);
    let selected = RegionSetDetachedMessageCommit {
        fragment: Some(detached.fragment),
        report: Some(detached.report),
        payload: RegionSetDetachedMessageRole::FragmentRoot(0),
        live_label: None,
        io_reply: Some(RegionSetDetachedIoReply {
            reply_as: domain.vm.mint_ref([43, 47, 53]).unwrap(),
            body: RegionSetDetachedMessageRole::FragmentRoot(1),
            positive_integer: false,
        }),
    }
    .into_selected_reply()
    .unwrap();
    alias.owner.close();
    assert_eq!(Arc::strong_count(&alias.payload), 2);
    let (_, detached, positive_integer, _) = selected;
    assert!(!positive_integer);
    let mut receiver = RegionSetOwner::build_empty(&domain.lease).unwrap();
    let installed = receiver
        .install_detached_term(
            &domain.lease,
            Box::new([]),
            detached,
            RegionSetFragmentInstallVHeapBase::default(),
        )
        .unwrap();
    assert_eq!(installed.report.imported_young_binary_words, 128);
    assert_eq!(installed.report.imported_young_binary_leases, 1);
    let source = LiveB5Source::open(&receiver).unwrap();
    let DecodedExecutionWord::Direct(reference) = installed.exported_root.decode().unwrap() else {
        panic!("selected alias reply must install as one direct binary window")
    };
    let (space, index, _) = source
        .direct_coordinate(reference, RelocationWordLocation::Root(0))
        .unwrap();
    let ObjectStorageControl::Header(header) =
        source.word(space, index).unwrap().decode_control().unwrap()
    else {
        panic!("selected alias reply must retain its header")
    };
    let window = source.validate_binary_window(space, index, header).unwrap();
    assert_eq!(window.bit_start, Some(3));
    assert_eq!(window.bit_len, 701);
    assert_eq!(Arc::strong_count(&alias.payload), 2);
    receiver.close();
    assert_eq!(Arc::strong_count(&alias.payload), 1);

    let mut rollback = binary_graph_fixture(&domain);
    let selected_binary = rollback
        .owner
        .direct_execution_word_for_test(
            DirectSpace::Young,
            rollback.young_binary_index,
            DirectKind::Boxed,
        )
        .unwrap();
    let unselected_binary = rollback
        .owner
        .direct_execution_word_for_test(
            DirectSpace::Old,
            rollback.old_binary_index,
            DirectKind::Boxed,
        )
        .unwrap();
    let lifecycle_before = domain.lease.fragment_lifecycle_snapshot_for_test();
    let detached = rollback
        .owner
        .detach_fragment_root_batch_for_test(&domain.lease, &[selected_binary, unselected_binary])
        .result
        .unwrap();
    let selected = RegionSetDetachedMessageCommit {
        fragment: Some(detached.fragment),
        report: Some(detached.report),
        payload: RegionSetDetachedMessageRole::FragmentRoot(1),
        live_label: None,
        io_reply: Some(RegionSetDetachedIoReply {
            reply_as: domain.vm.mint_ref([59, 61, 67]).unwrap(),
            body: RegionSetDetachedMessageRole::FragmentRoot(0),
            positive_integer: false,
        }),
    }
    .into_selected_reply()
    .unwrap();
    rollback.owner.close();
    assert_eq!(Arc::strong_count(&rollback.payload), 3);
    let (_, detached, positive_integer, _) = selected;
    assert!(!positive_integer);
    let DetachedTermStorage::UniqueFragmentRoot(selected) = detached.into_storage() else {
        panic!("the selected binary reply must retain its unique Fragment")
    };
    let mut receiver = RegionSetOwner::build_empty(&domain.lease).unwrap();
    let receiver_before = owner_projection_state(&receiver);
    let transit = receiver
        .prepare_selected_fragment_heap_copy_transit(&domain.lease, selected)
        .unwrap();
    let failure = receiver
        .install_fragment_transit_inner(
            &domain.lease,
            Box::new([]),
            transit,
            1,
            RegionSetFragmentInstallVHeapBase::default(),
            None,
            None,
            FragmentHeapCopyFaultSelector::selected(
                FragmentHeapCopyFaultPoint::AfterCandidateValidation,
            ),
        )
        .unwrap_err();
    assert_eq!(
        failure.rejection,
        RegionSetFragmentInstallRejection::PreparationPanicked
    );
    assert!(!failure.retirement_incident);
    assert_eq!(owner_projection_state(&receiver), receiver_before);
    assert_eq!(Arc::strong_count(&rollback.payload), 1);
    let lifecycle_after = domain.lease.fragment_lifecycle_snapshot_for_test();
    assert_eq!(
        lifecycle_after.live_backing_requested_bytes,
        lifecycle_before.live_backing_requested_bytes
    );
    assert_eq!(
        lifecycle_after.live_manifest_requested_bytes,
        lifecycle_before.live_manifest_requested_bytes
    );
    assert_eq!(
        lifecycle_after.live_manifest_retained_binary_bytes,
        lifecycle_before.live_manifest_retained_binary_bytes
    );
    assert_eq!(
        lifecycle_after.retirements,
        lifecycle_before.retirements + 1
    );
    receiver.close();
}

#[test]
fn selected_inline_io_reply_retires_compound_fragment_before_exact_atom_install() {
    let domain = Domain::new();
    let io_reply = crate::atom_registry::intern("io_reply");
    let ok = crate::atom_registry::intern("ok");
    let mut young = direct_input(4, DirectStartShape::Boxed);
    young.words[1] = ObjectStorageWord::execution(
        ExecutionWord::atom(io_reply.index()).expect("canonical io_reply index fits"),
    );
    young.words[2] = ObjectStorageWord::execution(nil_word());
    young.words[3] = ObjectStorageWord::execution(
        ExecutionWord::atom(ok.index()).expect("canonical ok index fits"),
    );
    let reference_index =
        append_direct_object(&mut young, direct_local_ref_words(&domain, &[71, 73, 79]));
    let mut source = RegionSetOwner::build(
        &domain.lease,
        FreshB5Input {
            young,
            old: FreshDirectInput::empty(),
            resident_descriptors: Box::new([]),
            descriptor_capacity: 0,
        },
    )
    .unwrap();
    let reference = source
        .direct_execution_word_for_test(DirectSpace::Young, reference_index, DirectKind::Boxed)
        .unwrap();
    source.core.as_mut().unwrap().young.words[2] = ObjectStorageWord::execution(reference);
    let payload = source
        .direct_execution_word_for_test(DirectSpace::Young, 0, DirectKind::Boxed)
        .unwrap();
    let lifecycle_before = domain.lease.fragment_lifecycle_snapshot_for_test();
    let mut retirement = None;
    let detached_step = source.detach_process_message_root_batch(
        &domain.lease,
        payload,
        None,
        &io_reply,
        &mut retirement,
    );
    if let Some(cancellation) = retirement.take() {
        cancellation
            .retire()
            .expect("message detach cancellation retires after owner use");
    }
    let detached = detached_step.result.unwrap();
    detached
        .io_reply_as()
        .expect("the exact same-VM Internal ReplyAs is classified")
        .with_erly_parts(|_, _, ids| assert_eq!(ids, &[71, 73, 79]));
    let lifecycle_detached = domain.lease.fragment_lifecycle_snapshot_for_test();
    assert_eq!(
        lifecycle_detached.live_registrations,
        lifecycle_before.live_registrations + 1
    );
    assert_eq!(lifecycle_detached.retirements, lifecycle_before.retirements);
    source.close();

    let selected = detached.into_selected_reply().unwrap();
    let lifecycle_selected = domain.lease.fragment_lifecycle_snapshot_for_test();
    assert_eq!(
        lifecycle_selected.live_registrations,
        lifecycle_before.live_registrations
    );
    assert_eq!(
        lifecycle_selected.live_backing_requested_bytes,
        lifecycle_before.live_backing_requested_bytes
    );
    assert_eq!(
        lifecycle_selected.live_manifest_requested_bytes,
        lifecycle_before.live_manifest_requested_bytes
    );
    assert_eq!(
        lifecycle_selected.live_manifest_retained_binary_bytes,
        lifecycle_before.live_manifest_retained_binary_bytes
    );
    assert_eq!(
        lifecycle_selected.retirements,
        lifecycle_before.retirements + 1,
        "selecting an inline ReplyBody retires the compound payload Fragment exactly once"
    );
    let (_, detached, positive_integer, report) = selected;
    assert!(!positive_integer);
    assert_eq!(report.unwrap().copied_objects, 2);
    let inline = match detached.into_storage() {
        DetachedTermStorage::Inline(inline @ DetachedInlineTerm::Atom(_)) => inline,
        _ => panic!("the selected ReplyBody must retain the exact inline atom"),
    };
    let DetachedInlineTerm::Atom(atom) = &inline else {
        unreachable!("the match above admits only an atom")
    };
    assert_eq!(atom, &ok);
    let detached = DetachedTerm::from_inline(inline);

    let mut receiver = RegionSetOwner::build_empty(&domain.lease).unwrap();
    let installed = receiver
        .install_detached_term(
            &domain.lease,
            Box::new([]),
            detached,
            RegionSetFragmentInstallVHeapBase::default(),
        )
        .unwrap();
    assert_eq!(
        installed.exported_root.decode().unwrap(),
        DecodedExecutionWord::Atom(ok.index())
    );
    assert_eq!(
        domain.lease.fragment_lifecycle_snapshot_for_test(),
        lifecycle_selected,
        "exact inline installation performs no Fragment or manifest admission"
    );
    receiver.close();
}

#[test]
fn io_reply_classifier_distinguishes_positive_integer_before_detach() {
    fn classify(
        domain: &Domain,
        io_reply: &AtomIndex,
        reply: ExecutionWord,
        ids: [u32; 3],
    ) -> bool {
        let mut young = direct_input(4, DirectStartShape::Boxed);
        young.words[1] = ObjectStorageWord::execution(
            ExecutionWord::atom(io_reply.index()).expect("canonical io_reply index fits"),
        );
        young.words[2] = ObjectStorageWord::execution(nil_word());
        young.words[3] = ObjectStorageWord::execution(reply);
        let reference_index =
            append_direct_object(&mut young, direct_local_ref_words(domain, &ids));
        let mut source = RegionSetOwner::build(
            &domain.lease,
            FreshB5Input {
                young,
                old: FreshDirectInput::empty(),
                resident_descriptors: Box::new([]),
                descriptor_capacity: 0,
            },
        )
        .unwrap();
        let reference = source
            .direct_execution_word_for_test(DirectSpace::Young, reference_index, DirectKind::Boxed)
            .unwrap();
        source.core.as_mut().unwrap().young.words[2] = ObjectStorageWord::execution(reference);
        let payload = source
            .direct_execution_word_for_test(DirectSpace::Young, 0, DirectKind::Boxed)
            .unwrap();
        let mut retirement = None;
        let detached = source.detach_process_message_root_batch(
            &domain.lease,
            payload,
            None,
            io_reply,
            &mut retirement,
        );
        if let Some(cancellation) = retirement.take() {
            cancellation
                .retire()
                .expect("message detach cancellation retires after owner use");
        }
        let selected = detached.result.unwrap().into_selected_reply().unwrap();
        source.close();
        let (_, detached, positive_integer, _) = selected;
        drop(detached);
        positive_integer
    }

    let domain = Domain::new();
    let io_reply = crate::atom_registry::intern("io_reply");
    assert!(classify(
        &domain,
        &io_reply,
        ExecutionWord::small(17).unwrap(),
        [83, 89, 97],
    ));
    assert!(!classify(
        &domain,
        &io_reply,
        ExecutionWord::small(0).unwrap(),
        [101, 103, 107],
    ));
    assert!(!classify(
        &domain,
        &io_reply,
        ExecutionWord::small(-1).unwrap(),
        [109, 113, 127],
    ));
}

#[test]
fn production_b5_detach_rejections_and_faults_preserve_source() {
    let mut domain = Domain::new();
    let fixtures = HamtFragmentDomain::new(&domain.vm);
    let source = RegionSetOwner::build_empty(&domain.lease).unwrap();
    let (fixture, _) = fixtures.sealed_two_root_alias_graph();
    let transit = source
        .prepare_fragment_heap_copy_transit(&domain.lease, fixture)
        .unwrap();
    let installed = source
        .install_fragment_copy(&domain.lease, Box::new([]), transit)
        .unwrap_or_else(|_| panic!("source fixture must install"));
    let mut source = installed.owner;
    let roots = installed.exported_roots;
    let before = owner_projection_state(&source);
    let identity = source.root_scan_identity(&domain.lease).unwrap();

    assert_eq!(
        source
            .detach_fragment_root_batch_for_test(&domain.lease, &[])
            .result
            .unwrap_err(),
        RegionSetFragmentDetachRejection::ZeroRoots
    );
    let foreign = Domain::new();
    assert_eq!(
        source
            .detach_fragment_root_batch_for_test(&foreign.lease, &roots)
            .result
            .unwrap_err(),
        RegionSetFragmentDetachRejection::TermDomain(TermDomainClockRejection::DomainMismatch)
    );
    assert_eq!(
        source
            .detach_fragment_root_batch_for_test(&domain.lease, &[ExecutionWord::non_value()])
            .result
            .unwrap_err(),
        RegionSetFragmentDetachRejection::Word(FragmentStorageWordError::InternalNonValueForbidden)
    );

    for (fault, expected) in [
        (
            RegionSetFragmentDetachFaultPoint::TraversalWorkAllocation,
            RegionSetFragmentDetachRejection::AllocationFailure,
        ),
        (
            RegionSetFragmentDetachFaultPoint::ReachableNodeAllocation,
            RegionSetFragmentDetachRejection::AllocationFailure,
        ),
        (
            RegionSetFragmentDetachFaultPoint::ReachableIndexAllocation,
            RegionSetFragmentDetachRejection::AllocationFailure,
        ),
        (
            RegionSetFragmentDetachFaultPoint::WordBackingAllocation,
            RegionSetFragmentDetachRejection::AllocationFailure,
        ),
        (
            RegionSetFragmentDetachFaultPoint::ObjectLedgerAllocation,
            RegionSetFragmentDetachRejection::AllocationFailure,
        ),
        (
            RegionSetFragmentDetachFaultPoint::RootBackingAllocation,
            RegionSetFragmentDetachRejection::AllocationFailure,
        ),
        (
            RegionSetFragmentDetachFaultPoint::SegmentBackingAllocation,
            RegionSetFragmentDetachRejection::AllocationFailure,
        ),
        (
            RegionSetFragmentDetachFaultPoint::StructuralObjectIndexAllocation,
            RegionSetFragmentDetachRejection::Structural(
                StructuralFragmentSealRejection::TemporaryAllocation,
            ),
        ),
        (
            RegionSetFragmentDetachFaultPoint::StructuralColorAllocation,
            RegionSetFragmentDetachRejection::Structural(
                StructuralFragmentSealRejection::TemporaryAllocation,
            ),
        ),
        (
            RegionSetFragmentDetachFaultPoint::StructuralWorklistAllocation,
            RegionSetFragmentDetachRejection::Structural(
                StructuralFragmentSealRejection::TemporaryAllocation,
            ),
        ),
        (
            RegionSetFragmentDetachFaultPoint::StructuralSealedSegmentAllocation,
            RegionSetFragmentDetachRejection::Structural(
                StructuralFragmentSealRejection::TemporaryAllocation,
            ),
        ),
        (
            RegionSetFragmentDetachFaultPoint::StructuralStartIndexAllocation,
            RegionSetFragmentDetachRejection::Structural(
                StructuralFragmentSealRejection::TemporaryAllocation,
            ),
        ),
        (
            RegionSetFragmentDetachFaultPoint::StructuralCounterOverflow,
            RegionSetFragmentDetachRejection::Structural(
                StructuralFragmentSealRejection::CounterOverflow,
            ),
        ),
        (
            RegionSetFragmentDetachFaultPoint::LifecycleManifestAllocation,
            RegionSetFragmentDetachRejection::Fragment(FragmentBuildRejection::ManifestStorage),
        ),
        (
            RegionSetFragmentDetachFaultPoint::LifecycleAfterJoin,
            RegionSetFragmentDetachRejection::Fragment(FragmentBuildRejection::DomainClosed),
        ),
        (
            RegionSetFragmentDetachFaultPoint::LifecycleSealPublication,
            RegionSetFragmentDetachRejection::Fragment(FragmentBuildRejection::VmTerminal),
        ),
    ] {
        let lifecycle_before_fault = domain.lease.fragment_lifecycle_snapshot_for_test();
        assert_eq!(
            source
                .detach_fragment_root_batch_with_fault(&domain.lease, &roots, fault)
                .unwrap_err(),
            expected
        );
        assert_eq!(owner_projection_state(&source), before);
        for root in roots.iter().copied() {
            source.shallow_validate_root_word(&identity, root).unwrap();
        }
        let lifecycle_after_fault = domain.lease.fragment_lifecycle_snapshot_for_test();
        assert_eq!(
            lifecycle_after_fault.live_backing_requested_bytes,
            lifecycle_before_fault.live_backing_requested_bytes
        );
        assert_eq!(
            lifecycle_after_fault.live_backing_requested_allocations,
            lifecycle_before_fault.live_backing_requested_allocations
        );
        assert_eq!(
            lifecycle_after_fault.live_manifest_requested_bytes,
            lifecycle_before_fault.live_manifest_requested_bytes
        );
        assert_eq!(
            lifecycle_after_fault.live_manifest_requested_allocations,
            lifecycle_before_fault.live_manifest_requested_allocations
        );
        assert_eq!(
            lifecycle_after_fault.live_manifest_retained_binary_bytes,
            lifecycle_before_fault.live_manifest_retained_binary_bytes
        );
        if matches!(
            fault,
            RegionSetFragmentDetachFaultPoint::LifecycleAfterJoin
                | RegionSetFragmentDetachFaultPoint::LifecycleSealPublication
        ) {
            assert_eq!(
                lifecycle_after_fault.builds,
                lifecycle_before_fault.builds + 1
            );
            assert_eq!(
                lifecycle_after_fault.retirements,
                lifecycle_before_fault.retirements + 1
            );
            assert_eq!(
                lifecycle_after_fault.live_registrations,
                lifecycle_before_fault.live_registrations
            );
            assert_eq!(lifecycle_after_fault.seals, lifecycle_before_fault.seals);
            assert_eq!(
                lifecycle_after_fault.seal_vm_terminal_rejections,
                lifecycle_before_fault.seal_vm_terminal_rejections
                    + u64::from(
                        fault == RegionSetFragmentDetachFaultPoint::LifecycleSealPublication,
                    )
            );
        } else {
            assert_eq!(lifecycle_after_fault, lifecycle_before_fault);
        }
    }

    let before_lifecycle = domain.lease.fragment_lifecycle_snapshot_for_test();
    let detached = source
        .detach_fragment_root_batch_for_test(&domain.lease, &roots)
        .result
        .unwrap();
    let live_lifecycle = domain.lease.fragment_lifecycle_snapshot_for_test();
    assert_eq!(live_lifecycle.builds, before_lifecycle.builds + 1);
    assert_eq!(live_lifecycle.seals, before_lifecycle.seals + 1);
    assert_eq!(
        live_lifecycle.live_registrations,
        before_lifecycle.live_registrations + 1
    );
    assert_eq!(
        live_lifecycle.live_backing_requested_bytes,
        before_lifecycle.live_backing_requested_bytes
            + detached.report.retained_structural_requested_bytes
    );
    assert_eq!(
        live_lifecycle.live_backing_requested_allocations,
        before_lifecycle.live_backing_requested_allocations
            + detached.report.retained_structural_requested_allocations
    );
    assert_eq!(
        live_lifecycle.live_manifest_requested_bytes,
        before_lifecycle.live_manifest_requested_bytes
            + detached.report.retained_manifest_requested_bytes
    );
    assert_eq!(
        live_lifecycle.live_manifest_requested_allocations,
        before_lifecycle.live_manifest_requested_allocations
            + detached.report.retained_manifest_requested_allocations
    );
    assert_eq!(
        live_lifecycle.live_manifest_retained_binary_bytes,
        before_lifecycle.live_manifest_retained_binary_bytes
            + detached.report.retained_manifest_binary_bytes
    );
    drop(detached.fragment);
    let retired_lifecycle = domain.lease.fragment_lifecycle_snapshot_for_test();
    assert_eq!(
        retired_lifecycle.live_registrations,
        before_lifecycle.live_registrations
    );
    assert_eq!(
        retired_lifecycle.retirements,
        before_lifecycle.retirements + 1
    );
    assert_eq!(
        retired_lifecycle.live_backing_requested_bytes,
        before_lifecycle.live_backing_requested_bytes
    );
    assert_eq!(
        retired_lifecycle.live_backing_requested_allocations,
        before_lifecycle.live_backing_requested_allocations
    );
    assert_eq!(
        retired_lifecycle.live_manifest_requested_bytes,
        before_lifecycle.live_manifest_requested_bytes
    );
    assert_eq!(
        retired_lifecycle.live_manifest_requested_allocations,
        before_lifecycle.live_manifest_requested_allocations
    );
    assert_eq!(
        retired_lifecycle.live_manifest_retained_binary_bytes,
        before_lifecycle.live_manifest_retained_binary_bytes
    );

    domain.owner.begin_close();
    let closed_lifecycle = domain.lease.fragment_lifecycle_snapshot_for_test();
    assert_eq!(
        source
            .detach_fragment_root_batch_with_fault(
                &domain.lease,
                &roots,
                RegionSetFragmentDetachFaultPoint::TraversalWorkAllocation,
            )
            .unwrap_err(),
        RegionSetFragmentDetachRejection::TermDomain(TermDomainClockRejection::Closing)
    );
    assert_eq!(
        domain.lease.fragment_lifecycle_snapshot_for_test(),
        closed_lifecycle,
        "Closing must reject before inverse-copy or Fragment publication work"
    );
    assert_eq!(owner_projection_state(&source), before);
    source.close();

    drop(foreign);
    domain.terminalize_vm();

    let mut terminal_domain = Domain::new();
    let terminal_fixtures = HamtFragmentDomain::new(&terminal_domain.vm);
    let terminal_source = RegionSetOwner::build_empty(&terminal_domain.lease).unwrap();
    let (terminal_fixture, _) = terminal_fixtures.sealed_two_root_alias_graph();
    let terminal_transit = terminal_source
        .prepare_fragment_heap_copy_transit(&terminal_domain.lease, terminal_fixture)
        .unwrap();
    let mut terminal_installed = terminal_source
        .install_fragment_copy(&terminal_domain.lease, Box::new([]), terminal_transit)
        .unwrap_or_else(|_| panic!("terminal fixture must install before VM teardown"));
    terminal_domain.terminalize_vm();
    let terminal_lifecycle = terminal_domain.lease.fragment_lifecycle_snapshot_for_test();
    assert_eq!(
        terminal_installed
            .owner
            .detach_fragment_root_batch_with_fault(
                &terminal_domain.lease,
                &terminal_installed.exported_roots,
                RegionSetFragmentDetachFaultPoint::TraversalWorkAllocation,
            )
            .unwrap_err(),
        RegionSetFragmentDetachRejection::TermDomain(TermDomainClockRejection::VmIdentityTerminal,)
    );
    assert_eq!(
        terminal_domain.lease.fragment_lifecycle_snapshot_for_test(),
        terminal_lifecycle,
        "VM terminal must reject before inverse-copy or publication work"
    );
    terminal_installed.owner.close();
}

#[test]
fn detach_root_count_matches_inventory_through_publication() {
    let domain = Domain::new();
    let fixtures = HamtFragmentDomain::new(&domain.vm);
    let source = RegionSetOwner::build_empty(&domain.lease).unwrap();
    let transit = source
        .prepare_fragment_heap_copy_transit(&domain.lease, fixtures.sealed_deep_cons_chain(128))
        .unwrap();
    let mut installed = source
        .install_fragment_copy(&domain.lease, Box::new([]), transit)
        .unwrap_or_else(|_| panic!("install fixture"));
    let mut session = installed
        .owner
        .start_owned_root_group_fragment_detach(&domain.lease, installed.exported_roots.to_vec())
        .unwrap();
    let mut advances = 0;
    loop {
        if advances == 100 || advances == 600 {
            let mut roots = Vec::new();
            session.visit_roots_mut(|root| roots.push(*root));
            installed
                .owner
                .compact_stopped_roots(&domain.lease, RegionSetCollectionKind::Full, &mut roots)
                .unwrap();
            let mut rewritten = roots.into_iter();
            session.visit_roots_mut(|root| *root = rewritten.next().unwrap());
            assert!(rewritten.next().is_none());
        }
        let expected = session.root_count();
        let mut visited = 0;
        session.visit_roots_mut(|_| visited += 1);
        assert_eq!(expected, visited);
        let step = installed
            .owner
            .advance_fragment_root_batch_detach(&domain.lease, &mut session);
        advances += 1;
        if matches!(step.result.unwrap(), RegionSetFragmentDetachProgress::Ready) {
            break;
        }
    }
    let publication = installed
        .owner
        .prepare_fragment_root_batch_detach_publication(&domain.lease, session)
        .unwrap();
    let mut publication = publication;
    let expected = publication.root_count();
    let mut visited = 0;
    publication.visit_roots_mut(|_| visited += 1);
    assert_eq!(expected, visited);
    drop(publication);
    installed.owner.close();
}

#[test]
fn persistent_literal_detach_root_count_matches_inventory() {
    let domain = Domain::new();
    let (owner, root) = literal_area_detach_fixture(&domain, 4, 8, Some(0));
    let mut session = owner
        .start_persistent_term_root_batch_detach(&domain.lease, vec![root])
        .unwrap();
    loop {
        let expected = session.root_count();
        let mut visited = 0;
        session.visit_roots_mut(|_| visited += 1);
        assert_eq!(expected, visited);
        let step = owner.advance_fragment_root_batch_detach(&domain.lease, &mut session);
        if matches!(step.result.unwrap(), RegionSetFragmentDetachProgress::Ready) {
            break;
        }
    }
}

#[test]
fn production_b5_detach_is_iterative_for_deep_cons_graphs() {
    const DEPTH: usize = 10_000;

    std::thread::Builder::new()
        .name("region-set-detach-deep".to_owned())
        .stack_size(256 * 1024)
        .spawn(|| {
            let domain = Domain::new();
            let fixtures = HamtFragmentDomain::new(&domain.vm);
            let source = RegionSetOwner::build_empty(&domain.lease).unwrap();
            let transit = source
                .prepare_fragment_heap_copy_transit(
                    &domain.lease,
                    fixtures.sealed_deep_cons_chain(DEPTH),
                )
                .unwrap();
            let mut installed = source
                .install_fragment_copy(&domain.lease, Box::new([]), transit)
                .unwrap_or_else(|_| panic!("deep source fixture must install"));
            let before = domain.lease.fragment_lifecycle_snapshot_for_test();
            let detached = installed
                .owner
                .detach_fragment_root_batch_for_test(&domain.lease, &installed.exported_roots)
                .result
                .unwrap();
            assert_eq!(detached.report.exported_roots, 1);
            assert_eq!(detached.report.copied_objects, DEPTH);
            assert_eq!(detached.report.segment_live_words, DEPTH * 2);
            assert_eq!(detached.report.structural.objects_indexed, DEPTH as u64);
            assert!(detached.report.traversal_work_peak_len <= 2);
            assert_eq!(
                domain
                    .lease
                    .fragment_lifecycle_snapshot_for_test()
                    .live_registrations,
                before.live_registrations + 1
            );
            installed.owner.close();

            let mut receiver = RegionSetOwner::build_empty(&domain.lease).unwrap();
            let received = receiver
                .install_fragment_root_batch(
                    &domain.lease,
                    Box::new([]),
                    detached.fragment,
                    1,
                    RegionSetFragmentInstallVHeapBase::default(),
                )
                .unwrap();
            assert_eq!(received.exported_roots.len(), 1);
            let after = domain.lease.fragment_lifecycle_snapshot_for_test();
            assert_eq!(after.live_registrations, before.live_registrations);
            assert_eq!(after.retirements, before.retirements + 1);
            receiver.close();
        })
        .unwrap()
        .join()
        .unwrap();
}

#[test]
fn production_fragment_batch_import_vheap_preserves_base_and_rejects_overflow() {
    let domain = Domain::new();
    let fragments = HamtFragmentDomain::new(&domain.vm);
    let owner = RegionSetOwner::build_empty(&domain.lease).unwrap();
    let retained_fragment = fragments.sealed_leased_binary(
        BinaryStorage::ordinary(Arc::from(vec![0x3c; 65])),
        ObjectKind::Binary,
        520,
        0,
        1,
    );
    let transit = owner
        .prepare_fragment_heap_copy_transit(&domain.lease, retained_fragment)
        .unwrap();
    let retained = owner
        .install_fragment_copy(&domain.lease, Box::new([]), transit)
        .unwrap_or_else(|_| panic!("fixture binary must install"));
    let retained_words = retained
        .owner
        .scan_binary_vheap(&retained.exported_roots)
        .unwrap()
        .young_words;
    assert!(retained_words > 0);
    let mut owner = retained.owner;
    drop(retained.exported_roots);
    assert_eq!(owner_projection_state(&owner).descriptor.cold_len, 1);

    let base = RegionSetFragmentInstallVHeapBase {
        young_binary_words: retained_words + 11,
        old_binary_words: usize::MAX,
    };
    let existing_roots = Box::new([ExecutionWord::nil()]);
    let (binary_free, _) = fragments.sealed_two_root_alias_graph();
    let binary_free_commit = owner
        .install_fragment_root_batch(&domain.lease, existing_roots, binary_free, 2, base)
        .unwrap();
    assert_eq!(
        binary_free_commit.report.replacement_young_binary_words,
        base.young_binary_words
    );
    assert_eq!(
        binary_free_commit.report.replacement_old_binary_words,
        usize::MAX
    );
    assert_eq!(binary_free_commit.report.imported_young_binary_words, 0);
    assert_eq!(binary_free_commit.report.imported_young_binary_leases, 0);
    assert_eq!(binary_free_commit.report.imported_allocation_words, 4);
    assert_eq!(owner_projection_state(&owner).descriptor.cold_len, 1);

    let existing_roots = binary_free_commit.exported_roots;
    let imported_bytes: Arc<[u8]> = Arc::from(vec![0xa5; 65]);
    let aliased = fragments.sealed_leased_binary(
        BinaryStorage::ordinary(Arc::clone(&imported_bytes)),
        ObjectKind::BitBinary,
        513,
        7,
        2,
    );
    let imported = owner
        .install_fragment_root_batch(&domain.lease, existing_roots, aliased, 2, base)
        .unwrap();
    let imported_words = 65 / BEAM_WORD_BYTES;
    assert_eq!(imported.exported_roots.len(), 2);
    assert_eq!(imported.exported_roots[0], imported.exported_roots[1]);
    assert_eq!(
        imported.report.replacement_young_binary_words,
        base.young_binary_words + imported_words
    );
    assert_eq!(
        imported.report.replacement_old_binary_words,
        base.old_binary_words
    );
    assert_eq!(imported.report.imported_young_binary_words, imported_words);
    assert_eq!(imported.report.imported_young_binary_leases, 1);
    assert_eq!(imported.report.imported_allocation_words, 8);
    assert_eq!(owner_projection_state(&owner).descriptor.cold_len, 2);

    let all_roots = imported
        .rewritten_existing_roots
        .iter()
        .copied()
        .chain(imported.exported_roots)
        .collect::<Vec<_>>()
        .into_boxed_slice();
    let owner_before = owner_projection_state(&owner);
    let retirements = fragments.fragment_domain.lifecycle_snapshot().retirements;
    let overflow_bytes: Arc<[u8]> = Arc::from(vec![0x5a; 65]);
    let overflow = fragments.sealed_leased_binary(
        BinaryStorage::ordinary(Arc::clone(&overflow_bytes)),
        ObjectKind::Binary,
        520,
        0,
        1,
    );
    let failure = owner
        .install_fragment_root_batch(
            &domain.lease,
            all_roots,
            overflow,
            1,
            RegionSetFragmentInstallVHeapBase {
                young_binary_words: usize::MAX,
                old_binary_words: base.old_binary_words,
            },
        )
        .unwrap_err();
    assert_eq!(
        failure.rejection,
        RegionSetFragmentInstallRejection::YoungBinaryVHeapAccountingOverflow
    );
    assert!(!failure.retirement_incident);
    assert_eq!(owner_projection_state(&owner), owner_before);
    assert_eq!(
        fragments.fragment_domain.lifecycle_snapshot().retirements,
        retirements + 1
    );
    assert_eq!(Arc::strong_count(&overflow_bytes), 1);
    drop(imported_bytes);
    drop(overflow_bytes);
    owner.close();
}

#[test]
fn module_literal_area_binds_all_public_roots_through_one_cold_record() {
    let domain = Domain::new();
    let literals: Vec<_> = (0..17)
        .map(|ordinal| EtfTerm::Tuple(vec![EtfTerm::SmallInteger(u8::try_from(ordinal).unwrap())]))
        .collect();
    let inputs: Vec<_> = literals.iter().map(ModuleLiteralInput::etf).collect();
    let cohort = domain
        .lease
        .activate_module_literal_image(&inputs, module_literal_activation_identity(), |atom| {
            Ok::<_, core::convert::Infallible>(atom_registry::intern_atom(&atom))
        })
        .unwrap();
    let area = cohort
        .resident_literal_area()
        .expect("the activated image owns one literal area")
        .clone();
    // Enabling the area models the runtime publisher. A standalone image
    // remains copy-only until its publisher enables admission.
    area.enable_admission().unwrap();

    let ordinals: Vec<_> = (0..literals.len()).collect();
    let mut owner = RegionSetOwner::build_empty(&domain.lease).unwrap();
    let roots = owner
        .install_prepared_same_vm_module_literal_batch(
            &domain.lease,
            Box::new([]),
            prepare_module_literal_batch(&cohort, &ordinals, &domain.lease),
            RegionSetFragmentInstallVHeapBase::default(),
        )
        .unwrap()
        .exported_roots;
    assert_eq!(roots.len(), literals.len());

    let source = LiveB5Source::open_region_set_detach(&owner).unwrap();
    assert_eq!(source.descriptor.cold_len, 1);
    let mut binding_slot = None;
    let mut root_offsets = std::collections::HashSet::new();
    for (ordinal, root) in roots.iter().copied().enumerate() {
        let DecodedExecutionWord::External(reference) = root.decode().unwrap() else {
            panic!("a published literal root points into its area's cold binding");
        };
        let (_, bound_area) = source
            .literal_area_binding(reference, RelocationWordLocation::Root(ordinal))
            .unwrap();
        assert!(bound_area.same_source(&area));
        let coordinate = bound_area
            .resolve_external_root(reference)
            .expect("each exported word names one exact public area object");
        assert_eq!(bound_area.root_coordinate(ordinal), Some(coordinate));
        if let Some(slot) = binding_slot {
            assert_eq!(reference.owner_slot(), slot);
        } else {
            binding_slot = Some(reference.owner_slot());
        }
        assert!(root_offsets.insert(reference.word_offset()));

        owner
            .with_owner_term_ref(root, |term| {
                assert_eq!(term.tuple_arity().unwrap(), Some(1));
                assert_eq!(
                    term.with_tuple_element(0, |value| value.as_small())
                        .unwrap(),
                    Some(Some(i64::try_from(ordinal).unwrap()))
                );
            })
            .unwrap();
    }
    assert!(binding_slot.is_some());
    assert_eq!(root_offsets.len(), literals.len());
    owner.close();
}

// Each runtime tuple has one header and two fields. The literal tuple has
// one header and one immediate field. Runtime nodes stay shared when copying
// literals; only the bottom runtime tuple's two literal edges expand.
fn literal_area_detach_expected_words(
    runtime_nodes: usize,
    selected: bool,
    copy_literals: bool,
) -> usize {
    3 * runtime_nodes
        + if !selected {
            0
        } else if copy_literals && runtime_nodes != 0 {
            4
        } else {
            2
        }
}

// An admitted module area supplies the same source and cold binding used by
// runtime imports. Runtime tuple aliases and the selected root vary
// independently.
fn literal_area_detach_fixture(
    domain: &Domain,
    literal_roots: usize,
    runtime_nodes: usize,
    selected: Option<usize>,
) -> (RegionSetOwner, ExecutionWord) {
    let literals: Vec<_> = (0..literal_roots)
        .map(|ordinal| EtfTerm::Tuple(vec![EtfTerm::SmallInteger(u8::try_from(ordinal).unwrap())]))
        .collect();
    let inputs: Vec<_> = literals.iter().map(ModuleLiteralInput::etf).collect();
    let cohort = domain
        .lease
        .activate_module_literal_image(&inputs, module_literal_activation_identity(), |atom| {
            Ok::<_, core::convert::Infallible>(atom_registry::intern_atom(&atom))
        })
        .unwrap();
    let area = if literal_roots == 0 {
        None
    } else {
        let area = cohort
            .resident_literal_area()
            .expect("published module literals share one immutable area")
            .clone();
        area.enable_admission().unwrap();
        Some(area)
    };
    let mut owner = RegionSetOwner::build_empty(&domain.lease).unwrap();
    let ordinals: Vec<_> = (0..literal_roots).collect();
    let roots = if literal_roots == 0 {
        Box::<[ExecutionWord]>::default()
    } else {
        owner
            .install_prepared_same_vm_module_literal_batch(
                &domain.lease,
                Box::new([]),
                prepare_module_literal_batch(&cohort, &ordinals, &domain.lease),
                RegionSetFragmentInstallVHeapBase::default(),
            )
            .unwrap()
            .exported_roots
    };

    if let Some(area) = area.as_ref() {
        let source = LiveB5Source::open_region_set_detach(&owner).unwrap();
        assert_eq!(
            (0..source.descriptor.cold_len)
                .filter(|index| {
                    source.record_pointer(*index).is_ok_and(|(_, plan, _)| {
                        plan.kind == DescriptorRecordKind::ResidentLiteralArea
                    })
                })
                .count(),
            1
        );
        let mut binding_slot = None;
        let mut offsets = std::collections::HashSet::new();
        for (ordinal, root) in roots.iter().copied().enumerate() {
            let DecodedExecutionWord::External(reference) = root.decode().unwrap() else {
                panic!("a published module root uses its literal-area binding");
            };
            let (_, bound_area) = source
                .literal_area_binding(reference, RelocationWordLocation::Root(ordinal))
                .unwrap();
            assert!(bound_area.same_source(area));
            let coordinate = bound_area
                .resolve_external_root(reference)
                .expect("the checked word names a public area root");
            assert_eq!(bound_area.root_coordinate(ordinal), Some(coordinate));
            assert!(offsets.insert(reference.word_offset()));
            if let Some(slot) = binding_slot {
                assert_eq!(reference.owner_slot(), slot);
            } else {
                binding_slot = Some(reference.owner_slot());
            }
        }
        assert_eq!(offsets.len(), literal_roots);
        assert!(binding_slot.is_some());
    }

    let plan = PreparedTermBuildPlan::build(literal_roots, |builder, roots| {
        let mut root = match selected {
            Some(ordinal) => builder.existing(roots.get(ordinal).unwrap())?,
            None => builder.small(37)?,
        };
        for _ in 0..runtime_nodes {
            root = builder.tuple(&[root, root])?;
        }
        builder.select_result(root)
    })
    .unwrap()
    .prepare_same_vm_process_term_build(
        |_| -> Result<AtomIndex, core::convert::Infallible> { unreachable!() },
        TermBuildRootMap::from_complete_inventory_ordinals(
            literal_roots,
            (0..literal_roots).collect::<Vec<_>>().into_boxed_slice(),
        )
        .unwrap(),
    )
    .unwrap();
    let root = owner
        .install_prepared_term_build(
            &domain.lease,
            roots,
            RegionSetFragmentInstallVHeapBase::default(),
            plan,
        )
        .unwrap()
        .exported_root;
    (owner, root)
}

fn prepare_detach_output_for_test(
    source: &LiveB5Source<'_>,
    lease: &SchedulerTermLease,
    roots: &[ExecutionWord],
    traversal: RegionSetDetachTraversal,
    faults: RegionSetFragmentDetachFaultSelector,
) -> Result<RegionSetDetachPreparedPayload, RegionSetFragmentDetachRejection> {
    let mut output = RegionSetDetachOutputPreparation::new(traversal, roots.len(), faults);
    let vm = lease.vm_identity_domain();
    loop {
        match output
            .advance(
                RegionSetDetachSource::Resident(source),
                |index| RegionSetDetachSelection::Resident(roots[index]),
                &vm,
                usize::MAX,
            )
            .result?
        {
            RegionSetDetachOutputProgress::Pending => {}
            RegionSetDetachOutputProgress::Ready => return Ok(output.take_ready()),
        }
    }
}

#[test]
fn module_literal_copy_detach_unpublished_area_stays_copy_only() {
    use core::convert::Infallible;

    let domain = Domain::new();
    let literal = EtfTerm::Tuple(vec![EtfTerm::SmallInteger(37)]);
    let cohort = domain
        .lease
        .activate_module_literal_image(
            &[ModuleLiteralInput::etf(&literal)],
            module_literal_activation_identity(),
            |atom| Ok::<_, Infallible>(atom_registry::intern_atom(&atom)),
        )
        .unwrap();
    let area = cohort
        .resident_literal_area()
        .expect("the module image has an immutable literal area");
    assert!(!area.is_live(), "a standalone area has no publisher");

    let mut owner = RegionSetOwner::build_empty(&domain.lease).unwrap();
    let first_commit = owner
        .install_prepared_same_vm_module_literal_batch(
            &domain.lease,
            Box::new([]),
            prepare_module_literal_batch(&cohort, &[0], &domain.lease),
            RegionSetFragmentInstallVHeapBase::default(),
        )
        .unwrap();
    assert!(first_commit.literal_area_admissions.is_empty());
    let first = first_commit.exported_roots[0];
    assert!(matches!(
        first.decode(),
        Ok(DecodedExecutionWord::Direct(_))
    ));

    let second_commit = owner
        .install_prepared_same_vm_module_literal_batch(
            &domain.lease,
            Box::new([first]),
            prepare_module_literal_batch(&cohort, &[0], &domain.lease),
            RegionSetFragmentInstallVHeapBase::default(),
        )
        .unwrap();
    assert!(second_commit.literal_area_admissions.is_empty());
    let retained = second_commit
        .rewritten_existing_roots
        .as_ref()
        .map_or(first, |roots| roots[0]);
    let second = second_commit.exported_roots[0];
    assert!(matches!(
        second.decode(),
        Ok(DecodedExecutionWord::Direct(_))
    ));
    assert_ne!(retained, second);
    owner
        .with_owner_term_ref_pair(retained, second, |left, right| {
            assert!(left.exact_equal(&right).unwrap());
            assert!(!left.same_tagged_word(&right).unwrap());
        })
        .unwrap();

    let detached = owner
        .detach_fragment_root_batch_for_test(&domain.lease, &[retained, second])
        .result
        .unwrap();
    assert_eq!(
        detached
            .report
            .literal_origin_metadata_requested_allocations,
        0
    );
    owner.close();
}

#[test]
fn literal_area_detach_uses_checked_area_provenance_without_process_rows() {
    for runtime_nodes in [0, 2] {
        let domain = Domain::new();
        let (owner, root) = literal_area_detach_fixture(&domain, 3, runtime_nodes, Some(1));
        let before = owner_projection_state(&owner);
        let (expected_area, expected_source_root) = {
            let source = LiveB5Source::open_region_set_detach(&owner).unwrap();
            let (area, selected_root) = (0..source.descriptor.cold_len)
                .find_map(|slot_index| {
                    let (_, plan, record) = source.record_pointer(slot_index).ok()?;
                    (plan.kind == DescriptorRecordKind::ResidentLiteralArea).then(|| {
                        let area = record.literal_area();
                        (area.clone(), area.root_coordinate(1).unwrap())
                    })
                })
                .unwrap();
            (area, selected_root)
        };
        let source = LiveB5Source::open_region_set_detach(&owner).unwrap();
        let traversal = trace_region_set_detach_cohort(
            &source,
            &[root],
            RegionSetFragmentDetachFaultSelector::default(),
            false,
        )
        .unwrap();
        assert_eq!(traversal.nodes.len(), runtime_nodes + 1);
        let sealed = seal_region_set_detach_source(
            &source,
            &domain.lease,
            &[root],
            traversal,
            RegionSetFragmentDetachFaultSelector::default(),
        )
        .unwrap();
        assert_eq!(
            sealed.report.literal_origin_metadata_requested_allocations,
            1
        );
        assert_eq!(
            sealed.report.literal_origin_metadata_requested_bytes,
            size_of::<DetachedModuleLiteralOrigin>()
        );
        let term = sealed
            .fragment
            .into_owned_roots()
            .unwrap()
            .into_terms()
            .next()
            .unwrap();
        let prepared = OwnedTerm::prepare_same_vm_process_import_batch(
            vec![term],
            |_| -> Result<AtomIndex, core::convert::Infallible> { unreachable!() },
        )
        .unwrap();
        let (_, sources) = prepared.into_import_parts();
        let source = sources
            .into_vec()
            .pop()
            .unwrap()
            .into_nonmoving_copy_source();
        let origins = source.detached_module_literal_origins();
        assert_eq!(origins.len(), 1);
        assert!(origins[0].origin.matches_literal_area(&expected_area));
        assert_eq!(origins[0].source_root, expected_source_root);
        assert_eq!(owner_projection_state(&owner), before);
    }
}

#[test]
fn detached_interior_area_root_reimports_while_live_and_copies_after_close() {
    let domain = Domain::new();
    let literal = EtfTerm::Tuple(vec![EtfTerm::Tuple(vec![
        EtfTerm::SmallInteger(37),
        EtfTerm::Float(erly_etf::EtfFloat::try_from(1.25).unwrap()),
    ])]);
    let cohort = domain
        .lease
        .activate_module_literal_image(
            &[ModuleLiteralInput::etf(&literal)],
            module_literal_activation_identity(),
            |atom| Ok::<_, core::convert::Infallible>(atom_registry::intern_atom(&atom)),
        )
        .unwrap();
    let area = cohort
        .resident_literal_area()
        .expect("the module image has one immutable literal area")
        .clone();
    area.enable_admission().unwrap();
    let mut source_owner = RegionSetOwner::build_empty(&domain.lease).unwrap();
    let outer = source_owner
        .install_prepared_same_vm_module_literal_batch(
            &domain.lease,
            Box::new([]),
            prepare_module_literal_batch(&cohort, &[0], &domain.lease),
            RegionSetFragmentInstallVHeapBase::default(),
        )
        .unwrap()
        .exported_roots[0];
    let interior = source_owner
        .with_owner_term_ref(outer, |term| term.tuple_element_word(0).unwrap().unwrap())
        .unwrap();
    let DecodedExecutionWord::External(reference) = interior.decode().unwrap() else {
        panic!("the interior literal tuple remains in its area's cold binding");
    };
    let source = LiveB5Source::open_region_set_detach(&source_owner).unwrap();
    let (_, bound_area) = source
        .literal_area_binding(reference, RelocationWordLocation::Root(0))
        .unwrap();
    assert!(bound_area.same_source(&area));
    let source_root = bound_area
        .resolve_external_root(reference)
        .expect("the exact interior tuple is a public area object");
    assert!(area.contains_public_root(source_root));
    assert_ne!(Some(source_root), area.root_coordinate(0));

    let mut detach_owned_root = || {
        source_owner
            .detach_fragment_root_batch_for_test(&domain.lease, &[interior])
            .result
            .unwrap()
            .fragment
            .into_owned_roots()
            .unwrap()
            .into_terms()
            .next()
            .unwrap()
    };
    let detached = detach_owned_root();
    let private_birth_probe = OwnedTermCohort::new(vec![detach_owned_root()]).unwrap();
    assert!(private_birth_probe.persistent_literals_are_published());
    let prepared = OwnedTerm::prepare_same_vm_process_import_batch(
        vec![detached],
        |_| -> Result<AtomIndex, core::convert::Infallible> { unreachable!() },
    )
    .unwrap();
    let mut live_target = RegionSetOwner::build_empty(&domain.lease).unwrap();
    let mut live_commit = live_target
        .install_prepared_same_vm_owned_term_import_batch(
            &domain.lease,
            Box::new([]),
            prepared,
            RegionSetFragmentInstallVHeapBase::default(),
        )
        .unwrap();
    assert_eq!(live_commit.literal_area_admissions.len(), 1);
    let live_root = live_commit.exported_roots[0];
    let DecodedExecutionWord::External(live_reference) = live_root.decode().unwrap() else {
        panic!("an admitted interior root keeps the original area binding");
    };
    let live_source = LiveB5Source::open_region_set_detach(&live_target).unwrap();
    let (_, live_area) = live_source
        .literal_area_binding(live_reference, RelocationWordLocation::Root(0))
        .unwrap();
    assert!(live_area.same_source(&area));
    assert_eq!(
        live_area.resolve_external_root(live_reference),
        Some(source_root)
    );
    drop(std::mem::take(&mut live_commit.literal_area_admissions));

    area.close_admission();
    assert!(!private_birth_probe.persistent_literals_are_published());
    let detached = detach_owned_root();
    let prepared = OwnedTerm::prepare_same_vm_process_import_batch(
        vec![detached],
        |_| -> Result<AtomIndex, core::convert::Infallible> { unreachable!() },
    )
    .unwrap();
    let mut closed_target = RegionSetOwner::build_empty(&domain.lease).unwrap();
    let closed_commit = closed_target
        .install_prepared_same_vm_owned_term_import_batch(
            &domain.lease,
            Box::new([]),
            prepared,
            RegionSetFragmentInstallVHeapBase::default(),
        )
        .unwrap();
    assert!(closed_commit.literal_area_admissions.is_empty());
    let copied = closed_commit.exported_roots[0];
    assert!(matches!(
        copied.decode(),
        Ok(DecodedExecutionWord::Direct(_))
    ));
    assert!(!closed_target.may_reference_literal_area(&area));
    closed_target
        .with_owner_term_ref(copied, |term| {
            assert_eq!(term.tuple_arity().unwrap(), Some(2));
            assert_eq!(
                term.with_tuple_element(0, |value| value.as_small())
                    .unwrap(),
                Some(Some(37))
            );
            assert!(matches!(
                term.with_tuple_element(1, |value| value.as_number().unwrap())
                    .unwrap(),
                Some(Some(RegionSetNumber::Float(value))) if value.to_bits() == 1.25_f64.to_bits()
            ));
        })
        .unwrap();
}

#[test]
fn literal_area_detach_skips_process_origin_scratch() {
    let domain = Domain::new();
    for (literal_roots, runtime_nodes, selected, copy_literals) in [
        (3, 2, Some(1), false),
        (3, 1, None, false),
        (3, 0, Some(1), false),
        (0, 2, None, false),
        (3, 0, None, false),
        (3, 2, Some(1), true),
    ] {
        let (owner, root) =
            literal_area_detach_fixture(&domain, literal_roots, runtime_nodes, selected);
        let before = owner_projection_state(&owner);
        let source = LiveB5Source::open_region_set_detach(&owner).unwrap();
        let mut traversal = trace_region_set_detach_cohort(
            &source,
            &[root],
            RegionSetFragmentDetachFaultSelector::default(),
            false,
        )
        .unwrap();
        traversal.copy_literals = copy_literals;
        let prepared = prepare_detach_output_for_test(
            &source,
            &domain.lease,
            &[root],
            traversal,
            RegionSetFragmentDetachFaultSelector::default(),
        );
        if runtime_nodes == 0 && selected.is_none() {
            assert!(matches!(
                prepared,
                Err(RegionSetFragmentDetachRejection::UnsupportedFamily(
                    TermFamily::Immediate
                ))
            ));
            assert_eq!(owner_projection_state(&owner), before);
            continue;
        }
        let prepared = prepared.unwrap();
        let origins = usize::from(selected.is_some() && !copy_literals);
        assert_eq!(prepared.literal_origins.len(), origins);
        assert_eq!(
            prepared.accounting.literal_origin_metadata_requested_bytes,
            origins * size_of::<DetachedModuleLiteralOrigin>()
        );
        assert_eq!(
            prepared
                .accounting
                .literal_origin_metadata_requested_allocations,
            origins
        );
        assert_eq!(owner_projection_state(&owner), before);
    }
}

#[test]
fn literal_area_detach_fixed_work_consumer() {
    let domain = Domain::new();
    for runtime_nodes in [0, 1, 8] {
        for literal_roots in [0_usize, 1, 17] {
            for selected in [
                None,
                (literal_roots != 0).then_some(0),
                literal_roots.checked_sub(1),
            ] {
                for copy_literals in [false, true] {
                    let (owner, root) = literal_area_detach_fixture(
                        &domain,
                        literal_roots,
                        runtime_nodes,
                        selected,
                    );
                    let before = owner_projection_state(&owner);
                    let source = LiveB5Source::open_region_set_detach(&owner).unwrap();
                    let mut traversal = trace_region_set_detach_cohort(
                        &source,
                        &[root],
                        RegionSetFragmentDetachFaultSelector::default(),
                        false,
                    )
                    .unwrap();
                    traversal.copy_literals = copy_literals;
                    let expected_origins = usize::from(!copy_literals && selected.is_some());
                    let detached = seal_region_set_detach_traversal(
                        &owner,
                        &domain.lease,
                        &[root],
                        traversal,
                        RegionSetFragmentDetachFaultSelector::default(),
                    );
                    if runtime_nodes == 0 && selected.is_none() {
                        assert!(matches!(
                            detached,
                            Err(RegionSetFragmentDetachRejection::UnsupportedFamily(
                                TermFamily::Immediate
                            ))
                        ));
                        assert_eq!(owner_projection_state(&owner), before);
                        continue;
                    }
                    let detached = detached.unwrap();
                    assert_eq!(
                        detached.report.segment_live_words,
                        literal_area_detach_expected_words(
                            runtime_nodes,
                            selected.is_some(),
                            copy_literals,
                        )
                    );
                    assert_eq!(
                        detached
                            .report
                            .literal_origin_metadata_requested_allocations,
                        usize::from(expected_origins != 0)
                    );
                    assert_eq!(
                        detached.report.literal_origin_metadata_requested_bytes,
                        expected_origins * size_of::<DetachedModuleLiteralOrigin>()
                    );
                    assert_eq!(owner_projection_state(&owner), before);
                    assert_eq!(
                        detached
                            .fragment
                            .into_owned_roots()
                            .unwrap()
                            .into_terms()
                            .count(),
                        1
                    );
                    assert_eq!(
                        expected_origins,
                        usize::from(!copy_literals && selected.is_some())
                    );
                }
            }
        }
    }
}

#[test]
fn cancellation_keeps_the_final_unique_backing_until_post_loan_retirement() {
    let domain = Domain::new();
    let mut owner = RegionSetOwner::build_empty(&domain.lease).unwrap();
    let plan = PreparedTermBuildPlan::build(0, |builder, _| {
        let child = builder.small(37)?;
        let root = builder.tuple(&[child])?;
        builder.select_result(root)
    })
    .unwrap()
    .prepare_same_vm_process_term_build(
        |_| -> Result<AtomIndex, core::convert::Infallible> { unreachable!() },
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
    let mut session = owner
        .start_fragment_root_batch_detach(&domain.lease, vec![root])
        .unwrap();
    let mut work_performed = 0_usize;
    while session.core[0].pending_unique_fragment.is_none() {
        let step = owner.advance_fragment_root_batch_detach(&domain.lease, &mut session);
        work_performed = work_performed.saturating_add(step.work_performed);
        match step.result.unwrap() {
            RegionSetFragmentDetachProgress::Pending => {}
            RegionSetFragmentDetachProgress::Ready => {
                panic!("the private backing appears before publication becomes ready")
            }
        }
    }
    assert!(work_performed > 0);

    let before_retirement = domain.lease.fragment_lifecycle_snapshot_for_test();
    let cancellation = session.into_cancellation();
    assert_eq!(
        domain
            .lease
            .fragment_lifecycle_snapshot_for_test()
            .retirements,
        before_retirement.retirements,
        "withdrawing the session preserves its final unique backing",
    );
    cancellation
        .retire()
        .expect("the final unique backing retires outside the source loan");
    assert_eq!(
        domain
            .lease
            .fragment_lifecycle_snapshot_for_test()
            .retirements,
        before_retirement.retirements + 1,
    );
}

#[test]
fn writable_cohort_pins_only_at_atomic_publication() {
    let domain = Domain::new();
    let foreign = Domain::new();
    let mut owner = RegionSetOwner::build_empty(&domain.lease).unwrap();
    let plan = PreparedTermBuildPlan::build(0, |builder, _| {
        let mut writers = Vec::new();
        for size in 64..76 {
            writers.push(builder.active_writable_binary(size)?);
        }
        let tuple = builder.tuple(&writers)?;
        builder.select_result(tuple)
    })
    .unwrap()
    .prepare_same_vm_process_term_build(
        |_| -> Result<AtomIndex, core::convert::Infallible> { unreachable!() },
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
    let snapshot = |owner: &RegionSetOwner| {
        owner
            .core
            .as_ref()
            .unwrap()
            .cold
            .iter()
            .filter_map(|slot| match &slot.record {
                record if record.kind() == DescriptorRecordKind::ResidentBinaryLease => {
                    let lease = record.binary_lease();
                    Some((
                        lease.writable_active(),
                        lease.owner().retained_byte_charge(),
                    ))
                }
                _ => None,
            })
            .collect::<Vec<_>>()
    };
    let before = snapshot(&owner);
    assert_eq!(before.len(), 12);
    assert!(before.iter().all(|(active, _)| *active));
    let mut session = owner
        .start_fragment_root_batch_detach(&domain.lease, vec![root])
        .unwrap();
    loop {
        let step = owner.advance_fragment_root_batch_detach(&domain.lease, &mut session);
        assert!(step.work_performed <= 1);
        assert_eq!(snapshot(&owner), before);
        if matches!(step.result.unwrap(), RegionSetFragmentDetachProgress::Ready) {
            break;
        }
    }
    let rejected = owner.finish_fragment_root_batch_detach(&foreign.lease, &mut session);
    assert!(rejected.result.is_err());
    assert_eq!(snapshot(&owner), before);
    let finished = owner.finish_fragment_root_batch_detach(&domain.lease, &mut session);
    assert!(
        finished.work_performed > 1,
        "the atomic pin reports its actual work"
    );
    let _commit = finished.result.unwrap();
    let after = snapshot(&owner);
    assert_eq!(after.len(), before.len());
    assert!(after.iter().all(|(active, _)| !*active));
    assert!(
        after
            .iter()
            .zip(&before)
            .all(|((_, new), (_, old))| new <= old)
    );
}

#[test]
fn literal_binary_match_source_survives_release_and_shares_its_carrier() {
    use crate::ResidentPersistentTermStoreVersion;

    for (keep_alias, leased) in [(false, false), (true, false), (false, true), (true, true)] {
        let domain = Domain::new();
        let fragments = HamtFragmentDomain::new(&domain.vm);
        let value = if leased {
            let bytes: Arc<[u8]> = Arc::from(vec![0xa5; 65]);
            fragments.sealed_leased_binary(
                BinaryStorage::ordinary(bytes),
                ObjectKind::BitBinary,
                513,
                7,
                1,
            )
        } else {
            fragments.sealed_inline_binary(ObjectKind::Binary, 16, &[0xa5a5_0000_0000_0000])
        }
        .into_owned_roots()
        .unwrap()
        .into_terms()
        .next()
        .unwrap();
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
        let binary = imported.exported_roots[0];
        drop(std::mem::take(&mut imported.literal_area_admissions));
        let mut source = owner
            .with_owner_term_ref(binary, |term| {
                term.prepare_binary_match_source().unwrap().unwrap()
            })
            .unwrap();
        assert!(source.skip(7));
        let plan = PreparedTermBuildPlan::build(1, |builder, roots| {
            let context = builder.binary_match_context_from_root(roots.get(0).unwrap(), &source)?;
            builder.select_result(context)
        })
        .unwrap()
        .prepare_same_vm_process_term_build(
            |_| -> Result<AtomIndex, core::convert::Infallible> { unreachable!() },
            TermBuildRootMap::from_complete_inventory_ordinals(1, Box::new([0])).unwrap(),
        )
        .unwrap();
        let built = owner
            .install_prepared_term_build(
                &domain.lease,
                Box::new([binary]),
                RegionSetFragmentInstallVHeapBase::default(),
                plan,
            )
            .unwrap();
        let binary = built
            .rewritten_existing_roots
            .as_ref()
            .map_or(binary, |roots| roots[0]);
        let mut roots = vec![built.exported_root];
        if keep_alias {
            roots.push(binary);
        }
        owner
            .compact_stopped_roots(&domain.lease, RegionSetCollectionKind::Full, &mut roots)
            .unwrap();
        assert_eq!(owner.heap_word_observation().young_words, 5);
        assert_eq!(
            owner.scan_binary_vheap(&roots).unwrap(),
            B5BinaryVHeapScan::default()
        );
        let (_, release) = version.erase(key()).unwrap().into_parts();
        let release = release.unwrap();
        release.retire();
        let before = owner_projection_state(&owner);
        let old_roots = roots.clone();
        assert!(
            owner
                .copy_retired_persistent_literals_with_faults(
                    &domain.lease,
                    &mut roots,
                    &release,
                    &RelocationFaultSelector::selected(RelocationFaultPoint::BeforeSwap),
                )
                .is_err()
        );
        assert_eq!(roots, old_roots);
        assert_eq!(owner_projection_state(&owner), before);
        owner
            .copy_retired_persistent_literals(&domain.lease, &mut roots, &release)
            .unwrap();
        let heap = owner.heap_word_observation();
        assert_eq!(
            heap.young_words + heap.old_words,
            if leased {
                if keep_alias { 13 } else { 8 }
            } else {
                8
            }
        );
        let physical = owner.scan_binary_vheap(&roots).unwrap();
        assert_eq!(physical.old_leases, usize::from(leased));
        if leased {
            let source = LiveB5Source::open(&owner).unwrap();
            let lease = source
                .core
                .cold
                .iter()
                .find_map(|slot| match &slot.record {
                    record if record.kind() == DescriptorRecordKind::ResidentBinaryLease => {
                        Some(record.binary_lease())
                    }
                    _ => None,
                })
                .unwrap();
            assert_eq!(lease.policy_credited_words(), 0);
        }
        owner
            .with_owner_term_ref(roots[0], |term| {
                let source = term.prepare_binary_match_source().unwrap().unwrap();
                assert_eq!(
                    (
                        source.bit_position,
                        source.bit_end,
                        source.backing_bit_start()
                    ),
                    (7, if leased { 513 } else { 16 }, if leased { 7 } else { 0 })
                );
            })
            .unwrap();
        owner
            .compact_stopped_roots(&domain.lease, RegionSetCollectionKind::Minor, &mut roots)
            .unwrap();
        owner
            .compact_stopped_roots(&domain.lease, RegionSetCollectionKind::Full, &mut roots)
            .unwrap();
        assert_eq!(
            owner.scan_binary_vheap(&roots).unwrap().young_leases,
            usize::from(leased)
        );
        if leased {
            let source = LiveB5Source::open(&owner).unwrap();
            let lease = source
                .core
                .cold
                .iter()
                .find_map(|slot| match &slot.record {
                    record if record.kind() == DescriptorRecordKind::ResidentBinaryLease => {
                        Some(record.binary_lease())
                    }
                    _ => None,
                })
                .unwrap();
            assert_eq!(lease.policy_credited_words(), lease.policy_charge_words());
        }
        owner.close();
    }
}

#[test]
fn selected_send_discovery_counts_shared_occurrences_and_caps_only_fees() {
    let domain = Domain::new();
    let mut owner = RegionSetOwner::build_empty(&domain.lease).unwrap();
    let plan = PreparedTermBuildPlan::build(0, |builder, _| {
        let small = builder.small(7)?;
        let mut value = builder.tuple(&[small])?;
        for _ in 0..20 {
            value = builder.tuple(&[value, value])?;
        }
        builder.select_result(value)
    })
    .unwrap()
    .prepare_same_vm_process_term_build(
        |_| -> Result<AtomIndex, core::convert::Infallible> { unreachable!() },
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
    let source = LiveB5Source::open_region_set_detach(&owner).unwrap();
    let roots = [root, root, root];
    let mut traversal = new_region_set_detach_traversal(capture_allocator(), roots.len(), false);
    traversal.copy = Some(
        SelectedSendCopyObservation::new(vec![
            SelectedSendCopyRole::PayloadLitopt,
            SelectedSendCopyRole::Ordinary,
            SelectedSendCopyRole::Ignore,
        ])
        .unwrap(),
    );
    let mut steps = 0;
    while advance_region_set_detach_traversal(
        RegionSetDetachSource::Resident(&source),
        RegionSetDetachRootSet::Resident(&roots),
        &mut traversal,
        RegionSetFragmentDetachFaultSelector::default(),
    )
    .unwrap()
    {
        steps += 1;
    }
    assert_eq!(traversal.nodes.len(), 21, "memoize unique physical nodes");
    assert!(
        steps < 100,
        "shared DAG discovery remains bounded by source edges"
    );
    let mut copy = traversal.copy.take().unwrap();
    assert_eq!(copy.role_words(0), Some(256_000));
    assert_eq!(copy.role_words(1), Some(256_000));
    assert_eq!(copy.role_words(2), Some(0));
    assert_eq!(copy.role_words(3), None);
    assert!(
        traversal.next_word_offset < 100,
        "fee saturation never sets physical extent"
    );
    drop(copy.try_admit_literal_areas().unwrap());
    owner.close();
}

#[test]
fn selected_send_literal_claims_are_final_and_retirement_invalidates_output() {
    let domain = Domain::new();
    let cohort = domain
        .lease
        .activate_module_literal_image(
            &[ModuleLiteralInput::etf(&EtfTerm::Tuple(vec![
                EtfTerm::SmallInteger(31),
            ]))],
            module_literal_activation_identity(),
            |atom| Ok::<_, core::convert::Infallible>(atom_registry::intern_atom(&atom)),
        )
        .unwrap();
    let area = cohort.resident_literal_area().unwrap().clone();
    area.enable_admission().unwrap();
    let mut owner = RegionSetOwner::build_empty(&domain.lease).unwrap();
    let literal = owner
        .install_prepared_same_vm_module_literal_batch(
            &domain.lease,
            Box::new([]),
            prepare_module_literal_batch(&cohort, &[0], &domain.lease),
            RegionSetFragmentInstallVHeapBase::default(),
        )
        .unwrap()
        .exported_roots[0];
    let before = owner_projection_state(&owner);
    let mut session = owner
        .start_selected_send_root_group_detach(
            &domain.lease,
            vec![literal, literal],
            vec![
                SelectedSendCopyRole::PayloadLitopt,
                SelectedSendCopyRole::Ordinary,
            ],
        )
        .unwrap();
    loop {
        let step = owner.advance_fragment_root_batch_detach(&domain.lease, &mut session);
        match step.result.unwrap() {
            RegionSetFragmentDetachProgress::Pending => {
                assert_eq!(
                    area.outstanding_admissions(),
                    0,
                    "suspended discovery does not gate release"
                );
            }
            RegionSetFragmentDetachProgress::Ready => break,
        }
    }
    let mut publication = owner
        .prepare_fragment_root_batch_detach_publication(&domain.lease, session)
        .unwrap();
    let mut copy = publication.take_selected_send_copy_observation().unwrap();
    assert_eq!(copy.role_words(0), Some(0));
    assert_eq!(copy.role_words(1), Some(2));
    let claims = copy.try_admit_literal_areas().unwrap();
    assert_eq!(
        area.outstanding_admissions(),
        1,
        "deduplicate the actual Area source"
    );
    drop(claims);
    assert_eq!(area.outstanding_admissions(), 0);
    area.close_admission();
    assert!(matches!(
        copy.try_admit_literal_areas(),
        Err(SelectedSendLiteralAdmissionFailure::NeedsReprice)
    ));
    assert_eq!(
        copy.role_words(0),
        None,
        "retired borrowed output cannot publish at its stale fee"
    );
    assert_eq!(area.outstanding_admissions(), 0);
    assert_eq!(before, owner_projection_state(&owner));
    drop(publication);
    owner.close();
}

#[test]
fn selected_send_observer_prices_actual_literal_area_hamt_private_allocations() {
    let domain = Domain::new();
    let map = EtfTerm::Map(
        (0..128)
            .map(|value| {
                (
                    EtfTerm::SmallInteger(value),
                    EtfTerm::SmallInteger(value + 1),
                )
            })
            .collect(),
    );
    let cohort = domain
        .lease
        .activate_module_literal_image(
            &[ModuleLiteralInput::etf(&map)],
            module_literal_activation_identity(),
            |atom| Ok::<_, core::convert::Infallible>(atom_registry::intern_atom(&atom)),
        )
        .unwrap();
    let area = cohort.resident_literal_area().unwrap().clone();
    area.enable_admission().unwrap();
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
    let expected = owner
        .with_term_ref(&domain.lease, root, |term| term.flat_copy_words())
        .unwrap()
        .unwrap();
    let mut session = owner
        .start_selected_send_root_group_detach(
            &domain.lease,
            vec![root, root],
            vec![
                SelectedSendCopyRole::PayloadLitopt,
                SelectedSendCopyRole::Ordinary,
            ],
        )
        .unwrap();
    loop {
        let step = owner.advance_fragment_root_batch_detach(&domain.lease, &mut session);
        assert!(step.work_performed <= 1);
        assert_eq!(area.outstanding_admissions(), 0);
        if step.result.unwrap() == RegionSetFragmentDetachProgress::Ready {
            break;
        }
    }
    let mut publication = owner
        .prepare_fragment_root_batch_detach_publication(&domain.lease, session)
        .unwrap();
    assert!(publication.traversal.nodes.iter().any(|node| matches!(
        node.selection,
        RegionSetDetachSelection::PrivateMap(DirectMapAllocationLink::LiteralArea { .. })
    )));
    let mut copy = publication.take_selected_send_copy_observation().unwrap();
    assert_eq!(copy.role_words(0), Some(0));
    assert_eq!(copy.role_words(1), Some(expected as usize));
    let claims = copy.try_admit_literal_areas().unwrap();
    assert_eq!(area.outstanding_admissions(), 1);
    drop(claims);
    assert_eq!(area.outstanding_admissions(), 0);
    drop(publication);
    owner.close();
}

fn finish_selected_owned_for_test(
    owner: &mut RegionSetOwner,
    lease: &SchedulerTermLease,
    session: &mut RegionSetFragmentDetachSession,
) -> (Vec<OwnedTerm>, SelectedSendCopyObservation) {
    for _ in 0..100_000 {
        let step = owner.advance_fragment_root_batch_detach(lease, session);
        assert!(
            step.work_performed <= 1,
            "each source/output step is bounded"
        );
        if step.result.unwrap() == RegionSetFragmentDetachProgress::Ready {
            return owner
                .finish_selected_owned_send_preparation(lease, session)
                .result
                .unwrap();
        }
    }
    panic!("selected immutable preparation must complete");
}

#[test]
fn selected_owned_send_preserves_immediate_roles_and_refused_inputs() {
    let domain = Domain::new();
    let mut owner = RegionSetOwner::build_empty(&domain.lease).unwrap();
    for count in [1, 2] {
        let mut inputs: Vec<_> = (0..count)
            .map(|index| OwnedTerm::portable_small(31 + index as i64).unwrap())
            .collect();
        let purposes = if count == 1 {
            vec![SelectedSendCopyRole::PayloadLitopt]
        } else {
            vec![
                SelectedSendCopyRole::PayloadLitopt,
                SelectedSendCopyRole::Ordinary,
            ]
        };
        owner_fragment::reject_next_detach_core_admission();
        assert!(matches!(
            owner.start_selected_owned_send_preparation(
                &domain.lease,
                &mut inputs,
                purposes.clone()
            ),
            Err(RegionSetFragmentDetachRejection::AllocationFailure)
        ));
        assert_eq!(inputs.len(), count);
        for (index, input) in inputs.iter().enumerate() {
            assert_eq!(input.as_portable_small(), Some(31 + index as i64));
        }
        let before = owner_projection_state(&owner);
        let mut session = owner
            .start_selected_owned_send_preparation(&domain.lease, &mut inputs, purposes)
            .unwrap();
        assert!(inputs.is_empty());
        let (output, mut observation) =
            finish_selected_owned_for_test(&mut owner, &domain.lease, &mut session);
        assert_eq!(output.len(), count);
        assert_eq!(
            session.core[0].original.as_ref().unwrap().inputs.len(),
            count
        );
        for (index, value) in output.iter().enumerate() {
            assert_eq!(value.as_portable_small(), Some(31 + index as i64));
            assert_eq!(observation.role_words(index), Some(0));
        }
        assert_eq!(observation.role_words(count), None);
        drop(observation.try_admit_literal_areas().unwrap());
        assert_eq!(before, owner_projection_state(&owner));
        session.into_cancellation().retire().unwrap();
    }
    owner.close();
}

#[test]
fn selected_owned_send_replaces_retired_literal_output_and_preserves_aliases() {
    let domain = Domain::new();
    let (mut owner, root) = literal_area_detach_fixture(&domain, 1, 1, Some(0));
    let mut retirement = None;
    let detached = owner
        .detach_fragment_root_batch(&domain.lease, &[root], &mut retirement)
        .result
        .unwrap();
    let input = detached
        .fragment
        .into_owned_roots()
        .unwrap()
        .into_terms()
        .next()
        .unwrap();
    assert!(retirement.is_none());
    let original = input.clone_persistent_root_for_semantics();
    let original_edge = original.fragment_root().unwrap();
    let original_identity = original_edge.fragment_identity();
    let backing = original_edge.projection().unwrap().0;
    let original_object = original_edge.resolve().unwrap();
    let first = backing.object_fields(original_object).unwrap()[0];
    let DecodedFragmentStorageWord::Local(first) = first.decode().unwrap() else {
        panic!("literal child is represented in the detached cohort");
    };
    let literal = backing.resolve_reference(first).unwrap();
    let mut next = 0;
    let origin = loop {
        match original_edge.literal_copy_origin_step(literal, next) {
            Some(Some((origin, _))) => break origin,
            Some(None) => panic!("detach preserves the original literal source"),
            None => next += 1,
        }
    };
    let area = origin.resident_area().unwrap().clone();
    let mut inputs = vec![input.clone(), input];
    let purposes = vec![
        SelectedSendCopyRole::PayloadLitopt,
        SelectedSendCopyRole::Ordinary,
    ];
    let mut session = owner
        .start_selected_owned_send_preparation(&domain.lease, &mut inputs, purposes.clone())
        .unwrap();
    let (unchanged, mut observation) =
        finish_selected_owned_for_test(&mut owner, &domain.lease, &mut session);
    assert_eq!(observation.role_words(0), Some(3));
    assert_eq!(observation.role_words(1), Some(7));
    for value in &unchanged {
        assert_eq!(
            value
                .clone_persistent_root_for_semantics()
                .fragment_root()
                .unwrap()
                .fragment_identity(),
            original_identity
        );
    }
    assert_eq!(area.outstanding_admissions(), 0);
    drop(observation.try_admit_literal_areas().unwrap());
    session.into_cancellation().retire().unwrap();
    area.close_admission();
    assert!(matches!(
        observation.try_admit_literal_areas(),
        Err(SelectedSendLiteralAdmissionFailure::NeedsReprice)
    ));
    let mut inputs = unchanged;
    let mut session = owner
        .start_selected_owned_send_preparation(&domain.lease, &mut inputs, purposes)
        .unwrap();
    // Immutable source work survives actual owner collections without restarting.
    let mut pending_steps = 0;
    loop {
        let step = owner.advance_fragment_root_batch_detach(&domain.lease, &mut session);
        assert!(step.work_performed <= 1);
        assert_eq!(area.outstanding_admissions(), 0);
        if step.result.unwrap() == RegionSetFragmentDetachProgress::Ready {
            break;
        }
        pending_steps += 1;
        if pending_steps % 17 == 0 {
            owner
                .compact_stopped_roots(&domain.lease, RegionSetCollectionKind::Full, &mut [])
                .unwrap();
        }
        assert!(pending_steps < 10_000);
    }
    let (output, mut repriced) = owner
        .finish_selected_owned_send_preparation(&domain.lease, &mut session)
        .result
        .unwrap();
    assert_eq!(output.len(), 2);
    assert_eq!(repriced.role_words(0), Some(7));
    assert_eq!(repriced.role_words(1), Some(7));
    drop(repriced.try_admit_literal_areas().unwrap());
    let replacement = output[0].clone_persistent_root_for_semantics();
    let edge = replacement.fragment_root().unwrap();
    assert_ne!(edge.fragment_identity(), original_identity);
    assert_eq!(
        output[1]
            .clone_persistent_root_for_semantics()
            .fragment_root()
            .unwrap()
            .fragment_identity(),
        edge.fragment_identity()
    );
    let backing = edge.projection().unwrap().0;
    let object = edge.resolve().unwrap();
    let left = backing.object_fields(object).unwrap()[0];
    assert_eq!(
        left,
        backing.object_fields(object).unwrap()[1],
        "replacement keeps the shared literal child"
    );
    let DecodedFragmentStorageWord::Local(left) = left.decode().unwrap() else {
        panic!("copied child remains a real local tuple")
    };
    let child = backing.resolve_reference(left).unwrap();
    assert!(
        matches!(edge.literal_copy_origin_step(child, 0), Some(None)),
        "the replacement no longer depends on the retired Area"
    );
    assert_eq!(
        backing.object_fields(child).unwrap()[0].decode().unwrap(),
        DecodedFragmentStorageWord::Small(0)
    );
    assert_eq!(original_edge.fragment_identity(), original_identity);
    session.into_cancellation().retire().unwrap();
    owner.close();
}

#[test]
fn selected_owned_send_keeps_live_map_origins_and_export_fun_during_replacement() {
    for pairs in [4, 128] {
        let domain = Domain::new();
        let mut owner = RegionSetOwner::build_empty(&domain.lease).unwrap();
        let mut literal_roots = Vec::new();
        let mut areas = Vec::new();
        for value in [
            EtfTerm::Tuple(vec![EtfTerm::SmallInteger(31)]),
            EtfTerm::Map(
                (0..pairs)
                    .map(|index| (EtfTerm::Integer(index), EtfTerm::Integer(index + 1)))
                    .collect(),
            ),
        ] {
            let cohort = domain
                .lease
                .activate_module_literal_image(
                    &[ModuleLiteralInput::etf(&value)],
                    module_literal_activation_identity(),
                    |atom| Ok::<_, core::convert::Infallible>(atom_registry::intern_atom(&atom)),
                )
                .unwrap();
            let area = cohort.resident_literal_area().unwrap().clone();
            area.enable_admission().unwrap();
            let installed = owner
                .install_prepared_same_vm_module_literal_batch(
                    &domain.lease,
                    literal_roots.clone().into_boxed_slice(),
                    prepare_module_literal_batch(&cohort, &[0], &domain.lease),
                    RegionSetFragmentInstallVHeapBase::default(),
                )
                .unwrap();
            if let Some(rewritten) = installed.rewritten_existing_roots {
                literal_roots = rewritten.into_vec();
            }
            literal_roots.push(installed.exported_roots[0]);
            areas.push(area);
        }
        let map_words = owner
            .with_term_ref(&domain.lease, literal_roots[1], |term| {
                term.flat_copy_words()
            })
            .unwrap()
            .unwrap() as usize;
        let plan = PreparedTermBuildPlan::build(2, |builder, roots| {
            let retired = builder.existing(roots.get(0).unwrap())?;
            let live_map = builder.existing(roots.get(1).unwrap())?;
            let fun = builder.external_fun(Atom::known("erlang"), Atom::known("self"), 0)?;
            let result = builder.tuple(&[retired, live_map, fun, fun])?;
            builder.select_result(result)
        })
        .unwrap()
        .prepare_same_vm_process_term_build(
            |atom| Ok::<_, core::convert::Infallible>(atom_registry::intern_atom(&atom)),
            TermBuildRootMap::from_complete_inventory_ordinals(2, Box::new([0, 1])).unwrap(),
        )
        .unwrap();
        let root = owner
            .install_prepared_term_build(
                &domain.lease,
                literal_roots.into_boxed_slice(),
                RegionSetFragmentInstallVHeapBase::default(),
                plan,
            )
            .unwrap()
            .exported_root;
        let input = owner
            .detach_fragment_root_batch_for_test(&domain.lease, &[root])
            .result
            .unwrap()
            .fragment
            .into_owned_roots()
            .unwrap()
            .into_terms()
            .next()
            .unwrap();
        areas[0].close_admission();
        for inline_payload in [false, true] {
            let mut inputs = vec![
                if inline_payload {
                    OwnedTerm::portable_small(9).unwrap()
                } else {
                    input.clone()
                },
                input.clone(),
            ];
            let mut session = owner
                .start_selected_owned_send_preparation(
                    &domain.lease,
                    &mut inputs,
                    vec![
                        SelectedSendCopyRole::PayloadLitopt,
                        SelectedSendCopyRole::Ordinary,
                    ],
                )
                .unwrap();
            let (output, mut observation) =
                finish_selected_owned_for_test(&mut owner, &domain.lease, &mut session);
            assert_eq!(output.len(), 2);
            assert_eq!(
                observation.role_words(0),
                Some(if inline_payload { 0 } else { 7 })
            );
            assert_eq!(observation.role_words(1), Some(11 + map_words));
            if inline_payload {
                assert_eq!(output[0].as_portable_small(), Some(9));
            }
            assert_eq!(areas[1].outstanding_admissions(), 0);
            let claims = observation.try_admit_literal_areas().unwrap();
            assert_eq!(areas[0].outstanding_admissions(), 0);
            assert_eq!(areas[1].outstanding_admissions(), 1);
            drop(claims);
            let root = output[1].clone_persistent_root_for_semantics();
            let edge = root.fragment_root().unwrap();
            let (backing, root) = edge.projection().unwrap();
            let fields = backing.object_fields(root).unwrap();
            assert_eq!(fields[2], fields[3]);
            let child = |word: FragmentStorageWord| {
                let DecodedFragmentStorageWord::Local(reference) = word.decode().unwrap() else {
                    panic!("tuple child remains compound")
                };
                backing.resolve_reference(reference).unwrap()
            };
            assert_eq!(
                backing.fun_projection(child(fields[2])).unwrap().carrier,
                FunCarrier::GlobalExport,
                "owning replacement preserves global literal funs"
            );
            assert!(matches!(
                edge.literal_copy_origin_step(child(fields[0]), 0),
                Some(None) | None
            ));
            let live_map = child(fields[1]);
            let mut origin_index = 0;
            loop {
                match edge.literal_copy_origin_step(live_map, origin_index) {
                    Some(Some((origin, _))) => {
                        assert!(origin.matches_literal_area(&areas[1]));
                        break;
                    }
                    Some(None) => panic!("live map keeps its actual origin"),
                    None => origin_index += 1,
                }
            }
            session.into_cancellation().retire().unwrap();
        }
        owner.close();
    }
}

#[test]
fn selected_owned_send_prices_local_reference_shells_at_send_cutoff() {
    let domain = Domain::new();
    let reference = domain.vm.mint_ref_words(&[41, 43, 47]).unwrap();
    let reference_words = reference.beam_heap_words() as usize;
    let mut owner = RegionSetOwner::build_empty(&domain.lease).unwrap();
    let plan = PreparedTermBuildPlan::build(0, |builder, _| {
        let reference = builder.reference(reference.clone())?;
        let result = builder.tuple(&[reference; 15])?;
        builder.select_result(result)
    })
    .unwrap()
    .prepare_same_vm_process_term_build(
        |_| -> Result<AtomIndex, core::convert::Infallible> { unreachable!() },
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
    let value = owner
        .detach_fragment_root_batch_for_test(&domain.lease, &[root])
        .result
        .unwrap()
        .fragment
        .into_owned_roots()
        .unwrap()
        .into_terms()
        .next()
        .unwrap();
    let mut inputs = vec![value.clone(), value];
    let mut session = owner
        .start_selected_owned_send_preparation(
            &domain.lease,
            &mut inputs,
            vec![
                SelectedSendCopyRole::PayloadLitopt,
                SelectedSendCopyRole::Ordinary,
            ],
        )
        .unwrap();
    let (output, observation) =
        finish_selected_owned_for_test(&mut owner, &domain.lease, &mut session);
    assert_eq!(output.len(), 2);
    let expected = 16 + 15 * reference_words;
    assert_eq!(expected, 61);
    assert_eq!(observation.role_words(0), Some(expected));
    assert_eq!(observation.role_words(1), Some(expected));
    assert!(
        expected <= 64,
        "physical Fragment ID words cannot trigger a send fee"
    );
    session.into_cancellation().retire().unwrap();
    owner.close();
}

#[test]
fn selected_owned_send_recovers_original_inputs_after_failed_advance() {
    let domain = Domain::new();
    let fragments = HamtFragmentDomain::new(&domain.vm);
    let (fragment, _) = fragments.sealed_tuple(&[7; 80]);
    let input = fragment
        .into_owned_roots()
        .unwrap()
        .into_terms()
        .next()
        .unwrap();
    let identity = input
        .clone_persistent_root_for_semantics()
        .fragment_root()
        .unwrap()
        .fragment_identity();
    let mut owner = RegionSetOwner::build_empty(&domain.lease).unwrap();
    let purposes = vec![SelectedSendCopyRole::PayloadLitopt];
    let mut inputs = vec![input];
    let mut session = owner
        .start_selected_owned_send_preparation(&domain.lease, &mut inputs, purposes.clone())
        .unwrap();
    while session.core[0].traversal.is_none() {
        assert_eq!(
            owner
                .advance_fragment_root_batch_detach(&domain.lease, &mut session)
                .result
                .unwrap(),
            RegionSetFragmentDetachProgress::Pending
        );
    }
    let failed = owner.advance_fragment_root_batch_detach_with_faults(
        &domain.lease,
        &mut session,
        RegionSetFragmentDetachFaultSelector::selected(
            RegionSetFragmentDetachFaultPoint::ReachableNodeAllocation,
        ),
    );
    assert_eq!(
        failed.result,
        Err(RegionSetFragmentDetachRejection::AllocationFailure)
    );
    assert_eq!(session.core[0].traversal.as_ref().unwrap().root_cursor, 1);
    assert!(
        owner
            .advance_fragment_root_batch_detach(&domain.lease, &mut session)
            .result
            .is_err(),
        "a withdrawn frontier cannot certify a default zero fee"
    );
    let mut inputs = session.take_selected_owned_send_sources().unwrap();
    assert_eq!(inputs.len(), 1);
    assert_eq!(
        inputs[0]
            .clone_persistent_root_for_semantics()
            .fragment_root()
            .unwrap()
            .fragment_identity(),
        identity
    );
    assert!(session.take_selected_owned_send_sources().is_none());
    session.into_cancellation().retire().unwrap();
    let mut restarted = owner
        .start_selected_owned_send_preparation(&domain.lease, &mut inputs, purposes)
        .unwrap();
    let (output, copy) = finish_selected_owned_for_test(&mut owner, &domain.lease, &mut restarted);
    assert_eq!(copy.role_words(0), Some(81));
    assert_eq!(
        output[0]
            .clone_persistent_root_for_semantics()
            .fragment_root()
            .unwrap()
            .fragment_identity(),
        identity
    );
    assert!(restarted.take_selected_owned_send_sources().is_none());
    restarted.into_cancellation().retire().unwrap();
    owner.close();
}

#[test]
fn selected_owned_send_reprices_actual_store_maps_with_retired_children() {
    use crate::execution_word::persistent_map_store::PersistentNestedStoreEdge;

    for pairs in [4, 128] {
        let domain = Domain::new();
        let (mut owner, resident_root) = literal_area_detach_fixture(&domain, 1, 1, Some(0));
        let value = owner
            .detach_fragment_root_batch_for_test(&domain.lease, &[resident_root])
            .result
            .unwrap()
            .fragment
            .into_owned_roots()
            .unwrap()
            .into_terms()
            .next()
            .unwrap();
        let value = value.clone_persistent_root_for_semantics();
        let edge = value.fragment_root().unwrap();
        let (backing, root) = edge.projection().unwrap();
        let DecodedFragmentStorageWord::Local(reference) =
            backing.object_fields(root).unwrap()[0].decode().unwrap()
        else {
            panic!("the runtime tuple retains its literal child")
        };
        let literal = backing.resolve_reference(reference).unwrap();
        let mut index = 0;
        let area = loop {
            match edge.literal_copy_origin_step(literal, index) {
                Some(Some((origin, _))) => break origin.resident_area().unwrap(),
                Some(None) => panic!("the original child retains its Area"),
                None => index += 1,
            }
        };
        drop(value);
        let mut store = PersistentMapStore::new_dynamic(domain.vm.clone());
        for key in 0..pairs {
            // The independent put producer requires a unique input cohort.
            // Each actual detach owns its runtime wrapper while preserving
            // the same original Area source inside that wrapper.
            let entry = owner
                .detach_fragment_root_batch_for_test(&domain.lease, &[resident_root])
                .result
                .unwrap()
                .fragment
                .into_owned_roots()
                .unwrap()
                .into_terms()
                .next()
                .unwrap();
            let value = entry.clone_persistent_root_for_semantics();
            drop(entry);
            store = store
                .prepare_independent_put(
                    PersistentRoot::inline(PortableImmediate::small(key).unwrap()),
                    value,
                )
                .unwrap()
                .into_point_parts()
                .0;
        }
        let input = PersistentRoot::from_nested_store_edge(PersistentNestedStoreEdge::from_shared(
            Arc::new(store),
        ))
        .into_persistent_term_owned()
        .unwrap();
        let prepared = OwnedTerm::prepare_same_vm_process_import_batch(
            vec![input.clone()],
            |_| -> Result<AtomIndex, core::convert::Infallible> { unreachable!() },
        )
        .unwrap();
        let mut verifier = RegionSetOwner::build_empty(&domain.lease).unwrap();
        let expected_root = verifier
            .install_prepared_same_vm_owned_term_import_batch(
                &domain.lease,
                Box::new([]),
                prepared,
                RegionSetFragmentInstallVHeapBase::default(),
            )
            .unwrap()
            .exported_roots[0];
        let expected = verifier
            .with_term_ref(&domain.lease, expected_root, |term| term.flat_copy_words())
            .unwrap()
            .unwrap() as usize;
        area.close_admission();
        let mut inputs = vec![input];
        let mut session = owner
            .start_selected_owned_send_preparation(
                &domain.lease,
                &mut inputs,
                vec![SelectedSendCopyRole::PayloadLitopt],
            )
            .unwrap();
        let (output, mut copy) =
            finish_selected_owned_for_test(&mut owner, &domain.lease, &mut session);
        assert_eq!(output.len(), 1);
        assert_eq!(copy.role_words(0), Some(expected));
        drop(copy.try_admit_literal_areas().unwrap());
        assert_eq!(area.outstanding_admissions(), 0);
        let prepared = OwnedTerm::prepare_same_vm_process_import_batch(
            output,
            |_| -> Result<AtomIndex, core::convert::Infallible> { unreachable!() },
        )
        .unwrap();
        let mut copied = RegionSetOwner::build_empty(&domain.lease).unwrap();
        let root = copied
            .install_prepared_same_vm_owned_term_import_batch(
                &domain.lease,
                Box::new([]),
                prepared,
                RegionSetFragmentInstallVHeapBase::default(),
            )
            .unwrap()
            .exported_roots[0];
        assert_eq!(
            copied
                .with_term_ref(&domain.lease, root, |term| term.flat_copy_words())
                .unwrap()
                .unwrap() as usize,
            expected
        );
        let source = LiveB5Source::open_region_set_detach(&copied).unwrap();
        assert!(
            source
                .core
                .cold
                .iter()
                .all(|slot| !matches!(slot.record, ColdRecord::LiteralArea(_))),
            "owning replacement cannot retain the retired binding"
        );
        session.into_cancellation().retire().unwrap();
        verifier.close();
        copied.close();
        owner.close();
    }
}

pub(super) fn selected_scalar_copy_prices(
    owner: &RegionSetOwner,
    domain: &Domain,
    root: ExecutionWord,
) -> [usize; 2] {
    let mut session = owner
        .start_selected_send_root_group_detach(
            &domain.lease,
            vec![root, root],
            vec![
                SelectedSendCopyRole::PayloadLitopt,
                SelectedSendCopyRole::Ordinary,
            ],
        )
        .unwrap();
    let mut ready = false;
    for _ in 0..256 {
        if owner
            .advance_fragment_root_batch_detach(&domain.lease, &mut session)
            .result
            .unwrap()
            == RegionSetFragmentDetachProgress::Ready
        {
            ready = true;
            break;
        }
    }
    assert!(ready, "scalar detach completes within its fixed work bound");
    let mut publication = owner
        .prepare_fragment_root_batch_detach_publication(&domain.lease, session)
        .unwrap();
    let copy = publication.take_selected_send_copy_observation().unwrap();
    [copy.role_words(0).unwrap(), copy.role_words(1).unwrap()]
}

#[test]
fn selected_send_observer_prices_direct_local_ref_semantic_words() {
    let domain = Domain::new();
    for len in 1..=5 {
        let ids = vec![8; len];
        let identity = domain.vm.mint_ref_words(&ids).unwrap();
        let expected = identity.beam_heap_words() as usize;
        let mut owner = RegionSetOwner::build_empty(&domain.lease).unwrap();
        let plan = PreparedTermBuildPlan::build(0, |builder, _| {
            let reference = builder.reference(identity.clone())?;
            builder.select_result(reference)
        })
        .unwrap()
        .prepare_same_vm_process_term_build(
            |_| -> Result<AtomIndex, core::convert::Infallible> { unreachable!() },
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
        assert_eq!(
            selected_scalar_copy_prices(&owner, &domain, root),
            [expected; 2],
            "length {len}"
        );
        owner.close();
    }
}

#[test]
fn selected_send_observer_accepts_zero_word_local_pid() {
    let domain = Domain::new();
    let mut owner = RegionSetOwner::build_empty(&domain.lease).unwrap();
    let plan = PreparedTermBuildPlan::build(0, |builder, _| {
        let pid = builder.pid(domain.vm.mint_pid(17, 19).unwrap())?;
        builder.select_result(pid)
    })
    .unwrap()
    .prepare_same_vm_process_term_build(
        |_| -> Result<AtomIndex, core::convert::Infallible> { unreachable!() },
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
    assert_eq!(selected_scalar_copy_prices(&owner, &domain, root), [0; 2]);
    owner.close();
}

fn check_local_pid_detach_refresh_after_collection(prepared: bool) {
    let domain = Domain::new();
    let pid = domain.vm.mint_pid(7, 2).unwrap();
    let mut owner = RegionSetOwner::build_empty(&domain.lease).unwrap();
    let plan = PreparedTermBuildPlan::build(0, |builder, _| {
        let pid = builder.pid(pid.clone())?;
        let number = builder.small(17)?;
        let tuple = builder.tuple(&[pid, number])?;
        builder.select_result(tuple)
    })
    .unwrap()
    .prepare_same_vm_process_term_build(
        |_| -> Result<AtomIndex, core::convert::Infallible> { unreachable!() },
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
    let mut session = owner
        .start_owned_root_group_fragment_detach(&domain.lease, vec![root])
        .unwrap();
    let mut paused = false;
    for _ in 0..1000 {
        let at_phase = if prepared {
            session.core[0].prepared_output.is_some()
        } else {
            session.core[0].traversal.as_ref().is_some_and(|traversal| {
                traversal.nodes.iter().any(|node| {
                    matches!(node.coordinate, RegionSetDetachCoordinate::LocalPid { .. })
                })
            })
        };
        if at_phase {
            paused = true;
            break;
        }
        assert_eq!(
            owner
                .advance_fragment_root_batch_detach(&domain.lease, &mut session)
                .result
                .unwrap(),
            RegionSetFragmentDetachProgress::Pending
        );
    }
    assert!(
        paused,
        "the PID must be retained at the requested refresh boundary"
    );
    let original = owner.root_scan_identity(&domain.lease).unwrap();
    let mut roots = Vec::new();
    session.visit_roots_mut(|root| roots.push(*root));
    owner
        .compact_stopped_roots(&domain.lease, RegionSetCollectionKind::Full, &mut roots)
        .unwrap();
    assert!(!original.same_publication(&owner.root_scan_identity(&domain.lease).unwrap()));
    let mut rewritten = roots.into_iter();
    session.visit_roots_mut(|root| *root = rewritten.next().unwrap());
    assert!(rewritten.next().is_none());
    finish_fragment_detach_session_for_test(&owner, &domain.lease, &mut session);
    let mut publication = owner
        .prepare_fragment_root_batch_detach_publication(&domain.lease, session)
        .unwrap();
    let owned = publication.take_owned_roots().unwrap().collect::<Vec<_>>();
    owner
        .pin_fragment_root_batch_detach_publication(&domain.lease, &publication)
        .result
        .unwrap();
    drop(publication);
    owner.close();
    let prepared = OwnedTerm::prepare_same_vm_process_import_batch(
        owned,
        |_| -> Result<AtomIndex, core::convert::Infallible> { unreachable!() },
    )
    .unwrap();
    let mut receiver = RegionSetOwner::build_empty(&domain.lease).unwrap();
    let root = receiver
        .install_prepared_same_vm_owned_term_import_batch(
            &domain.lease,
            Box::new([]),
            prepared,
            RegionSetFragmentInstallVHeapBase::default(),
        )
        .unwrap()
        .exported_roots[0];
    let pid_word = receiver
        .with_owner_term_ref(root, |tuple| tuple.tuple_element_word(0))
        .unwrap()
        .unwrap()
        .unwrap();
    assert_eq!(
        pid_word.decode().unwrap(),
        DecodedExecutionWord::LocalPid { id: 7, serial: 2 }
    );
    assert_resident_pid(&receiver, pid_word, &pid);
    receiver.close();
}

#[test]
fn local_pid_detach_traversal_refresh_after_collection() {
    check_local_pid_detach_refresh_after_collection(false);
}

#[test]
fn local_pid_detach_prepared_refresh_after_collection() {
    check_local_pid_detach_refresh_after_collection(true);
}
