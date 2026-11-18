//! B5 lifecycle, retirement and direct build tests.

use super::*;

#[test]
fn magic_backing_credit_follows_shell_collection() {
    let domain = Domain::new();
    let identity = domain.vm.mint_ref_words(&[109, 113, 127]).unwrap();
    let payload = MagicPayload::with_save_hook_and_orig_size(
        Arc::new(TestMagicProgram {
            saves: Arc::new(AtomicUsize::new(0)),
            drops: Arc::new(AtomicUsize::new(0)),
            panic_payload_drops: None,
        }),
        track_magic_save,
        159,
    );
    let deferred = ContainedMagicRefDescriptor::deferred(identity, payload);
    assert_eq!(deferred.get().policy_charge_words(), 19);
    assert_eq!(deferred.get().policy_credited_words(), 0);
    assert_eq!(
        ContainedMagicRefDescriptor::duplicate(deferred.get())
            .get()
            .policy_credited_words(),
        0
    );
    let owner = RegionSetOwner::build(
        &domain.lease,
        FreshB5Input {
            young: FreshDirectInput::empty(),
            old: FreshDirectInput::empty(),
            resident_descriptors: vec![Some(ResidentDescriptorInput::MagicRef(deferred))]
                .into_boxed_slice(),
            descriptor_capacity: 1,
        },
    )
    .unwrap();
    let root = ExecutionWord::external(ExternalKind::Boxed, 1, 0).unwrap();
    let preserved = owner.collect_stopped(Box::new([root])).ok().unwrap();
    assert_eq!(preserved.report.young_binary_policy_words, 0);
    let source = LiveB5Source::open(&preserved.owner).unwrap();
    assert_eq!(
        source
            .record_pointer(0)
            .unwrap()
            .2
            .magic_ref()
            .policy_credited_words(),
        0
    );
    let collected = preserved
        .owner
        .collect_stopped_for(&domain.lease, preserved.roots, B5CollectionMode::Full, None)
        .ok()
        .unwrap();
    assert_eq!(collected.report.young_binary_policy_words, 19);
    let source = LiveB5Source::open(&collected.owner).unwrap();
    assert_eq!(
        source
            .record_pointer(0)
            .unwrap()
            .2
            .magic_ref()
            .policy_credited_words(),
        19
    );
    collected.owner.close();
}

#[test]
fn b5_minor_promotes_only_the_previous_young_survivors_after_growth() {
    let domain = Domain::new();
    let mut owner = RegionSetOwner::build(
        &domain.lease,
        FreshB5Input {
            young: direct_input_with_capacity(2, 4, DirectStartShape::Cons),
            old: FreshDirectInput::empty(),
            resident_descriptors: Box::new([]),
            descriptor_capacity: 0,
        },
    )
    .unwrap();
    let root = owner
        .direct_execution_word_for_test(DirectSpace::Young, 0, DirectKind::Cons)
        .unwrap();
    let first = owner
        .collect_stopped_for(
            &domain.lease,
            Box::new([root]),
            B5CollectionMode::Minor,
            None,
        )
        .ok()
        .expect("a fresh live cons survives its first minor collection");
    assert_eq!(
        first.owner.generation_word_lens(),
        (2, 0),
        "the first survivor remains young until the next minor collection"
    );

    let grown = first
        .owner
        .grow_stopped(
            first.roots,
            B5Growth {
                young_capacity: 16,
                old_capacity: 16,
                cold_capacity: 4,
            },
        )
        .ok()
        .expect("growth relocates the existing survivor boundary");
    owner = grown.owner;
    let old_backing = LiveB5Source::open(&owner)
        .unwrap()
        .core
        .old
        .words
        .as_ptr()
        .addr();
    let fresh = append_snapshot_cons_for_test(
        &mut owner,
        &grown.roots,
        0,
        ExecutionWord::small(17).unwrap(),
        RegionSetFragmentInstallVHeapBase::default(),
    )
    .expect("the fresh cons fits after the relocated survivor")
    .exported_root;
    let second = owner
        .collect_stopped_for(
            &domain.lease,
            Box::new([fresh]),
            B5CollectionMode::Minor,
            None,
        )
        .ok()
        .expect("both cons cells survive the second minor collection");
    assert_eq!(
        second.owner.generation_word_lens(),
        (2, 2),
        "only the prior survivor promotes; the later append remains young"
    );
    let after_minor = LiveB5Source::open(&second.owner).unwrap();
    assert_eq!(after_minor.core.old.words.as_ptr().addr(), old_backing);
    assert_eq!(after_minor.descriptor.old_len, 2);

    let full = second
        .owner
        .collect_stopped_for(&domain.lease, second.roots, B5CollectionMode::Full, None)
        .ok()
        .expect("full collection returns all retained cells to young space");
    assert_eq!(full.owner.generation_word_lens(), (4, 0));
    owner = full.owner;
    let fresh = append_snapshot_cons_for_test(
        &mut owner,
        &full.roots,
        0,
        ExecutionWord::small(23).unwrap(),
        RegionSetFragmentInstallVHeapBase::default(),
    )
    .expect("a new cons fits after the full-collection survivors")
    .exported_root;
    let after_full = owner
        .collect_stopped_for(
            &domain.lease,
            Box::new([fresh]),
            B5CollectionMode::Minor,
            None,
        )
        .ok()
        .expect("the next minor distinguishes full survivors from fresh data");
    assert_eq!(after_full.owner.generation_word_lens(), (2, 4));
    after_full.owner.close();
}

#[test]
fn b5_minor_keeps_an_existing_old_reservation_when_all_young_words_die() {
    let domain = Domain::new();
    let owner = RegionSetOwner::build(
        &domain.lease,
        FreshB5Input {
            young: direct_input_with_capacity(2, 4, DirectStartShape::Cons),
            old: direct_input_with_capacity(0, 4, DirectStartShape::Cons),
            resident_descriptors: Box::new([]),
            descriptor_capacity: 0,
        },
    )
    .unwrap();
    let before = LiveB5Source::open(&owner).unwrap();
    let core = core::ptr::from_ref(before.core).addr();
    let old_backing = before.core.old.words.as_ptr().addr();
    assert_eq!(before.descriptor.old_capacity, 4);

    let collected = owner
        .collect_stopped_for(
            &domain.lease,
            Box::new([nil_word()]),
            B5CollectionMode::Minor,
            None,
        )
        .ok()
        .expect("Minor keeps the source Old reservation despite a dead Young set");
    assert_eq!(collected.report.replacement.old_capacity, 4);
    let after = LiveB5Source::open(&collected.owner).unwrap();
    assert_eq!(core::ptr::from_ref(after.core).addr(), core);
    assert_eq!(after.core.old.words.as_ptr().addr(), old_backing);
    assert_eq!(after.descriptor.young_len, 0);
    assert_eq!(after.descriptor.old_len, 0);
    assert_eq!(after.descriptor.old_capacity, 4);
    collected.owner.close();
}

#[test]
fn b5_minor_keeps_old_cold_objects_but_collects_a_fresh_import_after_growth() {
    let domain = Domain::new();
    let fragments = HamtFragmentDomain::new(&domain.vm);
    let mut owner = RegionSetOwner::build_empty(&domain.lease).unwrap();
    let plan = PreparedTermBuildPlan::build(0, |builder, _roots| {
        let port = builder.port(Port::external(erly_symbols::Port::new(
            Atom::known("cold-port@identity.test"),
            77,
            0,
        )))?;
        builder.select_result(port)
    })
    .unwrap()
    .prepare_same_vm_process_term_build(
        |_| -> Result<AtomIndex, core::convert::Infallible> { unreachable!() },
        TermBuildRootMap::from_complete_inventory_ordinals(0, Box::new([])).unwrap(),
    )
    .unwrap();
    let original = owner
        .install_prepared_term_build(
            &domain.lease,
            Box::new([]),
            RegionSetFragmentInstallVHeapBase::default(),
            plan,
        )
        .unwrap();
    let first = owner
        .collect_stopped_for(
            &domain.lease,
            Box::new([original.exported_root]),
            B5CollectionMode::Minor,
            None,
        )
        .ok()
        .expect("only the original cold object survives its first minor");
    assert_eq!(first.report.replacement.cold_len, 1);
    let descriptor = LiveB5Source::open(&first.owner).unwrap().descriptor;
    let grown = first
        .owner
        .grow_stopped(
            first.roots,
            B5Growth {
                young_capacity: descriptor.young_capacity + 32,
                old_capacity: descriptor.old_capacity + 16,
                cold_capacity: descriptor.cold_capacity + 8,
            },
        )
        .ok()
        .expect("cold survivor age survives stopped growth");
    let transit = grown
        .owner
        .prepare_fragment_heap_copy_transit(&domain.lease, fragments.sealed_local_identity_graph())
        .unwrap();
    let imported = grown
        .owner
        .install_fragment_copy(&domain.lease, grown.roots, transit)
        .unwrap_or_else(|_| panic!("a later fresh cold port is imported"));
    let imported_source = LiveB5Source::open(&imported.owner).unwrap();
    let imported_generation = imported_source.core.cold[1].generation;
    assert_eq!(imported_source.core.cold.len(), 2);
    let second = imported
        .owner
        .collect_stopped_for(
            &domain.lease,
            Box::new([imported.existing_roots[0], imported.exported_roots[3]]),
            B5CollectionMode::Minor,
            None,
        )
        .ok()
        .expect("the original cold object matures while the fresh import stays young");
    assert_eq!(second.report.replacement.cold_len, 2);
    let unrooted = second
        .owner
        .collect_stopped_for(&domain.lease, Box::new([]), B5CollectionMode::Minor, None)
        .ok()
        .expect("a minor retains old cold storage without a caller root");
    assert_eq!(
        unrooted.report.replacement.cold_len, 2,
        "Minor keeps the old cold object's ordinal and vacates newer import slots"
    );
    let source = LiveB5Source::open(&unrooted.owner).unwrap();
    assert_eq!(source.core.cold_occupied, 1);
    assert!(source.core.cold[1].record.is_vacant());
    assert_eq!(
        source.core.cold[1].generation,
        imported_generation.successor().unwrap()
    );
    let reference = unrooted
        .owner
        .descriptor_reference(NonZeroU32::MIN)
        .unwrap();
    let ResidentDescriptorView::Port(port) = unrooted.owner.project_descriptor(reference).unwrap()
    else {
        panic!("the surviving cold object is the original port")
    };
    assert_eq!(port.identity.id(), 77);
    let full = unrooted
        .owner
        .collect_stopped_for(
            &domain.lease,
            Box::new([external_word(1)]),
            B5CollectionMode::Full,
            None,
        )
        .ok()
        .expect("full collection resets the retained old integer to young");
    assert_eq!(full.report.replacement.cold_len, 1);
    let after_full = full
        .owner
        .collect_stopped_for(&domain.lease, Box::new([]), B5CollectionMode::Minor, None)
        .ok()
        .expect("a minor can reclaim an unrooted full-collection survivor");
    let source = LiveB5Source::open(&after_full.owner).unwrap();
    assert_eq!(source.descriptor.cold_len, 1);
    assert_eq!(source.core.cold_occupied, 0);
    assert!(source.core.cold[0].record.is_vacant());
    after_full.owner.close();
}

#[test]
fn b5_minor_preserves_survivor_age_after_compacting_a_dead_prefix_object() {
    let domain = Domain::new();
    let owner = RegionSetOwner::build(
        &domain.lease,
        FreshB5Input {
            young: direct_input_with_capacity(4, 8, DirectStartShape::Cons),
            old: FreshDirectInput::empty(),
            resident_descriptors: Box::new([]),
            descriptor_capacity: 0,
        },
    )
    .unwrap();
    let first = owner
        .direct_execution_word_for_test(DirectSpace::Young, 0, DirectKind::Cons)
        .unwrap();
    let second = owner
        .direct_execution_word_for_test(DirectSpace::Young, 2, DirectKind::Cons)
        .unwrap();
    let survivors = owner
        .collect_stopped_for(
            &domain.lease,
            Box::new([first, second]),
            B5CollectionMode::Minor,
            None,
        )
        .ok()
        .expect("both original cons cells become young survivors");
    let mut owner = survivors.owner;
    let fresh = append_snapshot_cons_for_test(
        &mut owner,
        &survivors.roots,
        1,
        ExecutionWord::small(31).unwrap(),
        RegionSetFragmentInstallVHeapBase::default(),
    )
    .unwrap()
    .exported_root;
    let compacted = owner
        .collect_stopped(Box::new([fresh]))
        .ok()
        .expect("compaction removes only the unreachable prior survivor");
    assert_eq!(compacted.owner.generation_word_lens(), (4, 0));
    assert_eq!(
        LiveB5Source::open(&compacted.owner)
            .unwrap()
            .descriptor
            .young_survivor_words,
        2
    );
    let promoted = compacted
        .owner
        .collect_stopped_for(
            &domain.lease,
            compacted.roots,
            B5CollectionMode::Minor,
            None,
        )
        .ok()
        .expect("only the retained prior survivor promotes after compaction");
    assert_eq!(promoted.owner.generation_word_lens(), (2, 2));
    promoted.owner.close();
}

#[test]
fn b5_minor_refusal_preserves_original_survivor_and_cold_ages() {
    for fault in [
        RelocationFaultPoint::AfterReachability,
        RelocationFaultPoint::AfterDescriptor,
        RelocationFaultPoint::AfterRootRewrite(1),
        RelocationFaultPoint::BeforeCandidateValidation,
        RelocationFaultPoint::AfterCandidateValidation,
        RelocationFaultPoint::BeforeSwap,
    ] {
        let domain = Domain::new();
        let mut owner = RegionSetOwner::build(
            &domain.lease,
            FreshB5Input {
                young: direct_input_with_capacity(2, 8, DirectStartShape::Cons),
                old: FreshDirectInput::empty(),
                resident_descriptors: Box::new([Some(cold_integer(7))]),
                descriptor_capacity: 2,
            },
        )
        .unwrap();
        owner
            .overwrite_direct_execution_for_test(DirectSpace::Young, 0, external_word(1))
            .unwrap();
        let root = owner
            .direct_execution_word_for_test(DirectSpace::Young, 0, DirectKind::Cons)
            .unwrap();
        let first = owner
            .collect_stopped_for(
                &domain.lease,
                Box::new([root]),
                B5CollectionMode::Minor,
                None,
            )
            .ok()
            .expect("the original graph establishes survivor metadata");
        let mut owner = first.owner;
        let root = append_snapshot_cons_for_test(
            &mut owner,
            &first.roots,
            0,
            ExecutionWord::small(37).unwrap(),
            RegionSetFragmentInstallVHeapBase::default(),
        )
        .unwrap()
        .exported_root;
        let before = owner_projection_state(&owner);
        assert_eq!(before.descriptor.young_survivor_words, 2);
        assert_eq!(before.cold_ages.as_ref(), [HeapObjectAge::Survivor]);
        let failure = owner
            .collect_stopped_inner(
                Some(&domain.lease),
                Box::new([root]),
                B5CollectionMode::Minor,
                None,
                RelocationFaultSelector::selected(fault),
            )
            .err()
            .expect("every selected promotion boundary refuses before publication");
        assert!(
            matches!(failure.rejection, B5RelocationRejection::Injected(observed) if observed == fault)
        );
        assert_eq!(failure.roots.as_ref(), [root]);
        assert_eq!(owner_projection_state(&failure.owner), before);
        failure.owner.close();
    }
}

#[test]
fn b5_retirement_contains_panicking_descriptor_and_panic_payload_drop() {
    let domain = Domain::new();
    let manifest_drops = Arc::new(AtomicUsize::new(0));
    let lease = panicking_native_binary_lease(Arc::clone(&manifest_drops));
    let owner = RegionSetOwner::build(
        &domain.lease,
        FreshB5Input {
            young: FreshDirectInput::empty(),
            old: FreshDirectInput::empty(),
            resident_descriptors: vec![
                Some(native_resource_binary_descriptor(
                    BinaryLeaseGeneration::Young,
                    lease,
                )),
                Some(cold_integer(5)),
            ]
            .into_boxed_slice(),
            descriptor_capacity: 2,
        },
    )
    .unwrap();
    let weak_with_old_header = domain.lease.domain_weak_count();
    reset_test_lifecycle();
    let payload_before = test_lifecycle().hostile_panic_payload_drops;
    let success = owner
        .collect_stopped(Box::new([]))
        .ok()
        .expect("a retirement panic cannot retract the committed collection");
    assert_eq!(
        success.retirement_incident,
        Some(B5RetirementIncident::Descriptor(0))
    );
    assert!(success.roots.is_empty());
    assert_eq!(manifest_drops.load(Ordering::SeqCst), 1);
    assert_eq!(
        test_lifecycle().hostile_panic_payload_drops - payload_before,
        0
    );
    let snapshot = test_lifecycle();
    assert_eq!(snapshot.deallocations, 1);
    assert_eq!(snapshot.initialized_records_dropped, 1);
    assert_eq!(snapshot.relocation_commits, 1);
    assert!(success.owner.owner_identity().is_ok());
    assert_eq!(
        domain.lease.domain_weak_count(),
        weak_with_old_header,
        "the old header edge retires while the replacement retains one edge",
    );
    success.owner.close();
    assert_eq!(
        domain.lease.domain_weak_count(),
        weak_with_old_header - 1,
        "terminal retirement releases the replacement header edge",
    );
    assert_eq!(test_lifecycle().deallocations, 2);
    assert_eq!(manifest_drops.load(Ordering::SeqCst), 1);
    assert_eq!(
        test_lifecycle().hostile_panic_payload_drops - payload_before,
        0
    );

    let manifest_drops = Arc::new(AtomicUsize::new(0));
    let lease = panicking_native_binary_lease(Arc::clone(&manifest_drops));
    let owner = RegionSetOwner::build(
        &domain.lease,
        FreshB5Input {
            young: FreshDirectInput::empty(),
            old: FreshDirectInput::empty(),
            resident_descriptors: vec![
                Some(native_resource_binary_descriptor(
                    BinaryLeaseGeneration::Young,
                    lease,
                )),
                Some(cold_integer(7)),
            ]
            .into_boxed_slice(),
            descriptor_capacity: 2,
        },
    )
    .unwrap();
    let weak_with_terminal_header = domain.lease.domain_weak_count();
    let before = test_lifecycle();
    owner.close();
    let after = test_lifecycle();
    assert_eq!(manifest_drops.load(Ordering::SeqCst), 1);
    assert_eq!(
        test_lifecycle().hostile_panic_payload_drops - payload_before,
        0
    );
    assert_eq!(
        domain.lease.domain_weak_count(),
        weak_with_terminal_header - 1,
        "descriptor panic cannot skip terminal header retirement",
    );
    assert_eq!(after.deallocations, before.deallocations + 1);
    assert_eq!(
        after.initialized_records_dropped,
        before.initialized_records_dropped + 1
    );
    assert_eq!(
        after.close_terminalizations,
        before.close_terminalizations + 1
    );
}

#[test]
fn etf_iovec_copied_windows_keep_one_small_result_owner() {
    let domain = Domain::new();
    let source =
        PreparedResidentBinaryMatchSource::try_from_iovec_copied_bytes((0_u8..10).collect())
            .unwrap();
    let mut owner = RegionSetOwner::build_empty(&domain.lease).unwrap();
    let plan = PreparedTermBuildPlan::build(0, move |builder, _roots| {
        let first = builder.etf_iovec_copied_window(&source, 0, 8)?;
        let last = builder.etf_iovec_copied_window(&source, 8, 2)?;
        let pair = builder.tuple(&[first, last])?;
        builder.select_result(pair)
    })
    .unwrap()
    .prepare_same_vm_process_term_build(
        |_| -> Result<AtomIndex, core::convert::Infallible> { unreachable!() },
        TermBuildRootMap::from_complete_inventory_ordinals(0, Box::new([])).unwrap(),
    )
    .unwrap();
    let commit = owner
        .install_prepared_term_build(
            &domain.lease,
            Box::new([]),
            RegionSetFragmentInstallVHeapBase::default(),
            plan,
        )
        .unwrap();
    owner
        .with_owner_term_ref(commit.exported_root, |pair| {
            pair.with_tuple_element(0, |first| {
                assert_eq!(first.as_binary_bytes().unwrap(), Some((0_u8..8).collect()));
                assert_eq!(first.bitstring_referenced_byte_size().unwrap(), Some(10));
            })
            .unwrap()
            .unwrap();
            pair.with_tuple_element(1, |last| {
                assert_eq!(last.as_binary_bytes().unwrap(), Some(vec![8, 9]));
                assert_eq!(last.bitstring_referenced_byte_size().unwrap(), Some(10));
            })
            .unwrap()
            .unwrap();
        })
        .unwrap();
    owner.close();
}

#[test]
fn direct_binary_build_allocation_rejection_preserves_owner_and_complete_roots() {
    let domain = Domain::new();
    let mut owner = RegionSetOwner::build_empty(&domain.lease).unwrap();
    let before = owner_projection_state(&owner);
    let plan = PreparedTermBuildPlan::build(0, |builder, _roots| {
        let binary = builder.binary(OwnedBinaryBytes::from_vec(vec![0x5a; 65]))?;
        builder.select_result(binary)
    })
    .unwrap()
    .prepare_same_vm_process_term_build(
        |_| -> Result<AtomIndex, core::convert::Infallible> { unreachable!() },
        TermBuildRootMap::from_complete_inventory_ordinals(0, Box::new([])).unwrap(),
    )
    .unwrap();
    arm_exact_box_overcapacity_fault();
    let rejection = owner
        .install_prepared_term_build(
            &domain.lease,
            Box::new([]),
            RegionSetFragmentInstallVHeapBase {
                young_binary_words: 23,
                old_binary_words: 29,
            },
            plan,
        )
        .unwrap_err();
    assert_eq!(rejection, RegionSetTermBuildRejection::Allocation);
    assert_eq!(owner_projection_state(&owner), before);
    owner.close();
}

#[test]
fn direct_binary_build_rewrites_existing_roots_before_publication() {
    let domain = Domain::new();
    let mut owner = RegionSetOwner::build(&domain.lease, inhabited_input()).unwrap();
    let stale = owner
        .direct_execution_word_for_test(DirectSpace::Young, 0, DirectKind::Boxed)
        .unwrap();
    let expected = vec![0x39; 60];
    let plan = PreparedTermBuildPlan::build(1, |builder, roots| {
        let existing = builder.existing(roots.get(0).unwrap())?;
        let binary = builder.binary(OwnedBinaryBytes::from_vec(expected.clone()))?;
        let result = builder.tuple(&[existing, binary])?;
        builder.select_result(result)
    })
    .unwrap()
    .prepare_same_vm_process_term_build(
        |_| -> Result<AtomIndex, core::convert::Infallible> { unreachable!() },
        TermBuildRootMap::from_complete_inventory_ordinals(1, Box::new([0])).unwrap(),
    )
    .unwrap();
    let commit = owner
        .install_prepared_term_build(
            &domain.lease,
            Box::new([stale]),
            RegionSetFragmentInstallVHeapBase {
                young_binary_words: 31,
                old_binary_words: 37,
            },
            plan,
        )
        .unwrap();
    let identity = owner.root_scan_identity(&domain.lease).unwrap();
    assert!(owner.shallow_validate_root_word(&identity, stale).is_err());
    let rewritten = commit.rewritten_existing_roots.unwrap();
    owner
        .shallow_validate_root_word(&identity, rewritten[0])
        .unwrap();
    owner
        .with_owner_term_ref(commit.exported_root, |result| {
            result
                .with_tuple_element(1, |binary| {
                    let root = binary.word;
                    assert_eq!(built_binary_snapshot(&owner, root), (expected, false));
                })
                .unwrap()
                .unwrap();
        })
        .unwrap();
    owner.close();
}

#[test]
fn direct_term_builder_normalizes_bigint_into_direct_young_storage() {
    let domain = Domain::new();
    let mut owner = RegionSetOwner::build(&domain.lease, FreshB5Input::empty()).unwrap();
    let value = -((NumBigInt::from(1_u8) << 130_u32) + NumBigInt::from(17_u8));
    let expected_limbs = value.iter_u64_digits().collect::<Vec<_>>();
    let plan = PreparedTermBuildPlan::build(0, |builder, roots| {
        assert!(roots.is_empty());
        let value = builder.bigint(value)?;
        builder.select_result(value)
    })
    .unwrap()
    .prepare_same_vm_process_term_build(
        |_| -> Result<AtomIndex, core::convert::Infallible> { unreachable!() },
        TermBuildRootMap::from_complete_inventory_ordinals(0, Box::new([])).unwrap(),
    )
    .unwrap();
    let before = owner_projection_state(&owner);
    let plan = match owner.try_install_prepared_term_tail_build(
        &domain.lease,
        &[],
        plan,
        RegionSetFragmentInstallVHeapBase {
            young_binary_words: 31,
            old_binary_words: 47,
        },
    ) {
        Ok(Err(plan)) => plan,
        _ => panic!("a header-only owner preserves the bigint plan on capacity miss"),
    };
    assert_eq!(owner_projection_state(&owner), before);
    let commit = owner
        .install_prepared_term_build(
            &domain.lease,
            Box::new([]),
            RegionSetFragmentInstallVHeapBase {
                young_binary_words: 31,
                old_binary_words: 47,
            },
            plan,
        )
        .unwrap();
    assert_eq!(commit.constructed_objects, 1);
    assert_eq!(commit.constructed_words, expected_limbs.len() + 2);
    assert_eq!(commit.replacement_young_binary_words, 31);
    assert_eq!(commit.replacement_old_binary_words, 47);
    assert!(!commit.retirement_incident);
    assert_eq!(
        LiveB5Source::open(&owner).unwrap().descriptor.cold_len,
        0,
        "an arbitrary-precision integer installs directly without cold descriptors"
    );
    let identity = owner.root_scan_identity(&domain.lease).unwrap();
    owner
        .shallow_validate_root_word(&identity, commit.exported_root)
        .unwrap();
    owner
        .with_owner_term_ref(commit.exported_root, |term| {
            assert_eq!(
                term.direct_bigint_view()
                    .unwrap()
                    .map(|view| (view.sign, view.iter_limbs().collect::<Vec<_>>())),
                Some((ResidentBigIntSign::Negative, expected_limbs.clone()))
            );
        })
        .unwrap();
    let current_desc = LiveB5Source::open(&owner).unwrap().descriptor;
    let grown = owner
        .grow_stopped(
            Box::new([commit.exported_root]),
            B5Growth {
                young_capacity: current_desc.young_capacity + 16,
                old_capacity: current_desc.old_capacity,
                cold_capacity: current_desc.cold_capacity,
            },
        )
        .unwrap_or_else(|_| panic!("prepare genuine vacant bigint tail capacity"));
    let mut owner = grown.owner;
    let old_root = grown.roots[0];
    let before = owner.root_scan_identity(&domain.lease).unwrap();
    let base_before = super::b5_families::physical_identity(&owner);
    let next = PreparedTermBuildPlan::build(1, |builder, roots| {
        let old = builder.existing(roots.get(0).unwrap())?;
        let next = builder.bigint((NumBigInt::from(1_u8) << 131_u32) + NumBigInt::from(19_u8))?;
        let tuple = builder.tuple(&[old, next])?;
        builder.select_result(tuple)
    })
    .unwrap()
    .prepare_same_vm_process_term_build(
        |_| -> Result<AtomIndex, core::convert::Infallible> { unreachable!() },
        TermBuildRootMap::from_complete_inventory_ordinals(1, Box::new([0])).unwrap(),
    )
    .unwrap();
    let appended = match owner.try_install_prepared_term_tail_build(
        &domain.lease,
        &[old_root],
        next,
        RegionSetFragmentInstallVHeapBase {
            young_binary_words: 31,
            old_binary_words: 47,
        },
    ) {
        Ok(Ok(commit)) => commit,
        _ => panic!("a bigint and enclosing tuple fit without moving the original root"),
    };
    assert_eq!(super::b5_families::physical_identity(&owner), base_before);
    assert!(before.same_publication(&owner.root_scan_identity(&domain.lease).unwrap()));
    assert!(appended.rewritten_existing_roots.is_none());
    owner.shallow_validate_root_word(&before, old_root).unwrap();
    owner
        .with_owner_term_ref(appended.exported_root, |tuple| {
            tuple
                .with_tuple_element(0, |value| assert_eq!(value.word, old_root))
                .unwrap()
                .unwrap();
            tuple
                .with_tuple_element(1, |value| {
                    assert_eq!(
                        value
                            .direct_bigint_view()
                            .unwrap()
                            .map(|view| (view.sign, view.iter_limbs().collect::<Vec<_>>())),
                        Some((ResidentBigIntSign::Positive, vec![19_u64, 0, 8]))
                    );
                })
                .unwrap()
                .unwrap();
        })
        .unwrap();
    owner.close();
}

#[test]
fn fitting_bigint_limbs_survive_late_refusal_and_move_with_mixed_payloads() {
    let domain = Domain::new();
    let (resource, closes, resource_drops) = resource_fixture(None);
    let (payload, _, magic_drops) = tracked_magic_payload(None);
    let identity = domain.vm.mint_ref_words(&[109, 113, 127]).unwrap();
    let value = -((NumBigInt::from(1_u8) << 262143_u32) + NumBigInt::from(71_u8));
    let expected = value.clone();
    let mut plan = PreparedTermBuildPlan::build(0, |builder, _| {
        let integer = builder.bigint(value)?;
        let binary = builder.binary(OwnedBinaryBytes::from_vec(vec![0x53; 1024]))?;
        let resource = builder.resource(resource)?;
        let magic = builder.magic_reference(identity, payload)?;
        let result = builder.tuple(&[integer, integer, binary, resource, magic])?;
        builder.select_result(result)
    })
    .unwrap()
    .prepare_same_vm_process_term_build(
        |_| -> Result<AtomIndex, core::convert::Infallible> { unreachable!() },
        TermBuildRootMap::from_complete_inventory_ordinals(0, Box::new([])).unwrap(),
    )
    .unwrap();
    let original_limbs = match &prepared_graph(&plan).nodes[0] {
        TermBuildNode::BigInt { limbs, .. } => limbs.as_ptr(),
        _ => panic!("the first prepared node is the large integer"),
    };
    let mut owner = RegionSetOwner::build(
        &domain.lease,
        FreshB5Input {
            young: direct_input_with_capacity(0, 4224, DirectStartShape::Cons),
            old: FreshDirectInput::empty(),
            resident_descriptors: Box::new([]),
            descriptor_capacity: 8,
        },
    )
    .unwrap();
    let before = owner_projection_state(&owner);
    assert!(matches!(
        owner.try_install_prepared_term_tail(
            &domain.lease,
            &[],
            prepared_graph_mut(&mut plan),
            RegionSetFragmentInstallVHeapBase {
                young_binary_words: usize::MAX,
                old_binary_words: 0
            },
        ),
        Err(RegionSetTermBuildRejection::Capacity)
    ));
    assert_eq!(owner_projection_state(&owner), before);
    match &prepared_graph(&plan).nodes[0] {
        TermBuildNode::BigInt { sign, limbs } => {
            assert_eq!(*sign, ResidentBigIntSign::Negative);
            assert_eq!(limbs.as_ptr(), original_limbs);
            assert_eq!(
                limbs.as_ref(),
                expected.iter_u64_digits().collect::<Vec<_>>()
            );
        }
        _ => panic!("refusal retains the complete original integer"),
    }
    assert_eq!(resource_drops.load(Ordering::SeqCst), 0);
    assert_eq!(magic_drops.load(Ordering::SeqCst), 0);
    let commit = owner
        .try_install_prepared_term_tail(
            &domain.lease,
            &[],
            prepared_graph_mut(&mut plan),
            RegionSetFragmentInstallVHeapBase::default(),
        )
        .unwrap()
        .expect("the same mixed plan fits after corrected accounting");
    let mut first = ExecutionWord::nil();
    let mut alias = ExecutionWord::nil();
    owner
        .project_owner_tuple_element_into(commit.exported_root, 0, &mut first)
        .unwrap();
    owner
        .project_owner_tuple_element_into(commit.exported_root, 1, &mut alias)
        .unwrap();
    assert_eq!(first, alias);
    assert!(matches!(
        first.decode().unwrap(),
        DecodedExecutionWord::Direct(_)
    ));
    owner
        .with_owner_term_ref(first, |term| assert_exact_integer(term, expected))
        .unwrap();
    assert_eq!(LiveB5Source::open(&owner).unwrap().descriptor.cold_len, 3);
    drop(plan);
    owner.close();
    assert_eq!(resource_drops.load(Ordering::SeqCst), 1);
    assert_eq!(magic_drops.load(Ordering::SeqCst), 1);
    assert_eq!(closes.load(Ordering::SeqCst), 0);
}

#[test]
fn direct_magnitude_integer_build_normalizes_signed_edges() {
    let domain = Domain::new();
    let mut owner = RegionSetOwner::build(&domain.lease, FreshB5Input::empty()).unwrap();
    let plan = PreparedTermBuildPlan::build(0, |builder, roots| {
        assert!(roots.is_empty());
        assert!(matches!(
            builder.integer_from_magnitude(false, &[0]),
            Err(RegionSetTermBuildRejection::Capacity)
        ));
        let values = [
            builder.integer_from_magnitude(true, &[])?,
            builder.integer_from_magnitude(false, &[])?,
            builder.integer_from_magnitude(true, &[1_u64 << 63])?,
            builder.integer_from_magnitude(false, &[u64::MAX])?,
            builder.integer_from_magnitude(true, &[0, 1])?,
        ];
        let tuple = builder.tuple(&values)?;
        builder.select_result(tuple)
    })
    .unwrap()
    .prepare_same_vm_process_term_build(
        |_| -> Result<AtomIndex, core::convert::Infallible> { unreachable!() },
        TermBuildRootMap::from_complete_inventory_ordinals(0, Box::new([])).unwrap(),
    )
    .unwrap();
    let commit = owner
        .install_prepared_term_build(
            &domain.lease,
            Box::new([]),
            RegionSetFragmentInstallVHeapBase {
                young_binary_words: 0,
                old_binary_words: 0,
            },
            plan,
        )
        .unwrap();
    owner
        .with_owner_term_ref(commit.exported_root, |tuple| {
            let expected = [
                NumBigInt::from(0),
                NumBigInt::from(0),
                NumBigInt::from(i64::MIN),
                NumBigInt::from(u64::MAX),
                -(NumBigInt::from(1_u8) << 64_u32),
            ];
            for (index, expected) in expected.into_iter().enumerate() {
                tuple
                    .with_tuple_element(index, |value| assert_exact_integer(value, expected))
                    .unwrap()
                    .unwrap();
            }
        })
        .unwrap();
    owner.close();
}

#[test]
fn direct_scalar_integer_build_preserves_full_boundaries_and_otp_tuple_shapes() {
    const I60_MIN: i64 = crate::fixnum::FIXNUM_MIN;
    const I60_MAX: i64 = crate::fixnum::FIXNUM_MAX;

    let domain = Domain::new();
    let mut owner = RegionSetOwner::build(&domain.lease, inhabited_input()).unwrap();
    let stale = owner
        .direct_execution_word_for_test(DirectSpace::Young, 0, DirectKind::Boxed)
        .unwrap();
    let plan = PreparedTermBuildPlan::build(1, |builder, roots| {
        let existing = builder.existing(roots.get(0).unwrap())?;
        let signed = [
            builder.signed_integer(I60_MIN)?,
            builder.signed_integer(I60_MAX)?,
            builder.signed_integer(I60_MIN - 1)?,
            builder.signed_integer(I60_MAX + 1)?,
            builder.signed_integer(i64::MIN)?,
            builder.signed_integer(i64::MAX)?,
        ];
        let unsigned = [
            builder.unsigned_integer(I60_MAX as u64)?,
            builder.unsigned_integer((I60_MAX as u64) + 1)?,
            builder.unsigned_integer(u64::MAX)?,
        ];
        let mut boundary_fields = Vec::from(signed);
        boundary_fields.extend(unsigned);
        let boundaries = builder.tuple(&boundary_fields)?;

        let mega = builder.unsigned_integer(I60_MAX as u64)?;
        let seconds = builder.unsigned_integer((I60_MAX as u64) + 1)?;
        let microseconds = builder.unsigned_integer(u64::MAX)?;
        let timestamp = builder.tuple(&[mega, seconds, microseconds])?;

        let apply = builder.atom(Atom::known("apply"))?;
        let module = builder.atom(Atom::known("erlang"))?;
        let function = builder.atom(Atom::known("send"))?;
        let arity = builder.unsigned_integer(u64::MAX)?;
        let apply_token = builder.tuple(&[apply, module, function, arity])?;
        let result = builder.tuple(&[existing, timestamp, apply_token, boundaries])?;
        builder.select_result(result)
    })
    .unwrap()
    .prepare_same_vm_process_term_build(
        |atom| Ok::<_, core::convert::Infallible>(atom_registry::intern_atom(&atom)),
        TermBuildRootMap::from_complete_inventory_ordinals(1, Box::new([0])).unwrap(),
    )
    .unwrap();
    let commit = owner
        .install_prepared_term_build(
            &domain.lease,
            Box::new([stale]),
            RegionSetFragmentInstallVHeapBase {
                young_binary_words: 41,
                old_binary_words: 43,
            },
            plan,
        )
        .unwrap();
    assert_eq!(commit.replacement_young_binary_words, 41);
    assert_eq!(commit.replacement_old_binary_words, 43);
    let rewritten = commit.rewritten_existing_roots.as_ref().unwrap()[0];
    let identity = owner.root_scan_identity(&domain.lease).unwrap();
    owner
        .shallow_validate_root_word(&identity, rewritten)
        .unwrap();
    assert!(owner.shallow_validate_root_word(&identity, stale).is_err());

    owner
        .with_owner_term_ref(commit.exported_root, |result| {
            assert_eq!(result.tuple_arity().unwrap(), Some(4));
            result
                .with_tuple_element(1, |timestamp| {
                    assert_eq!(timestamp.tuple_arity().unwrap(), Some(3));
                    for (index, expected) in [
                        NumBigInt::from(I60_MAX as u64),
                        NumBigInt::from((I60_MAX as u64) + 1),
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
                        .with_tuple_element(0, |tag| {
                            assert_eq!(tag.as_atom().unwrap().unwrap().as_str(), "apply");
                        })
                        .unwrap()
                        .unwrap();
                    apply_token
                        .with_tuple_element(3, |arity| {
                            assert_exact_integer(arity, u64::MAX);
                        })
                        .unwrap()
                        .unwrap();
                })
                .unwrap()
                .unwrap();
            result
                .with_tuple_element(3, |boundaries| {
                    let expected = [
                        NumBigInt::from(I60_MIN),
                        NumBigInt::from(I60_MAX),
                        NumBigInt::from(I60_MIN - 1),
                        NumBigInt::from(I60_MAX + 1),
                        NumBigInt::from(i64::MIN),
                        NumBigInt::from(i64::MAX),
                        NumBigInt::from(I60_MAX as u64),
                        NumBigInt::from((I60_MAX as u64) + 1),
                        NumBigInt::from(u64::MAX),
                    ];
                    assert_eq!(boundaries.tuple_arity().unwrap(), Some(expected.len()));
                    for (index, expected) in expected.into_iter().enumerate() {
                        boundaries
                            .with_tuple_element(index, |value| {
                                assert_exact_integer(value, expected);
                            })
                            .unwrap()
                            .unwrap();
                    }
                })
                .unwrap()
                .unwrap();
        })
        .unwrap();
    owner.close();
}

#[test]
fn b5_owner_moves_across_threads_with_all_admitted_storage() {
    fn assert_send<T: Send>() {}

    assert_send::<RegionSetOwner>();
    let _ = <PhantomData<RegionSetOwner> as AmbiguousIfSync<_>>::proof;
    assert_send::<B5Draft>();
    let _ = <PhantomData<B5Draft> as AmbiguousIfSync<_>>::proof;
    let domain = Domain::new();
    let (owner, roots) = all_admitted_relocation_fixture(&domain);
    let source = owner_projection_state(&owner);
    let worker_lease = domain.owner.acquire_scheduler_lease().unwrap();

    let (owner, roots, worker_lease, worker_snapshot) = std::thread::spawn(move || {
        reset_test_lifecycle();
        let identity = owner.root_scan_identity(&worker_lease).unwrap();
        for word in roots.iter().copied() {
            owner.shallow_validate_root_word(&identity, word).unwrap();
        }
        let B5RelocationSuccess {
            owner,
            roots,
            report,
            retirement_incident,
        } = owner
            .grow_stopped(roots, ALL_ADMITTED_GROWTH)
            .ok()
            .expect("a moved stopped owner retains its exact graph authority");
        assert_eq!(retirement_incident, None);
        assert_eq!(report.previous, source.descriptor);
        let relocated = owner_projection_state(&owner);
        assert_ne!(relocated.base_address, source.base_address);
        assert_eq!(relocated.identity.0, source.identity.0);
        assert_ne!(relocated.identity.1, source.identity.1);
        let identity = owner.root_scan_identity(&worker_lease).unwrap();
        for word in roots.iter().copied() {
            owner.shallow_validate_root_word(&identity, word).unwrap();
        }

        let B5CollectionSuccess {
            owner,
            roots,
            report,
            retirement_incident,
            retained_fragment_spans,
        } = owner
            .collect_stopped(roots)
            .ok()
            .expect("the moved owner collects its complete admitted graph");
        assert_eq!(retirement_incident, None);
        assert!(retained_fragment_spans.is_empty());
        assert_eq!(
            report.reachable_descriptors,
            // All occupied loci are rooted except the standalone binary
            // lease at slot ten; the visible binary is an inline object.
            source.descriptor.cold_len - 1
        );
        let collected = owner_projection_state(&owner);
        assert_ne!(collected.base_address, relocated.base_address);
        assert_eq!(collected.identity.0, source.identity.0);
        assert_ne!(collected.identity.1, relocated.identity.1);
        let identity = owner.root_scan_identity(&worker_lease).unwrap();
        for word in roots.iter().copied() {
            owner.shallow_validate_root_word(&identity, word).unwrap();
        }
        (owner, roots, worker_lease, test_lifecycle())
    })
    .join()
    .expect("the stopped owner moves without a thread-affine access scope");

    assert_eq!(worker_snapshot.allocations, 2);
    assert_eq!(worker_snapshot.deallocations, 2);
    assert_eq!(worker_snapshot.relocation_commits, 2);
    let destination = owner_projection_state(&owner);
    assert_eq!(destination.identity.0, source.identity.0);
    assert_ne!(destination.identity.1, source.identity.1);
    let identity = owner.root_scan_identity(&domain.lease).unwrap();
    for word in roots.iter().copied() {
        owner.shallow_validate_root_word(&identity, word).unwrap();
    }
    drop(worker_lease);
    owner.close();
}

#[test]
fn b5_owner_cross_thread_close_retires_binary_leases_once() {
    let domain = Domain::new();
    let BinaryGraphFixture {
        owner,
        roots: _,
        payload,
        ..
    } = binary_graph_fixture(&domain);
    assert_eq!(Arc::strong_count(&payload), 3);

    let snapshot = std::thread::spawn(move || {
        reset_test_lifecycle();
        owner.close();
        test_lifecycle()
    })
    .join()
    .expect("cross-thread binary-owner close is terminal");

    assert_eq!(Arc::strong_count(&payload), 1);
    assert_eq!(snapshot.deallocations, 1);
    assert_eq!(snapshot.initialized_records_dropped, 4);
    assert_eq!(snapshot.close_terminalizations, 1);
}

#[test]
fn b5_owner_empty_drops_on_destination_thread_once() {
    let domain = Domain::new();
    let owner = RegionSetOwner::build(&domain.lease, FreshB5Input::empty()).unwrap();

    let snapshot = std::thread::spawn(move || {
        reset_test_lifecycle();
        drop(owner);
        test_lifecycle()
    })
    .join()
    .expect("cross-thread empty-owner drop is terminal");

    assert_eq!(snapshot.deallocations, 1);
    assert_eq!(snapshot.initialized_records_dropped, 0);
    assert_eq!(snapshot.drop_terminalizations, 1);
}

#[test]
fn b5_owner_retires_before_cross_thread_final_term_lease() {
    let vm = VmIdentityDomain::new();
    let runtime_owner = VmIdentityRuntimeOwner::new(vm);
    let (term_owner, lease) = runtime_owner.claim_term_domain_owner().unwrap();
    let owner = RegionSetOwner::build(&lease, inhabited_input()).unwrap();
    term_owner.begin_close();
    assert_eq!(
        term_owner.lifecycle_snapshot().phase,
        TermPublicationPhase::Closing
    );

    let (storage, closing) = std::thread::spawn(move || {
        reset_test_lifecycle();
        owner.close();
        let storage = test_lifecycle();
        assert_eq!(storage.deallocations, 1);
        assert_eq!(storage.initialized_records_dropped, 2);
        assert_eq!(storage.close_terminalizations, 1);

        let closing = lease.lifecycle_snapshot();
        assert_eq!(closing.phase, TermPublicationPhase::Closing);
        assert_eq!(closing.active_leases, 1);
        assert_eq!(closing.terminalizations, 0);
        drop(lease);
        (storage, closing)
    })
    .join()
    .expect("the destination retires storage before its final term lease");

    assert_eq!(storage.deallocations, 1);
    assert_eq!(closing.active_leases, 1);
    let terminal = term_owner.lifecycle_snapshot();
    assert_eq!(terminal.phase, TermPublicationPhase::Terminal);
    assert_eq!(terminal.active_leases, 0);
    assert_eq!(terminal.leases_acquired, terminal.leases_released);
    assert_eq!(terminal.close_transitions, 1);
    assert_eq!(terminal.terminalizations, 1);
}

#[test]
fn b5_owner_cross_thread_unwind_retires_native_resource_once() {
    let domain = Domain::new();
    let NativeBinaryGraphFixture {
        owner,
        roots,
        lease,
        allocation_drops,
    } = native_binary_graph_fixture(&domain);
    assert_eq!(lease.strong_count(), 2);
    drop(lease);
    assert_eq!(allocation_drops.load(Ordering::SeqCst), 0);
    let worker_allocation_drops = Arc::clone(&allocation_drops);

    let snapshot = std::thread::spawn(move || {
        reset_test_lifecycle();
        let unwind = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _owner = owner;
            let _roots = roots;
            panic!("injected destination-thread unwind");
        }));
        assert!(unwind.is_err());
        assert_eq!(worker_allocation_drops.load(Ordering::SeqCst), 1);
        test_lifecycle()
    })
    .join()
    .expect("the destination thread contains the injected unwind");

    assert_eq!(snapshot.deallocations, 1);
    assert_eq!(snapshot.initialized_records_dropped, 2);
    assert_eq!(snapshot.drop_terminalizations, 1);
    assert_eq!(allocation_drops.load(Ordering::SeqCst), 1);
}

#[test]
fn b5_miri_root_admission_binds_the_actual_marker_and_exact_loci() {
    let domain = Domain::new();
    let proof = execution_word_proof();
    let mut owner = RegionSetOwner::build(&domain.lease, inhabited_input()).unwrap();
    let identity = owner.root_scan_identity(&domain.lease).unwrap();
    let (generation, epoch) = owner.owner_identity().unwrap();
    assert_eq!(identity.owner_generation(), generation);
    assert_eq!(identity.scope_epoch(), epoch);
    assert_eq!(
        owner.shallow_validate_root_word(&identity, proof.nil()),
        Ok(RegionRootLocus::Immediate)
    );

    let direct = owner
        .direct_execution_word_for_test(DirectSpace::Young, 0, DirectKind::Boxed)
        .unwrap();
    assert_eq!(
        owner.shallow_validate_root_word(&identity, direct),
        Ok(RegionRootLocus::Direct)
    );
    let interior = owner
        .direct_address_word_for_test(DirectSpace::Young, 1, DirectKind::Boxed)
        .unwrap();
    assert_eq!(
        owner.shallow_validate_root_word(&identity, interior),
        Err(RegionRootValidationRejection::DirectNotObjectStart)
    );
    let wrong_direct_shape = owner
        .direct_address_word_for_test(DirectSpace::Young, 0, DirectKind::Cons)
        .unwrap();
    assert_eq!(
        owner.shallow_validate_root_word(&identity, wrong_direct_shape),
        Err(RegionRootValidationRejection::DirectShapeMismatch)
    );

    assert_eq!(
        owner.shallow_validate_root_word(&identity, external_word(1)),
        Ok(RegionRootLocus::External)
    );
    let external_interior = ExecutionWord::external(ExternalKind::Boxed, 1, 1).unwrap();
    assert_eq!(
        owner.shallow_validate_root_word(&identity, external_interior),
        Err(RegionRootValidationRejection::ExternalCoordinateOutsideBacking)
    );
    let wrong_external_shape = ExecutionWord::external(ExternalKind::Cons, 1, 0).unwrap();
    assert_eq!(
        owner.shallow_validate_root_word(&identity, wrong_external_shape),
        Err(RegionRootValidationRejection::ExternalShapeMismatch)
    );
    assert_eq!(
        owner.shallow_validate_root_word(&identity, external_word(3)),
        Err(RegionRootValidationRejection::ExternalSlotMissing)
    );

    let same_domain_owner = RegionSetOwner::build(&domain.lease, FreshB5Input::empty()).unwrap();
    assert_eq!(
        same_domain_owner.shallow_validate_root_word(&identity, proof.nil()),
        Err(RegionRootValidationRejection::OwnerGenerationMismatch {
            owner: same_domain_owner.owner_identity().unwrap().0,
            admitted: identity.owner_generation(),
        })
    );
    let foreign_domain = Domain::new();
    let foreign_owner =
        RegionSetOwner::build(&foreign_domain.lease, FreshB5Input::empty()).unwrap();
    assert_eq!(
        foreign_owner.shallow_validate_root_word(&identity, proof.nil()),
        Err(RegionRootValidationRejection::DomainMismatch)
    );

    {
        let mut admission = owner.root_admission_view();
        assert!(admission.source.is_none());
        assert_eq!(
            admission.admit(&identity, proof.nil()),
            Ok(RegionRootLocus::Immediate)
        );
        assert!(admission.source.is_none());
        assert_eq!(
            admission.admit(&identity, direct),
            Ok(RegionRootLocus::Direct)
        );
        assert!(admission.source.is_some());
        // Every later word retains its own exact locus check while the
        // unchanged owner's direct layout stays borrowed by this scan.
        for word in [
            interior,
            wrong_direct_shape,
            external_word(1),
            external_interior,
            wrong_external_shape,
            external_word(3),
            direct,
        ] {
            assert_eq!(
                admission.admit(&identity, word),
                owner.shallow_validate_root_word(&identity, word)
            );
        }
        let foreign_identity = foreign_owner
            .root_scan_identity(&foreign_domain.lease)
            .unwrap();
        assert_eq!(
            admission.admit(&foreign_identity, direct),
            Err(RegionRootValidationRejection::DomainMismatch)
        );
    }

    {
        let mut admission = owner.root_admission_view().bind(identity.clone());
        assert!(!admission.validated && admission.view.source.is_none());
        assert_eq!(admission.admit(proof.nil()), Ok(RegionRootLocus::Immediate));
        assert!(admission.validated && admission.view.source.is_none());
        for word in [
            direct,
            interior,
            wrong_direct_shape,
            external_word(1),
            external_interior,
            wrong_external_shape,
            external_word(3),
            direct,
        ] {
            assert_eq!(
                admission.admit(word),
                owner.shallow_validate_root_word(&identity, word)
            );
        }
        assert!(admission.view.source.is_some());
    }
    let invalid = ExecutionWord::from_bits(
        (6 << crate::execution_word::TAG_BITS)
            | crate::execution_word::ExecutionPrimaryTag::Special.bits(),
    );
    for rejected_identity in [
        same_domain_owner.root_scan_identity(&domain.lease).unwrap(),
        foreign_owner
            .root_scan_identity(&foreign_domain.lease)
            .unwrap(),
    ] {
        // An empty inventory retains its original lazy identity admission.
        let empty = owner.root_admission_view().bind(rejected_identity.clone());
        assert!(!empty.validated && empty.view.source.is_none());
        drop(empty);
        let expected = owner.shallow_validate_root_word(&rejected_identity, invalid);
        assert!(matches!(
            expected,
            Err(RegionRootValidationRejection::DomainMismatch
                | RegionRootValidationRejection::OwnerGenerationMismatch { .. })
        ));
        let mut admission = owner.root_admission_view().bind(rejected_identity.clone());
        assert_eq!(admission.admit(invalid), expected);
        assert!(!admission.validated && admission.view.source.is_none());
        assert_eq!(
            admission.admit(direct),
            owner.shallow_validate_root_word(&rejected_identity, direct)
        );
    }

    corrupt_cold_compound(&mut owner, NonZeroU32::new(1).unwrap());
    assert_eq!(
        owner.shallow_validate_root_word(&identity, external_word(1)),
        Err(RegionRootValidationRejection::ExternalMalformedObject)
    );
    {
        let mut admission = owner.root_admission_view().bind(identity.clone());
        assert_eq!(admission.admit(proof.nil()), Ok(RegionRootLocus::Immediate));
        assert_eq!(
            admission.admit(external_word(1)),
            Err(RegionRootValidationRejection::ExternalMalformedObject)
        );
    }
    owner.advance_scope_epoch_for_test(&domain.lease).unwrap();
    assert_eq!(
        owner.shallow_validate_root_word(&identity, proof.nil()),
        Err(RegionRootValidationRejection::ScopeEpochMismatch {
            owner: owner.owner_identity().unwrap().1,
            admitted: identity.scope_epoch(),
        })
    );
    let mut admission = owner.root_admission_view().bind(identity.clone());
    assert_eq!(
        admission.admit(invalid),
        Err(RegionRootValidationRejection::ScopeEpochMismatch {
            owner: owner.owner_identity().unwrap().1,
            admitted: identity.scope_epoch(),
        })
    );
    assert!(!admission.validated && admission.view.source.is_none());
}

#[test]
fn b5_empty_owner_build_preserves_failure_classes_before_the_callback() {
    let live_domain = Domain::new();
    reset_test_lifecycle();
    execution_word_proof()
        .with_empty_region_set_owner(&live_domain.lease, |owner| {
            assert_eq!(
                size_of_val(owner),
                size_of::<Option<ControlBox<RegionSetCore, OriginAllocator>>>()
            );
            assert_eq!(
                align_of_val(owner),
                align_of::<Option<ControlBox<RegionSetCore, OriginAllocator>>>()
            );
            assert_eq!(owner.requested_bytes().unwrap(), size_of::<RegionSetCore>());
        })
        .unwrap();
    assert_eq!(
        test_lifecycle(),
        TestLifecycleSnapshot {
            allocation_attempts: 1,
            allocations: 1,
            deallocations: 1,
            drop_terminalizations: 1,
            ..TestLifecycleSnapshot::default()
        }
    );

    assert_eq!(
        map_empty_build_rejection(B5BuildRejection::AllocationFailure),
        RegionSetOwnerBuildRejection::AllocationFailure
    );
    assert_eq!(
        map_empty_build_rejection(B5BuildRejection::TermDomain(
            TermDomainClockRejection::RegionOwnerGenerationExhausted,
        )),
        RegionSetOwnerBuildRejection::TermDomain(
            TermDomainClockRejection::RegionOwnerGenerationExhausted,
        )
    );

    let domain = Domain::new();
    domain.owner.begin_close();
    reset_test_lifecycle();
    let mut callback_entered = false;
    let rejection = execution_word_proof()
        .with_empty_region_set_owner(&domain.lease, |_| callback_entered = true)
        .unwrap_err();
    assert_eq!(
        rejection,
        RegionSetOwnerBuildRejection::TermDomain(TermDomainClockRejection::Closing)
    );
    assert!(!callback_entered);
    assert_eq!(test_lifecycle().allocation_attempts, 0);
    assert_eq!(test_lifecycle().allocations, 0);
}

#[test]
fn b5_direct_projection_never_reads_the_cold_directory() {
    let domain = Domain::new();
    reset_test_lifecycle();
    let owner = RegionSetOwner::build(&domain.lease, inhabited_input()).unwrap();
    assert!(!owner.is_empty().unwrap());

    let young = owner
        .project_direct(DirectSpace::Young, 0, DirectStartShape::Boxed)
        .unwrap();
    let old = owner
        .project_direct(DirectSpace::Old, 0, DirectStartShape::Cons)
        .unwrap();
    assert_eq!(
        young,
        ObjectStorageWord::header(ObjectKind::Tuple, 1).unwrap()
    );
    assert_eq!(old, ObjectStorageWord::execution(nil_word()));
    assert_eq!(test_lifecycle().direct_projections, 2);
    assert_eq!(test_lifecycle().cold_directory_reads, 0);

    assert_eq!(
        owner
            .project_direct(DirectSpace::Young, 0, DirectStartShape::Cons)
            .unwrap_err(),
        B5ProjectionRejection::NotExactStart {
            expected: DirectStartShape::Cons,
            observed: DirectStartShape::Boxed,
        }
    );
    owner.close();
}

#[test]
fn b5_miri_stopped_growth_rewrites_aliases_and_shared_dag_from_new_provenance() {
    let domain = Domain::new();
    let (owner, roots) = relocation_fixture(&domain);
    let before = owner_projection_state(&owner);
    let source_roots_address = roots.as_ptr().addr();
    let flat_map_reference = owner
        .descriptor_reference(NonZeroU32::new(1).unwrap())
        .unwrap();
    let native_record_reference = owner
        .descriptor_reference(NonZeroU32::new(2).unwrap())
        .unwrap();
    reset_test_lifecycle();

    let B5RelocationSuccess {
        owner,
        roots,
        report,
        retirement_incident,
    } = owner
        .grow_stopped(roots, RELOCATION_GROWTH)
        .ok()
        .expect("the admitted graph grows successfully");
    assert_eq!(retirement_incident, None);
    let after = owner_projection_state(&owner);
    assert_ne!(after.base_address, before.base_address);
    assert_ne!(roots.as_ptr().addr(), source_roots_address);
    assert!(after.requested_bytes > before.requested_bytes);
    assert_eq!(after.identity.0, before.identity.0);
    assert_ne!(after.identity.1, before.identity.1);
    assert_eq!(
        report,
        B5RelocationReport {
            previous: before.descriptor,
            replacement: CanonicalDescriptor {
                young_len: 4,
                young_fragment_words: 0,
                young_survivor_words: 0,
                young_capacity: RELOCATION_GROWTH.young_capacity,
                old_len: 2,
                old_capacity: 14,
                cold_len: 2,
                cold_capacity: RELOCATION_GROWTH.cold_capacity,
            },
            roots_rewritten: 6,
            interior_words_rewritten: 12,
            direct_references_rewritten: 9,
            cold_references_validated: 5,
            region_set_allocations_live_before_swap: 2,
        }
    );
    assert_eq!(after.descriptor, report.replacement);

    let young = owner
        .direct_execution_word_for_test(DirectSpace::Young, 0, DirectKind::Boxed)
        .unwrap();
    let old = owner
        .direct_execution_word_for_test(DirectSpace::Old, 0, DirectKind::Cons)
        .unwrap();
    let flat_map = ExecutionWord::external(ExternalKind::Boxed, 1, 0).unwrap();
    let native_record = ExecutionWord::external(ExternalKind::Boxed, 2, 0).unwrap();
    assert_eq!(
        roots.as_ref(),
        [
            young,
            old,
            old,
            flat_map,
            native_record,
            ExecutionWord::small(-91).unwrap(),
        ]
    );
    assert_eq!(execution_at(&owner, DirectSpace::Young, 1), old);
    assert_eq!(execution_at(&owner, DirectSpace::Young, 2), flat_map);
    assert_eq!(execution_at(&owner, DirectSpace::Young, 3), old);
    assert_eq!(
        execution_at(&owner, DirectSpace::Old, 0),
        ExecutionWord::small(17).unwrap()
    );
    assert_eq!(execution_at(&owner, DirectSpace::Old, 1), nil_word());

    assert!(matches!(
        owner.project_descriptor(flat_map_reference),
        Err(B5ProjectionRejection::ScopeEpochMismatch { .. })
    ));
    let flat_map_reference = owner
        .descriptor_reference(flat_map_reference.one_based_slot)
        .unwrap();
    let native_record_reference = owner
        .descriptor_reference(native_record_reference.one_based_slot)
        .unwrap();
    match owner.project_descriptor(flat_map_reference).unwrap() {
        ResidentDescriptorView::NativeRecord(descriptor) => assert_eq!(
            descriptor.children.slots.as_ref(),
            [young, old, old, native_record]
        ),
        ResidentDescriptorView::Ref(_)
        | ResidentDescriptorView::MagicRef(_)
        | ResidentDescriptorView::Port(_)
        | ResidentDescriptorView::Resource(_)
        | ResidentDescriptorView::Pid(_)
        | ResidentDescriptorView::BinaryLease(_)
        | ResidentDescriptorView::MatchContext(_) => panic!("wrong concrete descriptor"),
    }
    match owner.project_descriptor(native_record_reference).unwrap() {
        ResidentDescriptorView::NativeRecord(descriptor) => {
            assert_eq!(
                descriptor.children.slots.as_ref(),
                [old, flat_map, ExecutionWord::nil()]
            );
        }
        ResidentDescriptorView::Ref(_)
        | ResidentDescriptorView::MagicRef(_)
        | ResidentDescriptorView::Port(_)
        | ResidentDescriptorView::Resource(_)
        | ResidentDescriptorView::Pid(_)
        | ResidentDescriptorView::BinaryLease(_)
        | ResidentDescriptorView::MatchContext(_) => panic!("wrong concrete descriptor"),
    }

    let relocated = LiveB5Source::open(&owner).unwrap();
    for index in relocated.descriptor.young_len..relocated.descriptor.young_capacity {
        assert_eq!(
            relocated.start(DirectSpace::Young, index).unwrap(),
            DirectStartShape::Vacant
        );
        assert!(matches!(
            relocated
                .word(DirectSpace::Young, index)
                .unwrap()
                .decode_control(),
            Ok(ObjectStorageControl::Uninitialized)
        ));
    }
    for index in relocated.descriptor.old_len..relocated.descriptor.old_capacity {
        assert_eq!(
            relocated.start(DirectSpace::Old, index).unwrap(),
            DirectStartShape::Vacant
        );
        assert!(matches!(
            relocated
                .word(DirectSpace::Old, index)
                .unwrap()
                .decode_control(),
            Ok(ObjectStorageControl::Uninitialized)
        ));
    }

    let snapshot = test_lifecycle();
    assert_eq!(snapshot.allocation_attempts, 1);
    assert_eq!(snapshot.allocations, 1);
    assert_eq!(snapshot.deallocations, 1);
    assert_eq!(snapshot.initialized_records_dropped, 2);
    assert_eq!(snapshot.relocation_attempts, 1);
    assert_eq!(snapshot.relocation_commits, 1);
    owner.close();
    let snapshot = test_lifecycle();
    assert_eq!(snapshot.deallocations, 2);
    assert_eq!(snapshot.initialized_records_dropped, 4);
    assert_eq!(snapshot.close_terminalizations, 1);
}

#[test]
fn b5_miri_stopped_collection_compacts_cycles_and_retires_unreachable_owners() {
    let domain = Domain::new();
    let CollectionFixture {
        mut owner,
        roots,
        unreachable_resource_drops,
    } = collection_fixture(&domain);
    let before = owner_projection_state(&owner);
    let original_roots_address = roots.as_ptr().addr();
    let stale_flat_map = owner
        .descriptor_reference(NonZeroU32::new(2).unwrap())
        .unwrap();
    assert_eq!(unreachable_resource_drops.load(Ordering::SeqCst), 0);
    reset_test_lifecycle();

    let prepared = owner
        .prepare_stopped_collection(
            None,
            &roots,
            B5CollectionMode::Preserve,
            None,
            &RelocationFaultSelector::default(),
        )
        .expect("the complete reachable graph prepares");
    let PreparedB5Collection {
        candidate: PreparedB5CollectionCandidate::Replacement(mut candidate),
        roots,
        report,
        retirement,
        ..
    } = prepared
    else {
        panic!("Preserve collection must prepare a complete replacement");
    };
    let original_bytes = owner.requested_bytes().unwrap();
    let replacement_bytes = candidate.requested_bytes().unwrap();
    // Both B5 allocations are live at this preparation boundary. Their
    // requested-byte peak excludes collector scratch and shared backing.
    let overlap_bytes = original_bytes.checked_add(replacement_bytes).unwrap();
    assert_eq!(original_bytes, before.requested_bytes);
    assert!(original_bytes > 0);
    assert!(replacement_bytes > 0);
    assert_eq!(owner_projection_state(&owner), before);
    let overlap = test_lifecycle();
    assert_eq!(overlap.allocations, 1);
    assert_eq!(overlap.deallocations, 0);
    assert_eq!(overlap.initialized_records_dropped, 0);

    let retirement_incident = owner.commit_stopped_replacement(
        &mut candidate,
        retirement,
        "a validated collection candidate publishes one handle",
    );
    assert_eq!(retirement_incident, None);
    let after = owner_projection_state(&owner);
    assert_eq!(after.requested_bytes, replacement_bytes);
    assert_eq!(overlap_bytes - original_bytes, after.requested_bytes);
    assert_ne!(after.base_address, before.base_address);
    assert_ne!(roots.as_ptr().addr(), original_roots_address);
    assert_eq!(after.identity.0, before.identity.0);
    assert_ne!(after.identity.1, before.identity.1);
    assert_eq!(unreachable_resource_drops.load(Ordering::SeqCst), 1);
    assert_eq!(roots[0], roots[2]);
    assert_eq!(roots[1], external_word(2));
    assert_eq!(roots[3], ExecutionWord::small(-17).unwrap());
    assert_eq!(after.descriptor.young_len, 4);
    assert_eq!(after.descriptor.young_capacity, 8);
    assert_eq!(after.descriptor.old_len, 0);
    assert_eq!(after.descriptor.cold_len, 2);
    assert_eq!(after.descriptor.cold_capacity, 6);
    assert_eq!(after.direct_words[0].2, DirectStartShape::Cons);
    assert_eq!(after.direct_words[1].2, DirectStartShape::Interior);
    assert_eq!(after.direct_words[2].2, DirectStartShape::Cons);
    assert_eq!(after.direct_words[3].2, DirectStartShape::Interior);
    assert!(
        after.direct_words[4..8]
            .iter()
            .all(|(_, _, shape, _)| *shape == DirectStartShape::Vacant)
    );

    let flat_map = owner
        .descriptor_reference(NonZeroU32::new(1).unwrap())
        .unwrap();
    let native_record = owner
        .descriptor_reference(NonZeroU32::new(2).unwrap())
        .unwrap();
    assert_eq!(
        flat_map.generation,
        DescriptorSlotGeneration::INITIAL.successor().unwrap()
    );
    assert_eq!(
        native_record.generation,
        DescriptorSlotGeneration::INITIAL.successor().unwrap()
    );
    assert_eq!(flat_map.kind, DescriptorRecordKind::ResidentNativeRecord);
    assert_eq!(
        native_record.kind,
        DescriptorRecordKind::ResidentNativeRecord
    );
    assert!(matches!(
        owner.project_descriptor(stale_flat_map),
        Err(B5ProjectionRejection::ScopeEpochMismatch { .. })
            | Err(B5ProjectionRejection::SlotGenerationMismatch { .. })
            | Err(B5ProjectionRejection::RecordKindMismatch { .. })
    ));
    assert!(
        trace_b5_reachability(&LiveB5Source::open(&owner).unwrap(), &roots)
            .unwrap()
            .is_complete(&LiveB5Source::open(&owner).unwrap())
            .unwrap()
    );
    assert_eq!(
        report,
        B5CollectionReport {
            previous: before.descriptor,
            replacement: after.descriptor,
            reachable_young_objects: 2,
            reachable_young_words: 4,
            reachable_old_objects: 0,
            reachable_old_words: 0,
            reachable_descriptors: 2,
            roots_rewritten: 4,
            interior_words_rewritten: 11,
            direct_references_rewritten: 7,
            cold_references_rewritten: 6,
            region_set_allocations_live_before_swap: 2,
            binary_vheap: B5BinaryVHeapScan::default(),
            promoted_heap_words: 0,
            promoted_binary_words: 0,
            young_binary_policy_words: 0,
            promoted_binary_policy_words: 0,
            excluded: RegionSetCollectionExcludedReachability::default(),
        }
    );
    let snapshot = test_lifecycle();
    assert_eq!(snapshot.allocations, 1);
    assert_eq!(snapshot.deallocations, 1);
    assert_eq!(snapshot.initialized_records_dropped, 4);
    owner.close();
    let closed = test_lifecycle();
    assert_eq!(closed.allocations, 1);
    assert_eq!(closed.deallocations, 2);
    assert_eq!(closed.initialized_records_dropped, 6);
}

#[test]
fn b5_collection_faults_preserve_byte_exact_source_and_original_roots() {
    let mut faults = vec![
        RelocationFaultPoint::BeforePlanning,
        RelocationFaultPoint::AfterReachability,
        RelocationFaultPoint::BeforeAllocation,
        RelocationFaultPoint::AfterHeader,
        RelocationFaultPoint::AfterDescriptor,
    ];
    faults.extend((1..=8).map(RelocationFaultPoint::AfterYoungWord));
    faults.extend((1..=2).map(RelocationFaultPoint::AfterYoungStartByte));
    faults.push(RelocationFaultPoint::BeforeRootAllocation);
    faults.extend((1..=4).map(RelocationFaultPoint::AfterRootRewrite));
    faults.push(RelocationFaultPoint::BeforeDescriptorAllocation(1));
    faults.extend((1..=4).map(
        |completed| RelocationFaultPoint::AfterDescriptorChildRewrite {
            one_based_slot: 2,
            completed,
        },
    ));
    faults.push(RelocationFaultPoint::AfterDescriptorPayloadClone(1));
    faults.push(RelocationFaultPoint::AfterDescriptorRecord(1));
    faults.push(RelocationFaultPoint::AfterDescriptorSlot(1));
    faults.push(RelocationFaultPoint::BeforeDescriptorAllocation(2));
    faults.extend((1..=2).map(
        |completed| RelocationFaultPoint::AfterDescriptorChildRewrite {
            one_based_slot: 4,
            completed,
        },
    ));
    faults.push(RelocationFaultPoint::AfterDescriptorPayloadClone(2));
    faults.push(RelocationFaultPoint::AfterDescriptorRecord(2));
    faults.push(RelocationFaultPoint::AfterDescriptorSlot(2));
    faults.push(RelocationFaultPoint::BeforeCandidateValidation);
    faults.push(RelocationFaultPoint::AfterCandidateValidation);
    faults.push(RelocationFaultPoint::BeforeSwap);
    faults.push(RelocationFaultPoint::BeforeCollectionPlan);

    for fault in faults {
        let domain = Domain::new();
        let CollectionFixture {
            owner,
            roots,
            unreachable_resource_drops,
        } = collection_fixture(&domain);
        let before = owner_projection_state(&owner);
        let before_roots = roots.clone();
        assert_eq!(unreachable_resource_drops.load(Ordering::SeqCst), 0);
        reset_test_lifecycle();

        let failure = owner
            .collect_stopped_with_fault(roots, fault)
            .err()
            .expect("every selected collection boundary rejects");
        assert!(matches!(
            failure.rejection,
            B5RelocationRejection::Injected(observed) if observed == fault
        ));
        assert_eq!(owner_projection_state(&failure.owner), before);
        assert_eq!(failure.roots, before_roots);
        assert_eq!(unreachable_resource_drops.load(Ordering::SeqCst), 0);
        assert_eq!(test_lifecycle().relocation_attempts, 1);
        assert_eq!(test_lifecycle().relocation_commits, 0);
        assert_eq!(
            test_lifecycle().allocations,
            test_lifecycle().deallocations,
            "candidate allocation must retire at {fault:?}"
        );
        failure.owner.close();
        assert_eq!(unreachable_resource_drops.load(Ordering::SeqCst), 1);
    }
}

#[test]
fn collection_duplicate_root_inventory_preserves_modes_and_fault_rollback() {
    let domain = Domain::new();
    for mode in [
        B5CollectionMode::Full,
        B5CollectionMode::Hibernate,
        B5CollectionMode::Minor,
    ] {
        for has_old in [false, true] {
            for fault in [
                None,
                Some(RelocationFaultPoint::AfterRootRewrite(4096)),
                Some(RelocationFaultPoint::AfterCandidateValidation),
                Some(RelocationFaultPoint::BeforeSwap),
            ] {
                let mut young = direct_input(2, DirectStartShape::Cons);
                young.words[0] = ObjectStorageWord::execution(ExecutionWord::small(41).unwrap());
                let input = FreshB5Input {
                    young,
                    old: if has_old {
                        direct_input_with_capacity(2, 4, DirectStartShape::Cons)
                    } else {
                        FreshDirectInput::empty()
                    },
                    resident_descriptors: Box::new([]),
                    descriptor_capacity: 0,
                };
                let owner = RegionSetOwner::build(&domain.lease, input).unwrap();
                let head = owner
                    .direct_execution_word_for_test(DirectSpace::Young, 0, DirectKind::Cons)
                    .unwrap();
                let scalar = ExecutionWord::small(-17).unwrap();
                let roots = [head, scalar, head, ExecutionWord::nil()]
                    .repeat(1024)
                    .into_boxed_slice();
                let original_roots = roots.clone();
                let before = owner_projection_state(&owner);
                let selector = fault.map_or_else(
                    RelocationFaultSelector::default,
                    RelocationFaultSelector::selected,
                );
                let result =
                    owner.collect_stopped_inner(Some(&domain.lease), roots, mode, None, selector);
                if let Some(fault) = fault {
                    let failure = result.err().expect("selected collection boundary rejects");
                    assert!(matches!(
                        failure.rejection,
                        B5RelocationRejection::Injected(observed) if observed == fault
                    ));
                    assert_eq!(failure.roots, original_roots);
                    assert_eq!(owner_projection_state(&failure.owner), before);
                    failure.owner.close();
                    continue;
                }
                let success = result.ok().expect("duplicate inventory collects");
                assert_eq!(success.roots.len(), original_roots.len());
                assert_eq!(success.report.roots_rewritten, original_roots.len());
                for chunk in success.roots.chunks_exact(4) {
                    assert_eq!(
                        chunk,
                        &[
                            success.roots[0],
                            scalar,
                            success.roots[0],
                            ExecutionWord::nil()
                        ]
                    );
                }
                let source = LiveB5Source::open(&success.owner).unwrap();
                assert_eq!(source.descriptor.young_len, 2);
                // Minor collection retains the unrooted old cons through its
                // implicit suffix; full and hibernate discard it.
                assert_eq!(
                    source.descriptor.old_len,
                    if mode == B5CollectionMode::Minor && has_old {
                        2
                    } else {
                        0
                    }
                );
                assert_eq!(
                    source.word(DirectSpace::Young, 0).unwrap(),
                    ObjectStorageWord::execution(ExecutionWord::small(41).unwrap())
                );
                assert_eq!(
                    source.word(DirectSpace::Young, 1).unwrap(),
                    ObjectStorageWord::execution(ExecutionWord::nil())
                );
                let expected_head = success
                    .owner
                    .direct_execution_word_for_test(DirectSpace::Young, 0, DirectKind::Cons)
                    .unwrap();
                assert_eq!(success.roots[0], expected_head);
                success.owner.close();
            }
        }
    }
}

#[test]
fn b5_collection_keeps_header_only_owner_without_replacement() {
    let domain = Domain::new();
    let owner = RegionSetOwner::build(&domain.lease, FreshB5Input::empty()).unwrap();
    let roots = vec![nil_word(), ExecutionWord::small(41).unwrap()].into_boxed_slice();
    let original_roots = roots.clone();
    reset_test_lifecycle();

    let success = owner
        .collect_stopped(roots)
        .ok()
        .expect("a header-only owner needs no replacement");
    assert_eq!(success.roots, original_roots);
    assert!(success.owner.is_empty().unwrap());
    assert_eq!(success.report.previous, CanonicalDescriptor::default());
    assert_eq!(success.report.replacement, CanonicalDescriptor::default());
    assert_eq!(success.retirement_incident, None);
    assert_eq!(test_lifecycle().allocation_attempts, 0);
    assert_eq!(test_lifecycle().allocations, 0);
    assert_eq!(test_lifecycle().deallocations, 0);
    assert_eq!(test_lifecycle().relocation_attempts, 0);
    assert_eq!(test_lifecycle().relocation_commits, 0);
    success.owner.close();
}

#[test]
fn b5_collection_preflights_generation_exhaustion_without_cloning() {
    let maximum = DescriptorSlotGeneration::for_test(NonZeroU64::MAX);
    assert_eq!(
        collected_descriptor_generation(2, 2, maximum, DescriptorSlotGeneration::INITIAL).unwrap(),
        maximum
    );
    assert!(matches!(
        collected_descriptor_generation(2, 0, DescriptorSlotGeneration::INITIAL, maximum),
        Err(B5RelocationRejection::DescriptorSlotGenerationExhausted {
            source_slot: 2,
            destination_slot: 0,
        })
    ));
}

#[test]
fn b5_collection_walks_selected_direct_and_fresh_record_families() {
    let domain = Domain::new();
    let (owner, roots) = all_admitted_relocation_fixture(&domain);
    let source = LiveB5Source::open(&owner).unwrap();
    let expected_kinds = source.record_kinds().collect::<Vec<_>>();
    assert_eq!(
        expected_kinds.as_slice(),
        &[
            DescriptorRecordKind::ResidentRef,
            DescriptorRecordKind::ResidentMagicRef,
            DescriptorRecordKind::ResidentFun,
            DescriptorRecordKind::ResidentPort,
            DescriptorRecordKind::ResidentResource,
            DescriptorRecordKind::ResidentPid,
            DescriptorRecordKind::ResidentNativeRecord,
            DescriptorRecordKind::ResidentBinaryLease,
            DescriptorRecordKind::ResidentMatchContext,
            DescriptorRecordKind::ResidentNativeRecord,
        ],
        "FreshB5Input retains legacy records, while the fixture adds selected direct families"
    );
    let success = owner
        .collect_stopped(roots)
        .ok()
        .expect("the complete admitted family graph collects");
    assert_eq!(success.report.reachable_young_objects, 6);
    assert_eq!(success.report.reachable_young_words, 21);
    assert_eq!(success.report.reachable_old_objects, 1);
    assert_eq!(success.report.reachable_old_words, 2);
    let expected_survivors = expected_kinds
        .iter()
        .copied()
        .filter(|kind| *kind != DescriptorRecordKind::ResidentBinaryLease)
        .collect::<Vec<_>>();
    assert_eq!(
        success.report.reachable_descriptors,
        expected_survivors.len()
    );
    let candidate = LiveB5Source::open(&success.owner).unwrap();
    assert_eq!(
        candidate.record_kinds().collect::<Vec<_>>(),
        expected_survivors
    );
    let map_root = success
        .owner
        .with_owner_term_ref(success.roots[0], |tuple| {
            assert_eq!(tuple.tuple_arity().unwrap(), Some(3));
            tuple.tuple_element_word(1).unwrap()
        })
        .unwrap()
        .expect("the admitted tuple retains its direct-map field");
    let DecodedExecutionWord::Direct(reference) = map_root.decode().unwrap() else {
        panic!("collection retains the selected direct map allocation");
    };
    let (space, start, _) = candidate
        .direct_coordinate(reference, RelocationWordLocation::Root(0))
        .unwrap();
    let view = DirectMapAllocationView::at(&candidate, space, start)
        .unwrap()
        .expect("the selected map remains a typed direct allocation");
    assert_eq!(
        view.kind(),
        DirectMapAllocationKind::FlatMap { pair_count: 2 }
    );
    assert!(!view.is_private());
    assert_eq!(
        resident_map_pairs(&success.owner, map_root),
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
    let reachability = trace_b5_reachability(&candidate, &success.roots).unwrap();
    assert!(reachability.is_complete(&candidate).unwrap());
    assert_eq!(reachability.binary_vheap, B5BinaryVHeapScan::default());
    success.owner.close();
}

#[test]
fn b5_collection_retains_an_actually_published_literal_area() {
    let domain = Domain::new();
    let fragments = HamtFragmentDomain::new(&domain.vm);
    let (fragment, source_probe) = fragments.sealed_tuple(&[31, 37]);
    let value = fragment
        .into_owned_roots()
        .unwrap()
        .into_terms()
        .next()
        .unwrap();
    let mutation =
        crate::ResidentPersistentTermStoreVersion::new(domain.owner.fragment_publication_domain())
            .put(OwnedTerm::portable_small(1).unwrap(), value)
            .unwrap();
    let version = publish_persistent_term_mutation(mutation);
    assert!(source_probe.upgrade().is_none());

    let value = version
        .lookup(OwnedTerm::portable_small(1).unwrap())
        .unwrap()
        .unwrap();
    let prepared = OwnedTerm::prepare_same_vm_process_import_batch(
        vec![value.clone(), value],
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
    assert_eq!(imported.exported_roots.len(), 2);
    assert_eq!(imported.exported_roots[0], imported.exported_roots[1]);
    let DecodedExecutionWord::External(reference) = imported.exported_roots[0].decode().unwrap()
    else {
        panic!("a published persistent value retains its original literal area root");
    };
    let source = LiveB5Source::open(&owner).unwrap();
    let (slot, plan, record) = source
        .record_pointer(usize::try_from(reference.owner_slot() - 1).unwrap())
        .unwrap();
    assert_eq!(plan.kind, DescriptorRecordKind::ResidentLiteralArea);
    assert_eq!(slot.generation, DescriptorSlotGeneration::INITIAL);
    let original_area = record.literal_area().clone();
    assert!(original_area.is_live());
    assert_eq!(original_area.original_semantic_words(), 6);
    // The complete binding includes its three-word key/value envelope.
    // The only compound publication root is the three-word value tuple.
    assert_eq!(original_area.root_count(), 1);
    assert_eq!(original_area.root_semantic_words(0), Some(3));
    assert!(original_area.original_physical_words() > 0);
    owner
        .with_owner_term_ref(imported.exported_roots[0], |term| {
            assert_eq!(term.tuple_arity().unwrap(), Some(2));
            assert_eq!(
                term.tuple_element_word(0).unwrap(),
                Some(ExecutionWord::small(31).unwrap())
            );
            assert_eq!(
                term.tuple_element_word(1).unwrap(),
                Some(ExecutionWord::small(37).unwrap())
            );
        })
        .unwrap();

    let collected = owner
        .collect_stopped(imported.exported_roots)
        .ok()
        .expect("collection retains the published literal binding and exact roots");
    assert_eq!(collected.roots[0], collected.roots[1]);
    assert_eq!(collected.report.reachable_descriptors, 1);
    let source = LiveB5Source::open(&collected.owner).unwrap();
    assert_eq!(
        source.record_kinds().collect::<Vec<_>>(),
        [DescriptorRecordKind::ResidentLiteralArea]
    );
    let (_, plan, record) = source.record_pointer(0).unwrap();
    assert_eq!(plan.kind, DescriptorRecordKind::ResidentLiteralArea);
    let collected_area = record.literal_area();
    assert!(original_area.same_source(collected_area));
    assert_eq!(
        collected_area.original_semantic_words(),
        original_area.original_semantic_words()
    );
    assert_eq!(
        collected_area.original_physical_words(),
        original_area.original_physical_words()
    );
    collected
        .owner
        .with_owner_term_ref(collected.roots[0], |term| {
            assert_eq!(term.tuple_arity().unwrap(), Some(2));
            assert_eq!(
                term.tuple_element_word(0).unwrap(),
                Some(ExecutionWord::small(31).unwrap())
            );
            assert_eq!(
                term.tuple_element_word(1).unwrap(),
                Some(ExecutionWord::small(37).unwrap())
            );
        })
        .unwrap();
    collected.owner.close();
    drop(version);
}

#[test]
fn b5_collection_retains_support_lease_reached_only_by_binary_windows() {
    let domain = Domain::new();
    let BinaryGraphFixture {
        owner,
        roots,
        payload,
        ..
    } = binary_graph_fixture(&domain);
    assert_eq!(Arc::strong_count(&payload), 3);

    let success = owner
        .collect_stopped(roots)
        .ok()
        .expect("binary windows retain their support-only leases");
    assert_eq!(success.report.reachable_young_objects, 4);
    assert_eq!(success.report.reachable_young_words, 21);
    assert_eq!(success.report.reachable_old_objects, 1);
    assert_eq!(success.report.reachable_old_words, 6);
    assert_eq!(success.report.reachable_descriptors, 4);
    assert_eq!(Arc::strong_count(&payload), 3);
    let candidate = LiveB5Source::open(&success.owner).unwrap();
    let reachability = trace_b5_reachability(&candidate, &success.roots).unwrap();
    assert!(reachability.is_complete(&candidate).unwrap());
    assert_eq!(
        reachability.binary_vheap,
        B5BinaryVHeapScan {
            young_words: 128,
            old_words: 128,
            young_leases: 1,
            old_leases: 1,
        }
    );
    success.owner.close();
    assert_eq!(Arc::strong_count(&payload), 1);
}

#[test]
fn b5_collection_modes_transition_binary_leases_and_exact_hibernate_storage() {
    let domain = Domain::new();
    for (mode, expected_generation, expected_vheap) in [
        (
            B5CollectionMode::Minor,
            BinaryLeaseGeneration::Young,
            B5BinaryVHeapScan {
                young_words: 128,
                old_words: 128,
                young_leases: 1,
                old_leases: 1,
            },
        ),
        (
            B5CollectionMode::Full,
            BinaryLeaseGeneration::Young,
            B5BinaryVHeapScan {
                young_words: 256,
                old_words: 0,
                young_leases: 2,
                old_leases: 0,
            },
        ),
        (
            B5CollectionMode::Hibernate,
            BinaryLeaseGeneration::Young,
            B5BinaryVHeapScan {
                young_words: 256,
                old_words: 0,
                young_leases: 2,
                old_leases: 0,
            },
        ),
    ] {
        let fixture = binary_graph_fixture(&domain);
        let success = fixture
            .owner
            .collect_stopped_for(&domain.lease, fixture.roots, mode, None)
            .unwrap_or_else(|failure| {
                panic!(
                    "collection mode {mode:?} retains the binary graph: {:?}",
                    failure.rejection,
                )
            });
        assert_eq!(success.report.binary_vheap, expected_vheap);
        let descriptor = LiveB5Source::open(&success.owner).unwrap().descriptor;
        match mode {
            B5CollectionMode::Minor => {
                assert_eq!(descriptor.young_len, 21);
                assert_eq!(descriptor.old_len, 6);
            }
            B5CollectionMode::Full | B5CollectionMode::Hibernate => {
                assert_eq!(descriptor.young_len, 27);
                assert_eq!(descriptor.old_len, 0);
            }
            B5CollectionMode::Preserve => unreachable!(),
        }
        assert_eq!(
            descriptor.cold_capacity,
            if mode == B5CollectionMode::Hibernate {
                descriptor.cold_len
            } else {
                6
            }
        );
        for slot in [1_u32, 2] {
            let reference = success
                .owner
                .descriptor_reference(NonZeroU32::new(slot).unwrap())
                .unwrap();
            match success.owner.project_descriptor(reference).unwrap() {
                ResidentDescriptorView::BinaryLease(lease) => {
                    assert_eq!(
                        lease.generation(),
                        if mode == B5CollectionMode::Minor && slot == 2 {
                            BinaryLeaseGeneration::Old
                        } else {
                            expected_generation
                        }
                    );
                }
                _ => panic!("the binary support slot must remain a typed lease"),
            }
        }
        let context = success
            .owner
            .descriptor_reference(NonZeroU32::new(3).unwrap())
            .unwrap();
        match success.owner.project_descriptor(context).unwrap() {
            ResidentDescriptorView::MatchContext(context) => {
                LiveB5Source::open(&success.owner)
                    .unwrap()
                    .validate_match_context_source(
                        context,
                        RelocationWordLocation::DescriptorChild {
                            one_based_slot: NonZeroU32::new(3).unwrap(),
                            index: 0,
                        },
                    )
                    .unwrap();
            }
            _ => panic!("the match context must retain its binary alias"),
        }
        let success = if mode == B5CollectionMode::Minor {
            let fragments = HamtFragmentDomain::new(&domain.vm);
            let fragment = fragments.sealed_leased_binary(
                BinaryStorage::ordinary(Arc::clone(&fixture.payload)),
                ObjectKind::Binary,
                8192,
                0,
                2,
            );
            let transit = success
                .owner
                .prepare_fragment_heap_copy_transit(&domain.lease, fragment)
                .unwrap();
            let imported = success
                .owner
                .install_fragment_copy(&domain.lease, success.roots, transit)
                .unwrap_or_else(|_| panic!("fresh aliased binary imports preserve existing ages"));
            assert_eq!(imported.exported_roots[0], imported.exported_roots[1]);
            let mut roots = imported.existing_roots.into_vec();
            roots.extend_from_slice(&imported.exported_roots);
            let promoted = imported
                .owner
                .collect_stopped_for(
                    &domain.lease,
                    roots.into_boxed_slice(),
                    B5CollectionMode::Minor,
                    None,
                )
                .ok()
                .expect("the previous young lease promotes while the fresh import stays young");
            assert_eq!(
                promoted.report.binary_vheap,
                B5BinaryVHeapScan {
                    young_words: 128,
                    old_words: 256,
                    young_leases: 1,
                    old_leases: 2,
                }
            );
            assert_eq!(promoted.owner.generation_word_lens(), (6, 27));
            let full = promoted
                .owner
                .collect_stopped_for(&domain.lease, promoted.roots, B5CollectionMode::Full, None)
                .ok()
                .expect("full collection resets all original and imported lease ages");
            assert_eq!(
                full.report.binary_vheap,
                B5BinaryVHeapScan {
                    young_words: 384,
                    old_words: 0,
                    young_leases: 3,
                    old_leases: 0,
                }
            );
            full
        } else {
            success
        };
        success.owner.close();
        assert_eq!(Arc::strong_count(&fixture.payload), 1);
    }

    // Sparse-live full collection preserves the admitted young/cold
    // reserve; hibernate alone compacts those capacities to live lengths.
    // Record actual B5 requested bytes, independently of shared payload.
    let mut retained_bytes = [0; 2];
    for (index, mode) in [B5CollectionMode::Full, B5CollectionMode::Hibernate]
        .into_iter()
        .enumerate()
    {
        reset_test_lifecycle();
        let fixture = binary_graph_fixture(&domain);
        let grown = fixture
            .owner
            .grow_stopped(
                fixture.roots,
                B5Growth {
                    young_capacity: 256,
                    old_capacity: 64,
                    cold_capacity: 64,
                },
            )
            .ok()
            .expect("the binary graph admits sparse storage before collection");
        let before_bytes = grown.owner.requested_bytes().unwrap();
        assert_eq!(Arc::strong_count(&fixture.payload), 3);
        let collected = grown
            .owner
            .collect_stopped_for(&domain.lease, grown.roots, mode, None)
            .ok()
            .expect("sparse storage keeps the same binary graph");
        let descriptor = LiveB5Source::open(&collected.owner).unwrap().descriptor;
        assert_eq!(descriptor.young_len, 27);
        assert_eq!(descriptor.old_capacity, 0);
        assert_eq!(descriptor.cold_len, 4);
        match mode {
            B5CollectionMode::Full => {
                assert_eq!(descriptor.young_capacity, 256);
                assert_eq!(descriptor.cold_capacity, 64);
            }
            B5CollectionMode::Hibernate => {
                assert_eq!(descriptor.young_capacity, descriptor.young_len);
                assert_eq!(descriptor.cold_capacity, descriptor.cold_len);
            }
            _ => unreachable!(),
        }
        retained_bytes[index] = collected.owner.requested_bytes().unwrap();
        assert!(
            retained_bytes[index] < before_bytes,
            "both modes retire the previous old-space capacity"
        );
        assert_eq!(
            Arc::strong_count(&fixture.payload),
            3,
            "capacity compaction preserves both exact shared binary leases"
        );
        eprintln!(
            "sparse {mode:?}: source B5 requested bytes={before_bytes}, retained B5 requested bytes={}; shared payload bytes={} excluded",
            retained_bytes[index],
            fixture.payload.len()
        );
        collected.owner.close();
        assert_eq!(
            Arc::strong_count(&fixture.payload),
            1,
            "owner death releases both shared leases exactly once"
        );
        let lifecycle = test_lifecycle();
        assert_eq!(
            lifecycle.allocations, lifecycle.deallocations,
            "build, growth and collection leave no B5 allocation after owner death"
        );
    }
    assert!(
        retained_bytes[0] > retained_bytes[1],
        "full collection's admitted reserve is a real retained-byte floor"
    );
}

#[test]
fn b5_collection_modes_preserve_minor_slots_and_replace_dead_full_sources() {
    let domain = Domain::new();
    for mode in [
        B5CollectionMode::Minor,
        B5CollectionMode::Full,
        B5CollectionMode::Hibernate,
    ] {
        let input = FreshB5Input {
            young: direct_input_with_capacity(2, 64, DirectStartShape::Cons),
            old: FreshDirectInput::empty(),
            resident_descriptors: (0..8)
                .map(|_| Some(cold_compound(1)))
                .collect::<Vec<_>>()
                .into_boxed_slice(),
            descriptor_capacity: 32,
        };
        let owner = RegionSetOwner::build(&domain.lease, input).unwrap();
        reset_test_lifecycle();
        let success = owner
            .collect_stopped_for(
                &domain.lease,
                vec![nil_word(), ExecutionWord::small(7).unwrap()].into_boxed_slice(),
                mode,
                None,
            )
            .ok()
            .expect("each collection mode publishes its selected storage policy");
        assert_eq!(
            success.roots.as_ref(),
            [nil_word(), ExecutionWord::small(7).unwrap()]
        );
        assert_eq!(success.report.previous.young_len, 2);
        assert_eq!(success.report.previous.cold_len, 8);
        if mode == B5CollectionMode::Minor {
            let source = LiveB5Source::open(&success.owner).unwrap();
            assert_eq!(source.descriptor.young_len, 0);
            assert_eq!(source.descriptor.old_len, 0);
            assert_eq!(source.descriptor.old_capacity, 0);
            assert_eq!(source.descriptor.cold_len, 8);
            assert_eq!(source.core.cold_occupied, 0);
            assert!(source.core.cold.iter().all(|slot| slot.record.is_vacant()));
            assert_eq!(success.report.replacement.cold_len, 8);
        } else {
            assert!(success.owner.is_empty().unwrap());
            assert_eq!(success.report.replacement, CanonicalDescriptor::default());
        }
        assert_eq!(success.retirement_incident, None);
        let lifecycle = test_lifecycle();
        let replacement_owners = usize::from(mode != B5CollectionMode::Minor);
        assert_eq!(lifecycle.allocation_attempts, replacement_owners);
        assert_eq!(lifecycle.allocations, replacement_owners);
        assert_eq!(lifecycle.deallocations, replacement_owners);
        assert_eq!(
            success.report.region_set_allocations_live_before_swap,
            1 + replacement_owners
        );
        assert_eq!(lifecycle.initialized_records_dropped, 8);
        assert_eq!(lifecycle.relocation_commits, 1);
        success.owner.close();
    }
}

#[test]
fn collection_exclusion_counts_only_graphs_private_to_the_selected_range_before_minor_old_roots() {
    let domain = Domain::new();
    let mut owner = RegionSetOwner::build(&domain.lease, inhabited_input()).unwrap();
    let young = owner
        .direct_execution_word_for_test(DirectSpace::Young, 0, DirectKind::Boxed)
        .unwrap();
    let old = owner
        .direct_execution_word_for_test(DirectSpace::Old, 0, DirectKind::Cons)
        .unwrap();
    let mut roots = vec![young, young, old];

    let commit = owner
        .compact_stopped_roots_with_excluded_range(
            &domain.lease,
            RegionSetCollectionKind::Minor,
            &mut roots,
            Some(RegionSetCollectionRootRange::new(1, 2)),
        )
        .unwrap();

    assert_eq!(
        commit.report.excluded,
        RegionSetCollectionExcludedReachability {
            young_heap_words_before: 0,
            young_fragment_words_before: 0,
            old_heap_words_before: 2,
            young_survivor_words_before: 0,
            young_heap_words_after: 0,
            young_survivor_words_after: 0,
            young_fragment_words_after: 0,
            promoted_heap_words: 0,
            old_heap_words_after: 2,
            young_direct_words_before: 0,
            old_direct_words_before: 2,
            young_binary_words_before: 0,
            old_binary_words_before: 0,
            young_binary_credited_words_before: 0,
            old_binary_credited_words_before: 0,
            young_binary_policy_words_after: 0,
            old_binary_policy_words_after: 0,
            young_direct_words_after: 0,
            old_direct_words_after: 2,
            young_binary_words_after: 0,
            old_binary_words_after: 0,
        },
        "the duplicated young graph is shared with an ordinary root, while the old cons remains exclusive even though minor GC later adds implicit old roots"
    );
    owner.close();
}

#[test]
fn collection_exclusion_counts_boxed_integer_words_once_per_original_object() {
    let domain = Domain::new();
    let (mut owner, integers) = direct_bigint_owner(
        &domain,
        &[
            (ResidentBigIntSign::Positive, &[7, 1]),
            (ResidentBigIntSign::Positive, &[9, 1]),
        ],
    );
    assert_eq!(owner.heap_word_observation().young_words, 6);
    // The first box is shared with an ordinary root. Only the distinct second
    // object is private to the selected mailbox range; aliases add no charge.
    let mut roots = [integers[0], integers[0], integers[1], integers[1]];
    let commit = owner
        .compact_stopped_roots_with_excluded_range(
            &domain.lease,
            RegionSetCollectionKind::Full,
            &mut roots,
            Some(RegionSetCollectionRootRange::new(1, 3)),
        )
        .unwrap();
    assert_eq!(commit.report.excluded.young_heap_words_before, 3);
    assert_eq!(commit.report.excluded.young_heap_words_after, 3);
    assert_eq!(commit.report.excluded.young_direct_words_before, 4);
    assert_eq!(owner.heap_word_observation().young_survivor_words, 6);
    owner.close();
}

#[test]
fn collection_exclusion_counts_float_words_once_per_original_object() {
    let domain = Domain::new();
    let (mut owner, floats) = direct_float_owner(&domain, &[13.25, -0.0]);
    assert_eq!(owner.heap_word_observation().young_words, 4);
    // Only the second float belongs exclusively to the mailbox root range.
    let mut roots = [floats[0], floats[0], floats[1], floats[1]];
    let commit = owner
        .compact_stopped_roots_with_excluded_range(
            &domain.lease,
            RegionSetCollectionKind::Full,
            &mut roots,
            Some(RegionSetCollectionRootRange::new(1, 3)),
        )
        .unwrap();
    assert_eq!(commit.report.excluded.young_heap_words_before, 2);
    assert_eq!(commit.report.excluded.young_heap_words_after, 2);
    assert_eq!(commit.report.excluded.young_direct_words_before, 2);
    assert_eq!(owner.heap_word_observation().young_survivor_words, 4);
    owner.close();
}

#[test]
fn collection_exclusion_counts_identity_shells_once_per_original_object() {
    let domain = Domain::new();
    let node = Atom::known("marked-copy@identity.test");
    let mut owner = RegionSetOwner::build(
        &domain.lease,
        FreshB5Input {
            young: {
                let mut young = FreshDirectInput::empty();
                append_direct_object(&mut young, direct_local_ref_words(&domain, &[17, 19, 23]));
                young
            },
            old: FreshDirectInput::empty(),
            resident_descriptors: vec![Some(ResidentDescriptorInput::Ref(ResidentRefDescriptor {
                identity: Ref::external(erly_symbols::Ref::new(node, 41, &[29, 31, 37]).unwrap()),
            }))]
            .into_boxed_slice(),
            descriptor_capacity: 1,
        },
    )
    .unwrap();
    assert_eq!(owner.heap_word_observation().young_words, 8);
    // The ordinary root shares the first reference. Only the external
    // reference is exclusive to the duplicated mailbox range; PID costs zero.
    let local_ref = owner
        .direct_execution_word_for_test(DirectSpace::Young, 0, DirectKind::Boxed)
        .unwrap();
    let mut roots = [
        local_ref,
        local_ref,
        external_word(1),
        external_word(1),
        ExecutionWord::local_pid(43, 3).unwrap(),
    ];
    let commit = owner
        .compact_stopped_roots_with_excluded_range(
            &domain.lease,
            RegionSetCollectionKind::Full,
            &mut roots,
            Some(RegionSetCollectionRootRange::new(1, 4)),
        )
        .unwrap();
    assert_eq!(commit.report.excluded.young_heap_words_before, 5);
    assert_eq!(commit.report.excluded.young_heap_words_after, 5);
    assert_eq!(commit.report.excluded.young_direct_words_before, 0);
    assert_eq!(owner.heap_word_observation().young_survivor_words, 8);
    owner
        .compact_stopped_roots(&domain.lease, RegionSetCollectionKind::Minor, &mut roots)
        .unwrap();
    let observation = owner.heap_word_observation();
    assert_eq!((observation.young_words, observation.old_words), (0, 8));
    owner.close();
}

#[test]
fn collection_exclusion_tracks_binary_payload_across_a_full_generation_transition() {
    let domain = Domain::new();
    let fixture = binary_graph_fixture(&domain);
    let BinaryGraphFixture {
        mut owner,
        payload,
        old_binary_index,
        ..
    } = fixture;
    let old_binary = owner
        .direct_execution_word_for_test(DirectSpace::Old, old_binary_index, DirectKind::Boxed)
        .unwrap();
    let mut roots = vec![nil_word(), old_binary];

    let commit = owner
        .compact_stopped_roots_with_excluded_range(
            &domain.lease,
            RegionSetCollectionKind::Full,
            &mut roots,
            Some(RegionSetCollectionRootRange::new(1, 1)),
        )
        .unwrap();
    let payload_words = payload.len() / BEAM_WORD_BYTES;
    assert_eq!(commit.report.excluded.old_direct_words_before, 6);
    assert_eq!(commit.report.excluded.young_direct_words_after, 6);
    assert_eq!(commit.report.excluded.old_direct_words_after, 0);
    assert_eq!(commit.report.excluded.old_heap_words_before, 8);
    assert_eq!(commit.report.excluded.young_heap_words_after, 8);
    assert_eq!(
        (
            commit.report.excluded.young_binary_words_before,
            commit.report.excluded.old_binary_words_before,
            commit.report.excluded.young_binary_words_after,
            commit.report.excluded.old_binary_words_after,
        ),
        (0, payload_words, payload_words, 0)
    );
    owner.close();
}

#[test]
fn collection_exclusion_does_not_charge_a_binary_shared_with_an_ordinary_root() {
    let domain = Domain::new();
    let fixture = binary_graph_fixture(&domain);
    let BinaryGraphFixture {
        mut owner,
        old_binary_index,
        ..
    } = fixture;
    let old_binary = owner
        .direct_execution_word_for_test(DirectSpace::Old, old_binary_index, DirectKind::Boxed)
        .unwrap();
    let mut roots = vec![old_binary, old_binary];

    let commit = owner
        .compact_stopped_roots_with_excluded_range(
            &domain.lease,
            RegionSetCollectionKind::Full,
            &mut roots,
            Some(RegionSetCollectionRootRange::new(1, 1)),
        )
        .unwrap();

    assert_eq!(
        commit.report.excluded,
        RegionSetCollectionExcludedReachability::default(),
        "a binary graph retained by an ordinary root is not mailbox-exclusive"
    );
    owner.close();
}

#[test]
fn collection_exclusion_accepts_empty_ranges_and_rejects_invalid_ranges_before_withdrawal() {
    let domain = Domain::new();
    let mut owner = RegionSetOwner::build(&domain.lease, inhabited_input()).unwrap();
    let root = owner
        .direct_execution_word_for_test(DirectSpace::Young, 0, DirectKind::Boxed)
        .unwrap();
    let mut roots = vec![root];
    let original = roots.clone();

    assert_eq!(
        owner
            .compact_stopped_roots_with_excluded_range(
                &domain.lease,
                RegionSetCollectionKind::Full,
                &mut roots,
                Some(RegionSetCollectionRootRange::new(1, 1)),
            )
            .unwrap_err(),
        RegionSetCollectionRejection::RootRange {
            start: 1,
            len: 1,
            roots: 1,
        }
    );
    assert_eq!(roots, original, "range rejection cannot rewrite a root");

    let root_count = roots.len();
    let commit = owner
        .compact_stopped_roots_with_excluded_range(
            &domain.lease,
            RegionSetCollectionKind::Full,
            &mut roots,
            Some(RegionSetCollectionRootRange::new(root_count, 0)),
        )
        .expect("the same owner remains usable and an end-position empty range is valid");
    assert_eq!(
        commit.report.excluded,
        RegionSetCollectionExcludedReachability::default()
    );
    owner.close();
}

#[test]
fn b5_miri_expanded_typed_families_relocate_mixed_cycles_and_aliases() {
    let domain = Domain::new();
    let (owner, roots) = all_admitted_relocation_fixture(&domain);
    let before = owner_projection_state(&owner);
    let original_base = before.base_address;
    let original_roots_address = roots.as_ptr().addr();
    let original_external_roots =
        [5, 6, 7, 8, 9, 10, 11, 13, 14].map(|index| (index, roots[index]));
    let references = (1..=10)
        .map(|slot| {
            owner
                .descriptor_reference(NonZeroU32::new(slot).unwrap())
                .unwrap()
        })
        .collect::<Vec<_>>();
    reset_test_lifecycle();

    let B5RelocationSuccess {
        owner,
        roots,
        report,
        retirement_incident,
    } = owner
        .grow_stopped(roots, ALL_ADMITTED_GROWTH)
        .ok()
        .expect("the expanded exact typed graph relocates");
    assert_eq!(retirement_incident, None);
    let after = owner_projection_state(&owner);
    assert_ne!(after.base_address, original_base);
    assert_ne!(roots.as_ptr().addr(), original_roots_address);
    assert_eq!(after.identity.0, before.identity.0);
    assert_ne!(after.identity.1, before.identity.1);
    for reference in &references {
        assert!(matches!(
            owner.project_descriptor(*reference),
            Err(B5ProjectionRejection::ScopeEpochMismatch { .. })
        ));
    }
    let references = (1..=10)
        .map(|slot| {
            owner
                .descriptor_reference(NonZeroU32::new(slot).unwrap())
                .unwrap()
        })
        .collect::<Vec<_>>();
    assert_eq!(roots[0], roots[1]);
    for (index, original) in original_external_roots {
        assert_eq!(roots[index], original);
    }

    let young = owner
        .direct_execution_word_for_test(DirectSpace::Young, 0, DirectKind::Boxed)
        .unwrap();
    let old = owner
        .direct_execution_word_for_test(DirectSpace::Old, 0, DirectKind::Cons)
        .unwrap();
    let binary = owner
        .direct_execution_word_for_test(DirectSpace::Young, 4, DirectKind::Boxed)
        .unwrap();
    let big_int = owner
        .direct_execution_word_for_test(DirectSpace::Young, 7, DirectKind::Boxed)
        .unwrap();
    let float = owner
        .direct_execution_word_for_test(DirectSpace::Young, 11, DirectKind::Boxed)
        .unwrap();
    let legacy_flat_map = external_word(7);
    let match_context = external_word(9);
    let native_record = external_word(10);
    let direct_map = owner
        .with_owner_term_ref(young, |tuple| tuple.tuple_element_word(1).unwrap())
        .unwrap()
        .expect("the moved tuple retains its selected map");
    let DecodedExecutionWord::Direct(map_reference) = direct_map.decode().unwrap() else {
        panic!("the tuple retains its selected direct FlatMap");
    };
    let source = LiveB5Source::open(&owner).unwrap();
    let (space, start, _) = source
        .direct_coordinate(map_reference, RelocationWordLocation::Root(0))
        .unwrap();
    let view = DirectMapAllocationView::at(&source, space, start)
        .unwrap()
        .expect("the grown tuple retains its direct map allocation");
    assert_eq!(
        view.kind(),
        DirectMapAllocationKind::FlatMap { pair_count: 2 }
    );
    assert!(!view.is_private());
    assert_eq!(
        resident_map_pairs(&owner, direct_map),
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
    assert_eq!(roots[0], young);
    assert_eq!(roots[2], old);
    assert_eq!(roots[3], big_int);
    assert_eq!(roots[4], float);
    assert_eq!(roots[15], big_int);
    assert_eq!(execution_at(&owner, DirectSpace::Young, 1), old);
    assert_eq!(execution_at(&owner, DirectSpace::Young, 2), direct_map);
    assert_eq!(execution_at(&owner, DirectSpace::Young, 3), young);
    assert_eq!(execution_at(&owner, DirectSpace::Old, 0), young);
    assert_eq!(execution_at(&owner, DirectSpace::Old, 1), native_record);
    assert_eq!(roots[12], binary);
    assert_eq!(roots[13], match_context);
    owner
        .with_owner_term_ref(big_int, |term| {
            assert_eq!(
                term.direct_bigint_view()
                    .unwrap()
                    .map(|view| (view.sign, view.iter_limbs().collect::<Vec<_>>())),
                Some((ResidentBigIntSign::Negative, vec![0x1234_u64, 0x5678]))
            );
        })
        .unwrap();
    owner
        .with_owner_term_ref(float, |term| {
            assert_eq!(term.exact_f64().unwrap(), Some(-12.5));
        })
        .unwrap();

    match owner.project_descriptor(references[0]).unwrap() {
        ResidentDescriptorView::Ref(descriptor) => {
            assert_eq!(descriptor.identity.ids(), &[7, 8, 9]);
            assert!(!descriptor.identity.is_internal());
        }
        ResidentDescriptorView::MagicRef(_)
        | ResidentDescriptorView::Port(_)
        | ResidentDescriptorView::Resource(_)
        | ResidentDescriptorView::Pid(_)
        | ResidentDescriptorView::NativeRecord(_)
        | ResidentDescriptorView::BinaryLease(_)
        | ResidentDescriptorView::MatchContext(_) => panic!("wrong concrete descriptor"),
    }
    match owner.project_descriptor(references[1]).unwrap() {
        ResidentDescriptorView::MagicRef(descriptor) => {
            assert_eq!(
                descriptor.identity.local_parts(&domain.vm),
                Some(&[10, 11, 12][..])
            );
            assert_eq!(descriptor.payload.downcast_ref::<u64>(), Some(&0x84));
        }
        ResidentDescriptorView::Ref(_)
        | ResidentDescriptorView::Port(_)
        | ResidentDescriptorView::Resource(_)
        | ResidentDescriptorView::Pid(_)
        | ResidentDescriptorView::NativeRecord(_)
        | ResidentDescriptorView::BinaryLease(_)
        | ResidentDescriptorView::MatchContext(_) => panic!("wrong concrete descriptor"),
    }
    let fun = owner.project_fun_descriptor(references[2]).unwrap();
    assert_eq!(fun.environment, [young, old]);
    assert_eq!(fun.kind, FunKind::Local);

    match owner.project_descriptor(references[3]).unwrap() {
        ResidentDescriptorView::Port(descriptor) => {
            assert_eq!(descriptor.identity.local_parts(&domain.vm), Some(13));
        }
        ResidentDescriptorView::Ref(_)
        | ResidentDescriptorView::MagicRef(_)
        | ResidentDescriptorView::Resource(_)
        | ResidentDescriptorView::Pid(_)
        | ResidentDescriptorView::NativeRecord(_)
        | ResidentDescriptorView::BinaryLease(_)
        | ResidentDescriptorView::MatchContext(_) => panic!("wrong concrete descriptor"),
    }
    match owner.project_descriptor(references[4]).unwrap() {
        ResidentDescriptorView::Resource(descriptor) => {
            let DescriptorProjectionState::Resource { identity, .. } = before.descriptors[4] else {
                panic!("wrong source descriptor")
            };
            assert_eq!(descriptor.resource.as_ptr().addr(), identity);
            assert!(!descriptor.resource.is_closed());
        }
        ResidentDescriptorView::Ref(_)
        | ResidentDescriptorView::MagicRef(_)
        | ResidentDescriptorView::Port(_)
        | ResidentDescriptorView::Pid(_)
        | ResidentDescriptorView::NativeRecord(_)
        | ResidentDescriptorView::BinaryLease(_)
        | ResidentDescriptorView::MatchContext(_) => panic!("wrong concrete descriptor"),
    }
    match owner.project_descriptor(references[5]).unwrap() {
        ResidentDescriptorView::Pid(descriptor) => {
            assert!(!descriptor.identity.is_internal());
            assert_eq!(
                descriptor.identity.to_erly(),
                erly_symbols::Pid::new(Atom::known("cold-pid-fixture@identity.test"), 17, 19, 31)
            );
        }
        ResidentDescriptorView::Ref(_)
        | ResidentDescriptorView::MagicRef(_)
        | ResidentDescriptorView::Port(_)
        | ResidentDescriptorView::Resource(_)
        | ResidentDescriptorView::NativeRecord(_)
        | ResidentDescriptorView::BinaryLease(_)
        | ResidentDescriptorView::MatchContext(_) => panic!("wrong concrete descriptor"),
    }
    match owner.project_descriptor(references[6]).unwrap() {
        ResidentDescriptorView::NativeRecord(descriptor) => assert_eq!(
            descriptor.children.slots.as_ref(),
            [old, big_int, native_record, legacy_flat_map]
        ),
        ResidentDescriptorView::Ref(_)
        | ResidentDescriptorView::MagicRef(_)
        | ResidentDescriptorView::Port(_)
        | ResidentDescriptorView::Resource(_)
        | ResidentDescriptorView::Pid(_)
        | ResidentDescriptorView::BinaryLease(_)
        | ResidentDescriptorView::MatchContext(_) => panic!("wrong concrete descriptor"),
    }
    match owner.project_descriptor(references[7]).unwrap() {
        ResidentDescriptorView::BinaryLease(descriptor) => {
            assert_eq!(descriptor.owner().accessible_bytes().len(), 1024);
            assert_eq!(descriptor.owner().retained_byte_charge(), 1024);
            assert_eq!(descriptor.generation(), BinaryLeaseGeneration::Young);
        }
        ResidentDescriptorView::Ref(_)
        | ResidentDescriptorView::MagicRef(_)
        | ResidentDescriptorView::Port(_)
        | ResidentDescriptorView::Resource(_)
        | ResidentDescriptorView::Pid(_)
        | ResidentDescriptorView::NativeRecord(_)
        | ResidentDescriptorView::MatchContext(_) => panic!("wrong concrete descriptor"),
    }
    match owner.project_descriptor(references[8]).unwrap() {
        ResidentDescriptorView::MatchContext(descriptor) => {
            assert_eq!(descriptor.source, binary);
            assert_eq!(descriptor.bit_position.get(), 0);
            assert_eq!(descriptor.bit_end, 0);
        }
        ResidentDescriptorView::Ref(_)
        | ResidentDescriptorView::MagicRef(_)
        | ResidentDescriptorView::Port(_)
        | ResidentDescriptorView::Resource(_)
        | ResidentDescriptorView::Pid(_)
        | ResidentDescriptorView::BinaryLease(_)
        | ResidentDescriptorView::NativeRecord(_) => panic!("wrong concrete descriptor"),
    }
    match owner.project_descriptor(references[9]).unwrap() {
        ResidentDescriptorView::NativeRecord(descriptor) => {
            assert_eq!(
                descriptor.children.slots.as_ref(),
                [young, legacy_flat_map, ExecutionWord::nil()]
            );
        }
        ResidentDescriptorView::Ref(_)
        | ResidentDescriptorView::MagicRef(_)
        | ResidentDescriptorView::Port(_)
        | ResidentDescriptorView::Resource(_)
        | ResidentDescriptorView::Pid(_)
        | ResidentDescriptorView::BinaryLease(_)
        | ResidentDescriptorView::MatchContext(_) => panic!("wrong concrete descriptor"),
    }

    assert_eq!(report.roots_rewritten, 16);
    assert_eq!(report.interior_words_rewritten, 27);
    assert_eq!(report.direct_references_rewritten, 18);
    assert_eq!(report.cold_references_validated, 13);
    assert_eq!(report.region_set_allocations_live_before_swap, 2);
    let snapshot = test_lifecycle();
    assert_eq!(snapshot.allocation_attempts, 1);
    assert_eq!(snapshot.allocations, 1);
    assert_eq!(snapshot.deallocations, 1);
    assert_eq!(snapshot.initialized_records_dropped, 10);
    assert_eq!(snapshot.relocation_attempts, 1);
    assert_eq!(snapshot.relocation_commits, 1);
    owner.close();
    let snapshot = test_lifecycle();
    assert_eq!(snapshot.deallocations, 2);
    assert_eq!(snapshot.initialized_records_dropped, 20);
    assert_eq!(snapshot.close_terminalizations, 1);
}

#[test]
fn b5_miri_binary_lease_scan_distinguishes_aliases_from_shared_payload() {
    let domain = Domain::new();
    let fixture = binary_graph_fixture(&domain);
    assert_eq!(Arc::strong_count(&fixture.payload), 3);

    let report = fixture.owner.scan_binary_vheap(&fixture.roots).unwrap();
    assert_eq!(
        report,
        B5BinaryVHeapScan {
            young_words: 128,
            old_words: 128,
            young_leases: 1,
            old_leases: 1,
        }
    );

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
    assert_eq!(
        fixture
            .owner
            .scan_binary_vheap(&[young_binary, young_bit_binary])
            .unwrap(),
        B5BinaryVHeapScan {
            young_words: 128,
            old_words: 0,
            young_leases: 1,
            old_leases: 0,
        },
        "two windows over one qualified lease charge once",
    );

    let inline = fixture
        .owner
        .direct_execution_word_for_test(
            DirectSpace::Young,
            fixture.young_inline_index,
            DirectKind::Boxed,
        )
        .unwrap();
    assert_eq!(
        fixture.owner.scan_binary_vheap(&[inline]).unwrap(),
        B5BinaryVHeapScan::default(),
        "an inline value through 512 bits has no binary lease charge",
    );

    let escaped = fixture
        .owner
        .scan_binary_vheap(&[external_word(1)])
        .expect_err("a support-only BinaryLease is not a BEAM term root");
    assert!(matches!(
        escaped,
        B5RelocationRejection::BinaryLeaseEscaped {
            location: RelocationWordLocation::Root(0)
        }
    ));

    let native_drops = Arc::new(AtomicUsize::new(0));
    let native = native_binary_lease(vec![0x5a; 1_024], Arc::clone(&native_drops));
    let native_descriptor = ResidentBinaryLeaseDescriptor::try_from_storage(
        BinaryLeaseGeneration::Young,
        BinaryStorage::native_resource(native.clone()),
    )
    .ok()
    .expect("an exact native-resource binary lease is admitted");
    assert_eq!(native_descriptor.retained_words(), 128);
    drop(native_descriptor);
    drop(native);
    assert_eq!(native_drops.load(Ordering::SeqCst), 1);
    fixture.owner.close();
    assert_eq!(Arc::strong_count(&fixture.payload), 1);
}

#[test]
fn b5_binary_owner_lease_covers_every_storage_form_and_small_retention_law() {
    let domain = Domain::new();
    let ordinary: Arc<[u8]> = Arc::from(vec![0x11; 65]);
    let native_drops = Arc::new(AtomicUsize::new(0));
    let native = native_binary_lease(vec![0x22; 3], Arc::clone(&native_drops));

    let writable = writable_binary_storage(256, 512);
    let writable_alias = writable.clone();
    let writable_root = writable.refc_info().id;
    assert_eq!(writable.retained_byte_size(), 64);
    let sole_writable = writable_binary_storage(256, 512);
    let sole_writable_root = sole_writable.refc_info().id;
    assert_eq!(sole_writable.retained_byte_size(), 256);

    let repacked_root: Arc<[u8]> = Arc::from(vec![0x33; 1_024]);
    let repacked_root_id = repacked_root.as_ptr() as usize;
    let repacked =
        BinaryOwnerLease::try_from_storage(BinaryStorage::ordinary(Arc::clone(&repacked_root)))
            .ok()
            .unwrap()
            .read()
            .try_repacked_retaining_root(vec![0x44; 65])
            .ok()
            .unwrap();

    let mut young = FreshDirectInput::empty();
    let ordinary_index = append_direct_object(
        &mut young,
        leased_binary_words(
            ObjectKind::Binary,
            0,
            520,
            1,
            DescriptorSlotGeneration::INITIAL,
        ),
    );
    let native_index = append_direct_object(
        &mut young,
        leased_binary_words(
            ObjectKind::Binary,
            0,
            24,
            2,
            DescriptorSlotGeneration::INITIAL,
        ),
    );
    let writable_index = append_direct_object(
        &mut young,
        leased_binary_words(
            ObjectKind::Binary,
            0,
            512,
            3,
            DescriptorSlotGeneration::INITIAL,
        ),
    );
    let sole_writable_index = append_direct_object(
        &mut young,
        leased_binary_words(
            ObjectKind::Binary,
            0,
            512,
            4,
            DescriptorSlotGeneration::INITIAL,
        ),
    );
    let repacked_index = append_direct_object(
        &mut young,
        leased_binary_words(
            ObjectKind::Binary,
            0,
            520,
            5,
            DescriptorSlotGeneration::INITIAL,
        ),
    );
    let source_capacity = young.capacity;
    let owner = RegionSetOwner::build(
        &domain.lease,
        FreshB5Input {
            young,
            old: FreshDirectInput::empty(),
            resident_descriptors: vec![
                Some(binary_lease(
                    BinaryLeaseGeneration::Young,
                    Arc::clone(&ordinary),
                )),
                Some(native_resource_binary_descriptor(
                    BinaryLeaseGeneration::Young,
                    native.clone(),
                )),
                Some(binary_storage_lease(BinaryLeaseGeneration::Young, writable)),
                Some(binary_storage_lease(
                    BinaryLeaseGeneration::Young,
                    sole_writable,
                )),
                Some(ResidentDescriptorInput::BinaryLease(
                    ResidentBinaryLeaseDescriptor::from_validated_owner(
                        BinaryLeaseGeneration::Young,
                        repacked,
                    ),
                )),
            ]
            .into_boxed_slice(),
            descriptor_capacity: 5,
        },
    )
    .expect("all real binary storage forms admit one exact owner lease");
    let roots = [
        ordinary_index,
        native_index,
        writable_index,
        sole_writable_index,
        repacked_index,
    ]
    .map(|index| {
        owner
            .direct_execution_word_for_test(DirectSpace::Young, index, DirectKind::Boxed)
            .unwrap()
    });

    drop(writable_alias);
    assert_eq!(
        owner.scan_binary_vheap(&roots).unwrap(),
        B5BinaryVHeapScan {
            young_words: 152,
            old_words: 0,
            young_leases: 5,
            old_leases: 0,
        },
        "each qualified lease keeps its mint-time retained-byte charge",
    );

    for (slot, expected_bits) in [(1, 520), (2, 24), (3, 512), (4, 512), (5, 520)] {
        let reference = owner
            .descriptor_reference(NonZeroU32::new(slot).unwrap())
            .unwrap();
        let ResidentDescriptorView::BinaryLease(descriptor) =
            owner.project_descriptor(reference).unwrap()
        else {
            panic!("every binary storage form must retain the lease descriptor family");
        };
        assert_eq!(descriptor.owner().accessible_bit_len(), Some(expected_bits));
        assert_eq!(descriptor.generation(), BinaryLeaseGeneration::Young);
        match slot {
            1 => assert!(Arc::ptr_eq(
                descriptor.owner().storage().ordinary_arc().unwrap(),
                &ordinary,
            )),
            2 => assert!(
                descriptor
                    .owner()
                    .storage()
                    .native_resource_lease()
                    .unwrap()
                    .same_binary_lease(&native)
            ),
            3 => {
                assert_eq!(descriptor.owner().storage().refc_info().id, writable_root);
                assert_eq!(descriptor.owner().accessible_bytes(), &[0xa5; 64]);
                assert_eq!(descriptor.owner().retained_byte_charge(), 64);
            }
            4 => {
                assert_eq!(
                    descriptor.owner().storage().refc_info().id,
                    sole_writable_root
                );
                assert_eq!(descriptor.owner().accessible_bytes(), &[0xa5; 64]);
                assert_eq!(descriptor.owner().retained_byte_charge(), 64);
            }
            5 => {
                assert_eq!(descriptor.owner().root_identity(), repacked_root_id);
                assert_eq!(descriptor.owner().accessible_bytes(), &[0x44; 65]);
                assert_eq!(descriptor.owner().retained_byte_charge(), 1_024);
            }
            _ => unreachable!(),
        }
    }

    drop(repacked_root);
    let grown = owner
        .grow_stopped(
            roots.to_vec().into_boxed_slice(),
            B5Growth {
                young_capacity: source_capacity + 3,
                old_capacity: 2,
                cold_capacity: 7,
            },
        )
        .ok()
        .expect("every immutable binary owner relocates together");
    let expected = B5BinaryVHeapScan {
        young_words: 152,
        old_words: 0,
        young_leases: 5,
        old_leases: 0,
    };
    assert_eq!(
        grown.owner.scan_binary_vheap(&grown.roots).unwrap(),
        expected
    );
    let collected = grown
        .owner
        .collect_stopped(grown.roots)
        .ok()
        .expect("every reachable immutable owner survives collection");
    assert_eq!(
        collected.owner.scan_binary_vheap(&collected.roots).unwrap(),
        expected
    );
    for (slot, expected_root, expected_charge) in [
        (3, writable_root, 64),
        (4, sole_writable_root, 64),
        (5, repacked_root_id, 1_024),
    ] {
        let reference = collected
            .owner
            .descriptor_reference(NonZeroU32::new(slot).unwrap())
            .unwrap();
        let ResidentDescriptorView::BinaryLease(descriptor) =
            collected.owner.project_descriptor(reference).unwrap()
        else {
            panic!("relocation must preserve every frozen owner lease");
        };
        assert_eq!(descriptor.owner().root_identity(), expected_root);
        assert_eq!(descriptor.owner().retained_byte_charge(), expected_charge);
    }
    collected.owner.close();
    assert_eq!(native_drops.load(Ordering::SeqCst), 0);
    drop(native);
    assert_eq!(native_drops.load(Ordering::SeqCst), 1);
}

#[test]
fn b5_binary_owner_faults_retire_candidate_edges_and_preserve_sources() {
    let domain = Domain::new();
    for fault in [
        BuildFaultPoint::AfterDescriptorRecord(1),
        BuildFaultPoint::AfterDescriptorSlot(1),
        BuildFaultPoint::BeforePublication,
    ] {
        let writable = writable_binary_storage(256, 520);
        let root_id = writable.refc_info().id;
        let alias = writable.clone();
        reset_test_lifecycle();
        let rejection = RegionSetOwner::build_with_fault(
            &domain.lease,
            FreshB5Input {
                young: FreshDirectInput::empty(),
                old: FreshDirectInput::empty(),
                resident_descriptors: vec![Some(binary_storage_lease(
                    BinaryLeaseGeneration::Young,
                    writable,
                ))]
                .into_boxed_slice(),
                descriptor_capacity: 1,
            },
            fault,
        )
        .err()
        .expect("each build fault retires the transferred candidate owner");
        assert!(matches!(rejection, B5BuildRejection::Injected(observed) if observed == fault));
        assert_eq!(alias.refc_info().id, root_id);
        assert_eq!(&alias.as_slice()[..65], &[0xa5; 65]);
        let snapshot = test_lifecycle();
        assert_eq!(snapshot.allocations, 1);
        assert_eq!(snapshot.deallocations, 1);
        assert_eq!(snapshot.initialized_records_dropped, 1);
        drop(alias);
    }

    let writable = writable_binary_storage(256, 520);
    let root_id = writable.refc_info().id;
    let alias = writable.clone();
    let repacked = BinaryOwnerLease::try_from_storage(writable.clone())
        .ok()
        .unwrap()
        .read()
        .try_repacked_retaining_root(vec![0x61; 65])
        .ok()
        .unwrap();
    let mut young = FreshDirectInput::empty();
    let index = append_direct_object(
        &mut young,
        leased_binary_words(
            ObjectKind::Binary,
            0,
            520,
            1,
            DescriptorSlotGeneration::INITIAL,
        ),
    );
    let owner = RegionSetOwner::build(
        &domain.lease,
        FreshB5Input {
            young,
            old: FreshDirectInput::empty(),
            resident_descriptors: vec![Some(ResidentDescriptorInput::BinaryLease(
                ResidentBinaryLeaseDescriptor::from_validated_owner(
                    BinaryLeaseGeneration::Young,
                    repacked,
                ),
            ))]
            .into_boxed_slice(),
            descriptor_capacity: 2,
        },
    )
    .unwrap();
    let root = owner
        .direct_execution_word_for_test(DirectSpace::Young, index, DirectKind::Boxed)
        .unwrap();
    let roots = vec![root].into_boxed_slice();
    let roots_address = roots.as_ptr().addr();
    let before = owner_projection_state(&owner);
    reset_test_lifecycle();
    let B5RelocationFailure {
        owner,
        roots,
        rejection,
    } = owner
        .grow_stopped_with_fault(
            roots,
            B5Growth {
                young_capacity: 8,
                old_capacity: 0,
                cold_capacity: 2,
            },
            RelocationFaultPoint::AfterDescriptorRecord(1),
        )
        .err()
        .expect("a cloned Repacked owner fault remains pre-swap");
    assert!(matches!(
        rejection,
        B5RelocationRejection::Injected(RelocationFaultPoint::AfterDescriptorRecord(1))
    ));
    assert_eq!(roots.as_ptr().addr(), roots_address);
    assert_eq!(owner_projection_state(&owner), before);
    assert_eq!(alias.refc_info().id, root_id);
    assert_eq!(&alias.as_slice()[..65], &[0xa5; 65]);
    let snapshot = test_lifecycle();
    assert_eq!(snapshot.allocations, 1);
    assert_eq!(snapshot.deallocations, 1);
    assert_eq!(snapshot.initialized_records_dropped, 1);
    assert_eq!(snapshot.relocation_commits, 0);
    owner.close();
    drop(alias);
    drop(writable);
}

#[test]
fn b5_repacked_roots_and_unreachable_writable_retire_exactly() {
    let domain = Domain::new();
    let drops = Arc::new(AtomicUsize::new(0));
    let native = native_binary_lease(vec![0x52; 1_024], Arc::clone(&drops));
    let repacked_native =
        BinaryOwnerLease::try_from_storage(BinaryStorage::native_resource(native.clone()))
            .ok()
            .unwrap()
            .read()
            .try_repacked_retaining_root(vec![0x53; 65])
            .ok()
            .unwrap();

    let writable = writable_binary_storage(256, 512);
    let writable_root = writable.refc_info().id;
    let nested_repacked = BinaryOwnerLease::try_from_storage(writable.clone())
        .ok()
        .unwrap()
        .read()
        .try_repacked_retaining_root(vec![0x54; 65])
        .ok()
        .unwrap()
        .read()
        .try_repacked_retaining_root(vec![0x55; 66])
        .ok()
        .unwrap();
    let owner = RegionSetOwner::build(
        &domain.lease,
        FreshB5Input {
            young: FreshDirectInput::empty(),
            old: FreshDirectInput::empty(),
            resident_descriptors: vec![
                Some(ResidentDescriptorInput::BinaryLease(
                    ResidentBinaryLeaseDescriptor::from_validated_owner(
                        BinaryLeaseGeneration::Young,
                        repacked_native,
                    ),
                )),
                Some(ResidentDescriptorInput::BinaryLease(
                    ResidentBinaryLeaseDescriptor::from_validated_owner(
                        BinaryLeaseGeneration::Young,
                        nested_repacked,
                    ),
                )),
            ]
            .into_boxed_slice(),
            descriptor_capacity: 2,
        },
    )
    .unwrap();

    for (slot, expected_bytes, expected_charge) in
        [(1, &[0x53; 65][..], 1_024), (2, &[0x55; 66][..], 64)]
    {
        let reference = owner
            .descriptor_reference(NonZeroU32::new(slot).unwrap())
            .unwrap();
        let ResidentDescriptorView::BinaryLease(descriptor) =
            owner.project_descriptor(reference).unwrap()
        else {
            panic!("each Repacked root must retain its binary descriptor");
        };
        assert_eq!(descriptor.owner().accessible_bytes(), expected_bytes);
        assert_eq!(descriptor.owner().retained_byte_charge(), expected_charge);
        if slot == 1 {
            assert!(
                descriptor
                    .owner()
                    .native_resource_lease()
                    .unwrap()
                    .same_binary_lease(&native)
            );
        } else {
            assert_eq!(descriptor.owner().root_identity(), writable_root);
        }
    }
    owner.close();
    assert_eq!(drops.load(Ordering::SeqCst), 0);
    drop(native);
    assert_eq!(drops.load(Ordering::SeqCst), 1);
    drop(writable);

    let writable = writable_binary_storage(256, 520);
    let alias = writable.clone();
    assert_eq!(alias.refc_info().refcount, 2);
    let owner = RegionSetOwner::build(
        &domain.lease,
        FreshB5Input {
            young: FreshDirectInput::empty(),
            old: FreshDirectInput::empty(),
            resident_descriptors: vec![Some(binary_storage_lease(
                BinaryLeaseGeneration::Young,
                writable,
            ))]
            .into_boxed_slice(),
            descriptor_capacity: 1,
        },
    )
    .unwrap();
    reset_test_lifecycle();
    let collected = owner
        .collect_stopped(Box::new([]))
        .ok()
        .expect("an unreachable binary owner retires during collection");
    assert_eq!(collected.report.reachable_descriptors, 0);
    assert_eq!(alias.refc_info().refcount, 1);
    assert_eq!(alias.as_slice()[..65], [0xa5; 65]);
    let snapshot = test_lifecycle();
    assert_eq!(snapshot.allocation_attempts, 1);
    assert_eq!(snapshot.allocations, 1);
    assert_eq!(snapshot.deallocations, 1);
    assert_eq!(snapshot.initialized_records_dropped, 1);
    assert_eq!(snapshot.relocation_attempts, 1);
    assert_eq!(snapshot.relocation_commits, 1);
    collected.owner.close();
    drop(alias);
}

#[test]
fn b5_native_binary_selectors_over_one_allocation_charge_separate_leases() {
    let domain = Domain::new();
    let drops = Arc::new(AtomicUsize::new(0));
    let allocation = native_binary_allocation(vec![0x5a; 1_024], Arc::clone(&drops));
    let first = native_binary_lease_from_allocation(allocation.clone());
    let second = native_binary_lease_from_allocation(allocation);
    assert!(!first.same_binary_lease(&second));
    assert!(first.allocation().same_allocation(&second.allocation()));
    assert_eq!(first.allocation_strong_count(), 2);
    assert_eq!(second.allocation_strong_count(), 2);

    let mut young = FreshDirectInput::empty();
    let first_index = append_direct_object(
        &mut young,
        leased_binary_words(
            ObjectKind::Binary,
            0,
            520,
            1,
            DescriptorSlotGeneration::INITIAL,
        ),
    );
    let second_index = append_direct_object(
        &mut young,
        leased_binary_words(
            ObjectKind::BitBinary,
            3,
            513,
            2,
            DescriptorSlotGeneration::INITIAL,
        ),
    );
    let source_capacity = young.capacity;
    let owner = RegionSetOwner::build(
        &domain.lease,
        FreshB5Input {
            young,
            old: FreshDirectInput::empty(),
            resident_descriptors: vec![
                Some(native_resource_binary_descriptor(
                    BinaryLeaseGeneration::Young,
                    first.clone(),
                )),
                Some(native_resource_binary_descriptor(
                    BinaryLeaseGeneration::Young,
                    second.clone(),
                )),
            ]
            .into_boxed_slice(),
            descriptor_capacity: 2,
        },
    )
    .unwrap();
    let roots = [first_index, second_index]
        .map(|index| {
            owner
                .direct_execution_word_for_test(DirectSpace::Young, index, DirectKind::Boxed)
                .unwrap()
        })
        .into_iter()
        .collect::<Vec<_>>()
        .into_boxed_slice();
    let expected = B5BinaryVHeapScan {
        young_words: 256,
        old_words: 0,
        young_leases: 2,
        old_leases: 0,
    };
    assert_eq!(owner.scan_binary_vheap(&roots).unwrap(), expected);

    let success = owner
        .grow_stopped(
            roots,
            B5Growth {
                young_capacity: source_capacity + 3,
                old_capacity: 2,
                cold_capacity: 3,
            },
        )
        .ok()
        .expect("two exact native leases relocate together");
    assert_eq!(
        success.owner.scan_binary_vheap(&success.roots).unwrap(),
        expected
    );
    for (slot, source) in [(1, &first), (2, &second)] {
        let reference = success
            .owner
            .descriptor_reference(NonZeroU32::new(slot).unwrap())
            .unwrap();
        let ResidentDescriptorView::BinaryLease(descriptor) =
            success.owner.project_descriptor(reference).unwrap()
        else {
            panic!("native lease slot must retain its exact descriptor family");
        };
        let relocated = descriptor
            .owner()
            .storage()
            .native_resource_lease()
            .expect("native lease slot must retain its exact source family");
        assert!(relocated.same_binary_lease(source));
        assert!(relocated.allocation().same_allocation(&source.allocation()));
    }
    success.owner.close();
    assert_eq!(drops.load(Ordering::SeqCst), 0);
    drop(first);
    assert_eq!(drops.load(Ordering::SeqCst), 0);
    drop(second);
    assert_eq!(drops.load(Ordering::SeqCst), 1);
}

#[test]
fn b5_borrowed_binary_lease_rejects_active_and_pinned_writer_epochs() {
    let mut descriptor = ResidentBinaryLeaseDescriptor::try_active_writable(1024).unwrap();
    let epoch = descriptor.writable_epoch;
    assert!(descriptor.admits_writer_epoch(epoch));
    descriptor.borrowed_immutable = true;
    assert_eq!(
        ResidentBinaryLeaseRef::Writable(&descriptor).validate_process_ownership(),
        Err(DescriptorPayloadRejection::BorrowedBinaryWriter)
    );
    assert!(!descriptor.admits_writer_epoch(epoch));
    descriptor.pin_after_detach();
    assert!(!descriptor.writable_active);
    assert_eq!(descriptor.writable_epoch, epoch);
    assert_eq!(
        ResidentBinaryLeaseRef::Writable(&descriptor).validate_process_ownership(),
        Err(DescriptorPayloadRejection::BorrowedBinaryWriter)
    );
    assert_eq!(
        descriptor.finalize_fresh_ordinary(),
        Err(BinaryOwnerLeaseRejection::RetainedByteChargeMismatch)
    );
}

#[test]
fn b5_binary_lease_scan_rejects_inexact_generation_totals() {
    for generation in [BinaryLeaseGeneration::Young, BinaryLeaseGeneration::Old] {
        let report = match generation {
            BinaryLeaseGeneration::Young => B5BinaryVHeapScan {
                young_words: 1,
                ..B5BinaryVHeapScan::default()
            },
            BinaryLeaseGeneration::Old => B5BinaryVHeapScan {
                old_words: 1,
                ..B5BinaryVHeapScan::default()
            },
        };
        let before = report;
        let mut descriptors = BuildVec::new_in(capture_allocator());
        descriptors.push(0);
        let mut trace = B5Reachability {
            young_object_starts: BuildVec::new_in(capture_allocator()),
            old_object_starts: BuildVec::new_in(capture_allocator()),
            descriptors,
            minor_cold: None,
            binary_policy_credit: [0; 2],
            binary_policy_charge: [0; 2],
            young_binary_policy_survivors: 0,
            binary_charge_descriptor_start: 0,
            binary_vheap: report,
            young_binary_survivors: B5BinaryVHeapScan::default(),
        };
        assert!(matches!(
            trace.mark_binary_lease(
                ValidatedBinaryLease {
                    root_identity: 0,
                    writable_active: false,
                    borrowed_immutable: false,
                    slot_index: 0,
                    slot_generation: DescriptorSlotGeneration::INITIAL,
                    retained_words: usize::MAX,
                    policy_credited_words: usize::MAX,
                    policy_charge_words: usize::MAX,
                    generation,
                    age: HeapObjectAge::from_binary_generation(generation),
                },
            ),
            Err(B5RelocationRejection::BinaryVHeapAccountingOverflow {
                generation: observed,
            }) if observed == generation,
        ));
        assert_eq!(
            trace.binary_vheap, before,
            "overflow must not publish a partial total"
        );
    }
}

#[test]
fn b5_miri_binary_match_context_only_root_retains_exact_lease() {
    let domain = Domain::new();
    let fixture = binary_graph_fixture(&domain);
    let report = fixture
        .owner
        .scan_binary_vheap(&[external_word(3)])
        .unwrap();
    assert_eq!(
        report,
        B5BinaryVHeapScan {
            young_words: 128,
            old_words: 0,
            young_leases: 1,
            old_leases: 0,
        },
        "the typed cursor source edge keeps its sole lease visible",
    );
    fixture.owner.close();
}

#[test]
fn binary_context_cursor_build_reuses_source_view_without_mutating_aliases() {
    let domain = Domain::new();
    let fixture = binary_graph_fixture_with_cold_capacity(&domain, 4);
    let mut owner = fixture.owner;
    let mut roots = fixture.roots.into_vec();
    let mut context_ordinal = 2;
    for fitting in [false, true] {
        if fitting {
            let descriptor = LiveB5Source::open(&owner).unwrap().descriptor;
            assert!(
                descriptor.cold_len < descriptor.cold_capacity,
                "the replacement reserves an actual cold slot for the fitting control"
            );
        }
        let original = roots[context_ordinal];
        let mut source = owner
            .with_owner_term_ref(original, |term| {
                term.prepare_binary_match_source().unwrap().unwrap()
            })
            .unwrap();
        let old_cursor = source.bit_position;
        assert!(source.skip(32));
        let recipe = PreparedTermBuildPlan::build(1, |builder, local| {
            let context = builder.binary_match_context_from_root(local.get(0).unwrap(), &source)?;
            builder.select_result(context)
        })
        .unwrap();
        assert_eq!(semantic_graph(&recipe).direct_words, 0);
        assert_eq!(semantic_graph(&recipe).cold_descriptors, 1);
        // The retry copy carries the same immutable source expectation.
        let recipe = recipe.try_duplicate_for_recoverable_preparation().unwrap();
        let plan = recipe
            .prepare_same_vm_process_term_build(
                |_| -> Result<AtomIndex, core::convert::Infallible> { unreachable!() },
                TermBuildRootMap::from_complete_inventory_ordinals(
                    roots.len(),
                    Box::new([context_ordinal]),
                )
                .unwrap(),
            )
            .unwrap();
        let before = owner_projection_state(&owner);
        let base = owner.scan_binary_vheap(&roots).unwrap();
        let original_roots = roots.clone();
        let commit = owner
            .install_prepared_term_build(
                &domain.lease,
                roots.into_boxed_slice(),
                RegionSetFragmentInstallVHeapBase {
                    young_binary_words: base.young_words,
                    old_binary_words: base.old_words,
                },
                plan,
            )
            .unwrap();
        roots = commit
            .rewritten_existing_roots
            .as_ref()
            .map_or_else(|| original_roots, |rewritten| rewritten.to_vec());
        // A fitting commit returns no replacement roots. Preserve the
        // original unchanged cohort without synthesizing new coordinates.
        if fitting {
            assert!(commit.rewritten_existing_roots.is_none());
        }
        let after = owner_projection_state(&owner);
        assert_eq!(after.descriptor.young_len, before.descriptor.young_len);
        assert_eq!(after.descriptor.old_len, before.descriptor.old_len);
        if fitting {
            assert_eq!(after.base_address, before.base_address);
            assert_eq!(after.requested_bytes, before.requested_bytes);
        } else {
            assert!(commit.rewritten_existing_roots.is_some());
        }
        let old = if fitting {
            original
        } else {
            roots[context_ordinal]
        };
        let context_index = |word: ExecutionWord| {
            let DecodedExecutionWord::External(reference) = word.decode().unwrap() else {
                panic!("a match cursor remains a typed external descriptor");
            };
            reference.owner_slot() as usize - 1
        };
        let live = LiveB5Source::open_region_set_detach(&owner).unwrap();
        let prior = live.project_match_context(context_index(old)).unwrap();
        let next = live
            .project_match_context(context_index(commit.exported_root))
            .unwrap();
        assert_ne!(old, commit.exported_root);
        assert_eq!(prior.bit_position.get(), old_cursor);
        assert_eq!(next.bit_position.get(), old_cursor + 32);
        assert_eq!(prior.bit_end, next.bit_end);
        assert_eq!(prior.source, next.source);
        assert_eq!(commit.replacement_young_binary_words, base.young_words);
        assert_eq!(commit.replacement_old_binary_words, base.old_words);
        assert_eq!(
            owner
                .scan_binary_vheap(&[old, commit.exported_root])
                .unwrap()
                .young_leases,
            1
        );
        roots.push(commit.exported_root);
        context_ordinal = roots.len() - 1;
    }
    // The replacement and fitting controls consume their actual cold slots.
    // Reserve another slot through the canonical stopped growth
    // before requiring the additional fused cohort to fit without moving.
    let descriptor = LiveB5Source::open(&owner).unwrap().descriptor;
    let grown = owner
        .grow_stopped_inner(
            Some(&domain.lease),
            roots.into_boxed_slice(),
            B5Growth {
                young_capacity: descriptor.young_capacity,
                old_capacity: descriptor.old_capacity,
                cold_capacity: descriptor.cold_capacity + 1,
            },
            RelocationFaultSelector::default(),
        )
        .unwrap_or_else(|failure| panic!("fused cursor fixture growth: {:?}", failure.rejection));
    owner = grown.owner;
    roots = grown.roots.into_vec();
    // The fused source loan preserves original refusal and alias custody.
    let original = roots[context_ordinal];
    let before = owner_projection_state(&owner);
    let usage = owner.scan_binary_vheap(&roots).unwrap();
    let base = RegionSetFragmentInstallVHeapBase {
        young_binary_words: usage.young_words,
        old_binary_words: usage.old_words,
    };
    let refused = owner.try_binary_match_source_tail_build(
        &domain.lease,
        original,
        base,
        true,
        |source, _| {
            assert!(source.unwrap().is_some());
            Err::<PreparedResidentBinaryMatchCompletion, _>(())
        },
    );
    assert!(matches!(refused, Ok(Err(()))));
    assert_eq!(owner_projection_state(&owner), before);
    let attempt = owner.try_binary_match_source_tail_build(
        &domain.lease,
        original,
        base,
        true,
        |source, _| {
            let mut source = source.unwrap().unwrap().into_owned().unwrap();
            assert!(source.skip(32));
            PreparedTermBuildCohortPlan::build(1, |builder, local| {
                let context =
                    builder.binary_match_context_from_root(local.get(0).unwrap(), &source)?;
                builder.select_cohort_results(&[context])
            })
            .map(PreparedResidentBinaryMatchCompletion::Build)
        },
    );
    let commit = match attempt {
        Ok(Ok(Some(ResidentBinaryMatchTailBuild::Build(Ok(commit))))) => commit,
        _ => panic!("the original fitting cursor cohort must append"),
    };
    let after = owner_projection_state(&owner);
    assert_eq!(after.base_address, before.base_address);
    assert!(commit.rewritten_existing_roots.is_none());
    let old_position = owner
        .with_owner_term_ref(original, |term| term.binary_match_position().unwrap())
        .unwrap();
    let new_position = owner
        .with_owner_term_ref(commit.exported_root, |term| {
            term.binary_match_position().unwrap()
        })
        .unwrap();
    assert_eq!(new_position, old_position.map(|position| position + 32));
    owner.close();
}

#[test]
fn binary_match_cursor_windows_commit_or_roll_back_together() {
    let domain = Domain::new();
    for spare_words in [4, 10] {
        let fixture = binary_graph_fixture(&domain);
        let descriptor = LiveB5Source::open(&fixture.owner).unwrap().descriptor;
        let grown = fixture
            .owner
            .grow_stopped_inner(
                Some(&domain.lease),
                fixture.roots,
                B5Growth {
                    young_capacity: descriptor.young_len + spare_words,
                    old_capacity: descriptor.old_len + descriptor.young_len + spare_words,
                    cold_capacity: descriptor.cold_capacity,
                },
                RelocationFaultSelector::default(),
            )
            .unwrap_or_else(|failure| panic!("match fixture growth: {:?}", failure.rejection));
        let mut owner = grown.owner;
        let context = grown.roots[2];
        let before = owner_projection_state(&owner);
        let usage = owner.scan_binary_vheap(&[context]).unwrap();
        let base = RegionSetFragmentInstallVHeapBase {
            young_binary_words: usage.young_words,
            old_binary_words: usage.old_words,
        };
        let mut used_plan = false;
        let result = owner
            .try_binary_match_source_tail_build(
                &domain.lease,
                context,
                base,
                true,
                |source, cursor_windows| {
                    let mut source = source?.unwrap();
                    assert_eq!(source.bit_position(), 17);
                    let values = smallvec::smallvec![
                        source.get_binary(5, true).unwrap(),
                        source.get_binary(617, true).unwrap(),
                        PreparedResidentBinaryMatchValue::Small(
                            source.get_unsigned_small_be(3).unwrap()
                        ),
                    ];
                    if cursor_windows {
                        return Ok(PreparedResidentBinaryMatchCompletion::CursorWindows {
                            position: source.bit_position(),
                            values,
                        });
                    }
                    used_plan = true;
                    let source = source.into_owned().unwrap();
                    PreparedTermBuildCohortPlan::build(1, |builder, roots| {
                        let root = roots.get(0).unwrap();
                        let outputs = [
                            builder.existing(root)?,
                            builder.binary_match_value_from_root(root, &source, &values[0])?,
                            builder.binary_match_value_from_root(root, &source, &values[1])?,
                            builder.binary_match_value_from_root(root, &source, &values[2])?,
                        ];
                        builder.select_cohort_results(&outputs)
                    })
                    .map(PreparedResidentBinaryMatchCompletion::Build)
                },
            )
            .unwrap()
            .unwrap()
            .unwrap();
        match result {
            ResidentBinaryMatchTailBuild::Build(Err(_)) if spare_words == 4 => {
                assert!(used_plan);
                assert_eq!(owner_projection_state(&owner), before);
                owner
                    .with_owner_term_ref(context, |term| {
                        assert_eq!(term.binary_match_position().unwrap(), Some(17));
                    })
                    .unwrap();
            }
            ResidentBinaryMatchTailBuild::Cursor((words, report)) if spare_words == 10 => {
                assert!(!used_plan);
                assert_eq!(report.allocation_words, 2 * ERL_SUB_BITS_WORDS);
                assert_eq!(report.physical_words, 10);
                assert_eq!(report.young_binary_words_added, 0);
                assert_eq!(report.old_binary_words_added, 0);
                assert_eq!(
                    owner.scan_binary_vheap(&[context, words[1]]).unwrap(),
                    usage
                );
                owner
                    .with_owner_term_ref(context, |term| {
                        assert_eq!(term.binary_match_position().unwrap(), Some(642));
                    })
                    .unwrap();
                for (word, len, prefix_width, prefix) in
                    [(words[0], 5, 5, 20), (words[1], 617, 7, 90)]
                {
                    owner
                        .with_owner_term_ref(word, |term| {
                            let mut source = term.prepare_binary_match_source().unwrap().unwrap();
                            assert_eq!(source.bits_remaining(), len);
                            assert_eq!(source.get_unsigned_small_be(prefix_width), Some(prefix));
                        })
                        .unwrap();
                }
                assert_eq!(words[2].decode().unwrap(), DecodedExecutionWord::Small(3));
            }
            _ => panic!("unexpected match settlement with {spare_words} spare words"),
        }
        owner.close();
    }
}

#[test]
fn b5_binary_scanners_reject_stale_windows_and_invalid_cursors() {
    let domain = Domain::new();
    let scan_window = |bit_start, bit_len, generation| {
        let mut young = FreshDirectInput::empty();
        let binary_index = append_direct_object(
            &mut young,
            leased_binary_words(ObjectKind::Binary, bit_start, bit_len, 1, generation),
        );
        let owner = RegionSetOwner::build_without_occupancy_for_test(
            &domain.lease,
            FreshB5Input {
                young,
                old: FreshDirectInput::empty(),
                resident_descriptors: vec![Some(binary_lease(
                    BinaryLeaseGeneration::Young,
                    Arc::from(vec![0x5a; 65]),
                ))]
                .into_boxed_slice(),
                descriptor_capacity: 1,
            },
        )
        .unwrap();
        let root = owner
            .direct_execution_word_for_test(DirectSpace::Young, binary_index, DirectKind::Boxed)
            .unwrap();
        let rejection = owner
            .scan_binary_vheap(&[root])
            .expect_err("the malformed window must be rejected");
        owner.close();
        rejection
    };

    assert!(matches!(
        scan_window(
            0,
            520,
            DescriptorSlotGeneration::INITIAL.successor().unwrap(),
        ),
        B5RelocationRejection::Source(B5ProjectionRejection::DescriptorPayload(
            DescriptorPayloadRejection::BinaryWindow(
                BinaryWindowPayloadRejection::LeaseSlotGeneration
            )
        ))
    ));
    assert!(matches!(
        scan_window(8, 520, DescriptorSlotGeneration::INITIAL),
        B5RelocationRejection::Source(B5ProjectionRejection::DescriptorPayload(
            DescriptorPayloadRejection::BinaryWindow(
                BinaryWindowPayloadRejection::WindowOutsideLease
            )
        ))
    ));
    assert!(matches!(
        scan_window(0, 512, DescriptorSlotGeneration::INITIAL),
        B5RelocationRejection::Source(B5ProjectionRejection::DescriptorPayload(
            DescriptorPayloadRejection::BinaryWindow(
                BinaryWindowPayloadRejection::SmallLeaseMustBeForcedWhole
            )
        ))
    ));

    let mut young = FreshDirectInput::empty();
    let binary_index = append_direct_object(
        &mut young,
        leased_binary_words(
            ObjectKind::Binary,
            0,
            520,
            1,
            DescriptorSlotGeneration::INITIAL,
        ),
    );
    let mut owner = RegionSetOwner::build(
        &domain.lease,
        FreshB5Input {
            young,
            old: FreshDirectInput::empty(),
            resident_descriptors: vec![
                Some(binary_lease(
                    BinaryLeaseGeneration::Young,
                    Arc::from(vec![0x5a; 65]),
                )),
                Some(ResidentDescriptorInput::MatchContext(
                    ResidentMatchContextDescriptor::new(nil_word(), 0, 521).unwrap(),
                )),
            ]
            .into_boxed_slice(),
            descriptor_capacity: 2,
        },
    )
    .unwrap();
    let binary = owner
        .direct_execution_word_for_test(DirectSpace::Young, binary_index, DirectKind::Boxed)
        .unwrap();
    owner
        .overwrite_descriptor_child_for_test(NonZeroU32::new(2).unwrap(), 0, binary)
        .unwrap();
    assert!(matches!(
        owner.scan_binary_vheap(&[external_word(2)]),
        Err(B5RelocationRejection::Source(
            B5ProjectionRejection::DescriptorPayload(DescriptorPayloadRejection::MatchContext(
                MatchContextPayloadRejection::EndOutsideSource
            ))
        ))
    ));
    owner.close();
}

#[test]
fn b5_binary_threshold_keeps_inline_values_and_exact_forced_owners_distinct() {
    let domain = Domain::new();
    let ordinary: Arc<[u8]> = Arc::from(vec![0x5a; 64]);
    let ordinary_id = ordinary.as_ptr() as usize;
    let failure = ResidentBinaryLeaseDescriptor::try_from_storage(
        BinaryLeaseGeneration::Young,
        BinaryStorage::ordinary(ordinary),
    )
    .err()
    .expect("a right-sized small ordinary owner must stay inline");
    assert_eq!(
        failure.rejection,
        BinaryOwnerLeaseRejection::UnforcedInlineSizedOwner
    );
    assert_eq!(failure.storage.refc_info().id, ordinary_id);

    for bit_len in [0_u64, 1, 511, 512, 513] {
        let kind = if bit_len.is_multiple_of(8) {
            ObjectKind::Binary
        } else {
            ObjectKind::BitBinary
        };

        if bit_len <= BINARY_INLINE_BITS_LIMIT {
            let inline_words = vec![0; bit_len.div_ceil(64) as usize];
            let mut inline = FreshDirectInput::empty();
            let inline_index = append_direct_object(
                &mut inline,
                inline_binary_words(kind, bit_len, &inline_words),
            );
            let inline_owner = RegionSetOwner::build(
                &domain.lease,
                FreshB5Input {
                    young: inline,
                    old: FreshDirectInput::empty(),
                    resident_descriptors: Box::new([]),
                    descriptor_capacity: 0,
                },
            )
            .expect("an ordinary value through the threshold stays inline");
            let inline_root = inline_owner
                .direct_execution_word_for_test(DirectSpace::Young, inline_index, DirectKind::Boxed)
                .unwrap();
            assert_eq!(
                inline_owner.scan_binary_vheap(&[inline_root]).unwrap(),
                B5BinaryVHeapScan::default(),
            );
            inline_owner.close();
        }

        let capacity = bit_len.div_ceil(8) as usize;
        let writable = writable_binary_storage(capacity, bit_len);
        let retained_words = writable.retained_byte_size() / BEAM_WORD_BYTES;
        let mut leased = FreshDirectInput::empty();
        let leased_index = append_direct_object(
            &mut leased,
            leased_binary_words(kind, 0, bit_len, 1, DescriptorSlotGeneration::INITIAL),
        );
        let leased_owner = RegionSetOwner::build(
            &domain.lease,
            FreshB5Input {
                young: leased,
                old: FreshDirectInput::empty(),
                resident_descriptors: vec![Some(binary_storage_lease(
                    BinaryLeaseGeneration::Young,
                    writable,
                ))]
                .into_boxed_slice(),
                descriptor_capacity: 1,
            },
        )
        .expect("a forced retained owner may keep its exact small whole value");
        let leased_root = leased_owner
            .direct_execution_word_for_test(DirectSpace::Young, leased_index, DirectKind::Boxed)
            .unwrap();
        assert_eq!(
            leased_owner.scan_binary_vheap(&[leased_root]).unwrap(),
            B5BinaryVHeapScan {
                young_words: retained_words,
                old_words: 0,
                young_leases: 1,
                old_leases: 0,
            },
        );
        let reference = leased_owner
            .descriptor_reference(NonZeroU32::new(1).unwrap())
            .unwrap();
        let ResidentDescriptorView::BinaryLease(descriptor) =
            leased_owner.project_descriptor(reference).unwrap()
        else {
            panic!("the forced whole value must keep its binary owner");
        };
        assert_eq!(descriptor.owner().accessible_bit_len(), Some(bit_len));
        assert_eq!(
            descriptor.owner().accessible_bytes().len(),
            bit_len.div_ceil(8) as usize
        );
        leased_owner.close();
    }

    for (storage, expected_charge) in [
        (BinaryStorage::writable(256), 256),
        (writable_binary_storage(256, 0), 0),
    ] {
        let mut young = FreshDirectInput::empty();
        let index = append_direct_object(
            &mut young,
            leased_binary_words(
                ObjectKind::Binary,
                0,
                0,
                1,
                DescriptorSlotGeneration::INITIAL,
            ),
        );
        let owner = RegionSetOwner::build(
            &domain.lease,
            FreshB5Input {
                young,
                old: FreshDirectInput::empty(),
                resident_descriptors: vec![Some(binary_storage_lease(
                    BinaryLeaseGeneration::Young,
                    storage,
                ))]
                .into_boxed_slice(),
                descriptor_capacity: 1,
            },
        )
        .expect("each exact empty writable state admits its whole value");
        let root = owner
            .direct_execution_word_for_test(DirectSpace::Young, index, DirectKind::Boxed)
            .unwrap();
        assert_eq!(
            owner.scan_binary_vheap(&[root]).unwrap(),
            B5BinaryVHeapScan {
                young_words: expected_charge / BEAM_WORD_BYTES,
                old_words: 0,
                young_leases: 1,
                old_leases: 0,
            }
        );
        let grown = owner
            .grow_stopped(
                vec![root].into_boxed_slice(),
                B5Growth {
                    young_capacity: 8,
                    old_capacity: 0,
                    cold_capacity: 2,
                },
            )
            .ok()
            .expect("each empty writable state grows with its captured charge");
        let collected = grown
            .owner
            .collect_stopped(grown.roots)
            .ok()
            .expect("each empty writable state survives collection");
        let reference = collected
            .owner
            .descriptor_reference(NonZeroU32::new(1).unwrap())
            .unwrap();
        let ResidentDescriptorView::BinaryLease(descriptor) =
            collected.owner.project_descriptor(reference).unwrap()
        else {
            panic!("the empty owner must retain its descriptor family");
        };
        assert!(descriptor.owner().accessible_bytes().is_empty());
        assert_eq!(descriptor.owner().accessible_bit_len(), Some(0));
        assert_eq!(descriptor.owner().retained_byte_charge(), expected_charge);
        collected.owner.close();
    }

    let drops = Arc::new(AtomicUsize::new(0));
    let native = native_binary_lease(vec![0x5a; 65], Arc::clone(&drops));
    let mut young = FreshDirectInput::empty();
    let derived_index = append_direct_object(
        &mut young,
        leased_binary_words(
            ObjectKind::Binary,
            8,
            512,
            1,
            DescriptorSlotGeneration::INITIAL,
        ),
    );
    let owner = RegionSetOwner::build_without_occupancy_for_test(
        &domain.lease,
        FreshB5Input {
            young,
            old: FreshDirectInput::empty(),
            resident_descriptors: vec![Some(native_resource_binary_descriptor(
                BinaryLeaseGeneration::Young,
                native.clone(),
            ))]
            .into_boxed_slice(),
            descriptor_capacity: 1,
        },
    )
    .unwrap();
    let derived = owner
        .direct_execution_word_for_test(DirectSpace::Young, derived_index, DirectKind::Boxed)
        .unwrap();
    assert!(matches!(
        owner.scan_binary_vheap(&[derived]),
        Err(B5RelocationRejection::Source(
            B5ProjectionRejection::DescriptorPayload(DescriptorPayloadRejection::BinaryWindow(
                BinaryWindowPayloadRejection::SmallLeaseMustBeForcedWhole
            ))
        ))
    ));
    owner.close();

    for (bit_start, bit_len) in [(1_u64, 23_u64), (0, 16)] {
        let native = native_binary_lease(vec![0x5a; 3], Arc::clone(&drops));
        let mut young = FreshDirectInput::empty();
        let index = append_direct_object(
            &mut young,
            leased_binary_words(
                if bit_len.is_multiple_of(8) {
                    ObjectKind::Binary
                } else {
                    ObjectKind::BitBinary
                },
                bit_start,
                bit_len,
                1,
                DescriptorSlotGeneration::INITIAL,
            ),
        );
        let owner = RegionSetOwner::build_without_occupancy_for_test(
            &domain.lease,
            FreshB5Input {
                young,
                old: FreshDirectInput::empty(),
                resident_descriptors: vec![Some(native_resource_binary_descriptor(
                    BinaryLeaseGeneration::Young,
                    native,
                ))]
                .into_boxed_slice(),
                descriptor_capacity: 1,
            },
        )
        .unwrap();
        let root = owner
            .direct_execution_word_for_test(DirectSpace::Young, index, DirectKind::Boxed)
            .unwrap();
        let rejection = owner
            .scan_binary_vheap(&[root])
            .expect_err("a small derived native window must stay inline");
        assert!(matches!(
            rejection,
            B5RelocationRejection::Source(B5ProjectionRejection::DescriptorPayload(
                DescriptorPayloadRejection::BinaryWindow(
                    BinaryWindowPayloadRejection::SmallLeaseMustBeForcedWhole
                )
            ))
        ));
        owner.close();
    }
    drop(native);
    assert_eq!(drops.load(Ordering::SeqCst), 3);
}

#[test]
fn b5_miri_binary_relocation_and_fault_rollback_preserve_lease_authority() {
    let domain = Domain::new();
    let fixture = binary_graph_fixture(&domain);
    let before = owner_projection_state(&fixture.owner);
    let original_roots = fixture.roots.clone();
    let original_roots_address = fixture.roots.as_ptr().addr();
    assert_eq!(Arc::strong_count(&fixture.payload), 3);
    reset_test_lifecycle();

    let B5RelocationFailure {
        owner,
        roots,
        rejection,
    } = fixture
        .owner
        .grow_stopped_with_fault(
            fixture.roots,
            B5Growth {
                young_capacity: 27,
                old_capacity: before.descriptor.old_capacity + 12,
                cold_capacity: 9,
            },
            RelocationFaultPoint::AfterDescriptorPayloadClone(1),
        )
        .err()
        .expect("a cloned candidate lease remains pre-swap fallible");
    assert!(matches!(
        rejection,
        B5RelocationRejection::Injected(RelocationFaultPoint::AfterDescriptorPayloadClone(1))
    ));
    assert_eq!(roots, original_roots);
    assert_eq!(roots.as_ptr().addr(), original_roots_address);
    assert_eq!(owner_projection_state(&owner), before);
    assert_eq!(Arc::strong_count(&fixture.payload), 3);
    let fault_snapshot = test_lifecycle();
    assert_eq!(fault_snapshot.allocations, 1);
    assert_eq!(fault_snapshot.deallocations, 1);
    assert_eq!(fault_snapshot.initialized_records_dropped, 0);
    assert_eq!(fault_snapshot.relocation_commits, 0);

    let source_lease = owner
        .descriptor_reference(NonZeroU32::new(1).unwrap())
        .unwrap();
    reset_test_lifecycle();
    let success = owner
        .grow_stopped(
            roots,
            B5Growth {
                young_capacity: 27,
                old_capacity: before.descriptor.old_capacity + 12,
                cold_capacity: 9,
            },
        )
        .unwrap_or_else(|_| panic!("the validated binary graph commits atomically"));
    assert_eq!(Arc::strong_count(&fixture.payload), 3);
    assert_ne!(success.roots.as_ptr().addr(), original_roots_address);
    assert_eq!(
        success
            .owner
            .scan_binary_vheap(&success.roots)
            .unwrap()
            .young_words,
        128
    );
    assert_eq!(
        success
            .owner
            .scan_binary_vheap(&success.roots)
            .unwrap()
            .old_words,
        128
    );
    assert!(matches!(
        success.owner.project_descriptor(source_lease),
        Err(B5ProjectionRejection::ScopeEpochMismatch { .. })
    ));
    let relocated_lease = success
        .owner
        .descriptor_reference(source_lease.one_based_slot)
        .unwrap();
    match success.owner.project_descriptor(relocated_lease).unwrap() {
        ResidentDescriptorView::BinaryLease(descriptor) => {
            let bytes = descriptor
                .owner()
                .storage()
                .ordinary_arc()
                .expect("ordinary fixture must retain ordinary binary storage");
            assert!(Arc::ptr_eq(bytes, &fixture.payload));
            assert_eq!(descriptor.generation(), BinaryLeaseGeneration::Young);
        }
        _ => panic!("qualified source lease must keep its typed slot identity"),
    }
    let success_snapshot = test_lifecycle();
    assert_eq!(success_snapshot.allocations, 1);
    assert_eq!(success_snapshot.deallocations, 1);
    assert_eq!(success_snapshot.initialized_records_dropped, 4);
    assert_eq!(success_snapshot.relocation_commits, 1);
    success.owner.close();
    assert_eq!(Arc::strong_count(&fixture.payload), 1);
}

#[test]
fn b5_miri_native_resource_binary_rollback_commit_and_drop_are_exact() {
    let domain = Domain::new();
    for fault in [
        RelocationFaultPoint::AfterDescriptorPayloadClone(1),
        RelocationFaultPoint::AfterDescriptorRecord(1),
        RelocationFaultPoint::BeforeSwap,
    ] {
        let fixture = native_binary_graph_fixture(&domain);
        let before = owner_projection_state(&fixture.owner);
        let original_roots = fixture.roots.clone();
        let original_roots_address = fixture.roots.as_ptr().addr();
        let source_strong_count = fixture.lease.strong_count();
        assert_eq!(source_strong_count, 2);
        reset_test_lifecycle();

        let B5RelocationFailure {
            owner,
            roots,
            rejection,
        } = fixture
            .owner
            .grow_stopped_with_fault(
                fixture.roots,
                B5Growth {
                    young_capacity: 18,
                    old_capacity: 2,
                    cold_capacity: 5,
                },
                fault,
            )
            .err()
            .expect("every native lease fault remains pre-swap");
        assert!(matches!(
            rejection,
            B5RelocationRejection::Injected(observed) if observed == fault
        ));
        assert_eq!(roots, original_roots);
        assert_eq!(roots.as_ptr().addr(), original_roots_address);
        assert_eq!(owner_projection_state(&owner), before);
        assert_eq!(fixture.lease.strong_count(), source_strong_count);
        assert_eq!(fixture.allocation_drops.load(Ordering::SeqCst), 0);
        let snapshot = test_lifecycle();
        assert_eq!(snapshot.allocations, 1);
        assert_eq!(snapshot.deallocations, 1);
        assert_eq!(snapshot.relocation_commits, 0);

        owner.close();
        assert_eq!(fixture.lease.strong_count(), 1);
        drop(fixture.lease);
        assert_eq!(fixture.allocation_drops.load(Ordering::SeqCst), 1);
    }

    let fixture = native_binary_graph_fixture(&domain);
    let original_roots_address = fixture.roots.as_ptr().addr();
    let source_reference = fixture
        .owner
        .descriptor_reference(NonZeroU32::new(1).unwrap())
        .unwrap();
    reset_test_lifecycle();
    let success = fixture
        .owner
        .grow_stopped(
            fixture.roots,
            B5Growth {
                young_capacity: 18,
                old_capacity: 2,
                cold_capacity: 5,
            },
        )
        .ok()
        .expect("the exact native binary graph commits atomically");
    assert_ne!(success.roots.as_ptr().addr(), original_roots_address);
    assert_eq!(
        success.owner.scan_binary_vheap(&success.roots).unwrap(),
        B5BinaryVHeapScan {
            young_words: 128,
            old_words: 0,
            young_leases: 1,
            old_leases: 0,
        }
    );
    assert!(matches!(
        success.owner.project_descriptor(source_reference),
        Err(B5ProjectionRejection::ScopeEpochMismatch { .. })
    ));
    let relocated_reference = success
        .owner
        .descriptor_reference(source_reference.one_based_slot)
        .unwrap();
    match success
        .owner
        .project_descriptor(relocated_reference)
        .unwrap()
    {
        ResidentDescriptorView::BinaryLease(descriptor) => {
            let relocated = descriptor
                .owner()
                .storage()
                .native_resource_lease()
                .expect("native fixture must retain native-resource storage");
            assert!(relocated.same_binary_lease(&fixture.lease));
            assert!(
                relocated
                    .allocation()
                    .same_allocation(&fixture.lease.allocation())
            );
            assert_eq!(descriptor.generation(), BinaryLeaseGeneration::Young);
        }
        _ => panic!("qualified native lease must keep its typed slot identity"),
    }
    let snapshot = test_lifecycle();
    assert_eq!(snapshot.allocations, 1);
    assert_eq!(snapshot.deallocations, 1);
    assert_eq!(snapshot.initialized_records_dropped, 2);
    assert_eq!(snapshot.relocation_commits, 1);
    assert_eq!(fixture.allocation_drops.load(Ordering::SeqCst), 0);
    success.owner.close();
    assert_eq!(fixture.lease.strong_count(), 1);
    drop(fixture.lease);
    assert_eq!(fixture.allocation_drops.load(Ordering::SeqCst), 1);
}

#[test]
fn b5_growth_advances_publication_revision_and_rejects_stale_descriptor_references() {
    let domain = Domain::new();
    let (owner, roots) = relocation_fixture(&domain);
    let reference = owner
        .descriptor_reference(NonZeroU32::new(1).unwrap())
        .unwrap();
    let stale_reference = reference;
    let success = owner
        .grow_stopped(roots, RELOCATION_GROWTH)
        .ok()
        .expect("the admitted graph grows successfully");
    let owner = success.owner;
    assert!(matches!(
        owner.project_descriptor(reference),
        Err(B5ProjectionRejection::ScopeEpochMismatch { .. })
    ));

    let reference = owner
        .descriptor_reference(NonZeroU32::new(1).unwrap())
        .unwrap();
    assert!(matches!(
        owner.project_descriptor(reference).unwrap(),
        ResidentDescriptorView::NativeRecord(_)
    ));

    let foreign_owner = RegionSetOwner::build(&domain.lease, inhabited_input()).unwrap();
    let foreign_reference = foreign_owner
        .descriptor_reference(NonZeroU32::new(1).unwrap())
        .unwrap();
    let stale_owner = DescriptorReference {
        owner_generation: foreign_reference.owner_generation,
        ..reference
    };
    assert!(matches!(
        owner.project_descriptor(stale_owner),
        Err(B5ProjectionRejection::OwnerGenerationMismatch { .. })
    ));

    let stale_scope = DescriptorReference {
        scope_epoch: stale_reference.scope_epoch,
        ..reference
    };
    assert!(matches!(
        owner.project_descriptor(stale_scope),
        Err(B5ProjectionRejection::ScopeEpochMismatch { .. })
    ));

    let stale_slot = DescriptorReference {
        generation: reference.generation.successor().unwrap(),
        ..reference
    };
    assert!(matches!(
        owner.project_descriptor(stale_slot),
        Err(B5ProjectionRejection::SlotGenerationMismatch { .. })
    ));
    foreign_owner.close();
    owner.close();
}

#[test]
fn b5_empty_first_growth_preserves_zero_live_lengths_and_canonical_spare_capacity() {
    let domain = Domain::new();
    let owner = RegionSetOwner::build(&domain.lease, FreshB5Input::empty()).unwrap();
    let identity = owner.root_scan_identity(&domain.lease).unwrap();
    let owner_generation = owner.owner_identity().unwrap().0;
    let roots = vec![nil_word(), ExecutionWord::small(8).unwrap()].into_boxed_slice();
    let first_growth = B5Growth {
        young_capacity: 3,
        old_capacity: 2,
        cold_capacity: 1,
    };
    let first = owner
        .grow_stopped(roots, first_growth)
        .ok()
        .expect("header-only storage grows successfully");
    assert_eq!(first.owner.owner_identity().unwrap().0, owner_generation);
    let first_identity = first.owner.root_scan_identity(&domain.lease).unwrap();
    assert!(!identity.same_publication(&first_identity));
    assert_eq!(
        first.roots.as_ref(),
        [nil_word(), ExecutionWord::small(8).unwrap()]
    );
    assert_eq!(first.report.previous, CanonicalDescriptor::default());
    assert_eq!(
        first.report.replacement,
        CanonicalDescriptor {
            young_len: 0,
            young_fragment_words: 0,
            young_survivor_words: 0,
            young_capacity: 3,
            old_len: 0,
            old_capacity: 4,
            cold_len: 0,
            cold_capacity: 1,
        }
    );

    let second_growth = B5Growth {
        young_capacity: 6,
        old_capacity: 5,
        cold_capacity: 4,
    };
    let second = first
        .owner
        .grow_stopped(first.roots, second_growth)
        .ok()
        .expect("empty live prefixes grow again successfully");
    let second_identity = second.owner.root_scan_identity(&domain.lease).unwrap();
    assert!(!first_identity.same_publication(&second_identity));
    let source = LiveB5Source::open(&second.owner).unwrap();
    assert_eq!(source.descriptor.young_len, 0);
    assert_eq!(source.descriptor.old_len, 0);
    assert_eq!(source.descriptor.cold_len, 0);
    assert_eq!(source.descriptor.young_capacity, 6);
    assert_eq!(
        source.descriptor.old_capacity, 10,
        "the requested Old reserve doubles when it cannot hold the selected Young tail"
    );
    assert_eq!(source.descriptor.cold_capacity, 4);
    for index in 0..source.descriptor.young_capacity {
        assert_eq!(
            source.start(DirectSpace::Young, index).unwrap(),
            DirectStartShape::Vacant
        );
        assert!(matches!(
            source
                .word(DirectSpace::Young, index)
                .unwrap()
                .decode_control(),
            Ok(ObjectStorageControl::Uninitialized)
        ));
    }
    for index in 0..source.descriptor.old_capacity {
        assert_eq!(
            source.start(DirectSpace::Old, index).unwrap(),
            DirectStartShape::Vacant
        );
        assert!(matches!(
            source
                .word(DirectSpace::Old, index)
                .unwrap()
                .decode_control(),
            Ok(ObjectStorageControl::Uninitialized)
        ));
    }
    second.owner.close();
}

#[test]
fn b5_growth_rejects_shrink_noop_and_capacity_overflow_without_mutating_source() {
    let domain = Domain::new();
    let cases = [
        (
            B5Growth {
                young_capacity: 5,
                old_capacity: 7,
                cold_capacity: 5,
            },
            "young shrink",
        ),
        (
            B5Growth {
                young_capacity: 9,
                old_capacity: 3,
                cold_capacity: 5,
            },
            "old shrink",
        ),
        (
            B5Growth {
                young_capacity: 9,
                old_capacity: 7,
                cold_capacity: 2,
            },
            "cold shrink",
        ),
        (
            B5Growth {
                young_capacity: 6,
                old_capacity: 6,
                cold_capacity: 3,
            },
            "noop",
        ),
        (
            B5Growth {
                young_capacity: usize::MAX,
                old_capacity: 6,
                cold_capacity: 3,
            },
            "overflow",
        ),
    ];
    for (growth, expected) in cases {
        let (owner, roots) = relocation_fixture(&domain);
        let before = owner_projection_state(&owner);
        let original_roots_address = roots.as_ptr().addr();
        let original_roots = roots.clone();
        reset_test_lifecycle();
        let failure = owner
            .grow_stopped(roots, growth)
            .err()
            .expect("invalid growth cannot publish");
        match (expected, &failure.rejection) {
            (
                "young shrink",
                B5RelocationRejection::CapacityShrink {
                    section: RelocationSection::Young,
                    current: 6,
                    requested: 5,
                },
            )
            | (
                "old shrink",
                B5RelocationRejection::CapacityShrink {
                    section: RelocationSection::Old,
                    current: 6,
                    requested: 3,
                },
            )
            | (
                "cold shrink",
                B5RelocationRejection::CapacityShrink {
                    section: RelocationSection::Cold,
                    current: 3,
                    requested: 2,
                },
            )
            | ("noop", B5RelocationRejection::NoCapacityGrowth)
            | (
                "overflow",
                B5RelocationRejection::Build(B5BuildRejection::InvalidAllocationLayout),
            ) => {}
            _ => panic!("unexpected {expected} growth rejection"),
        }
        assert_eq!(failure.roots, original_roots);
        assert_eq!(failure.roots.as_ptr().addr(), original_roots_address);
        assert_eq!(owner_projection_state(&failure.owner), before);
        let snapshot = test_lifecycle();
        assert_eq!(snapshot.allocation_attempts, 0);
        assert_eq!(snapshot.allocations, 0);
        assert_eq!(snapshot.deallocations, 0);
        assert_eq!(snapshot.relocation_attempts, 1);
        assert_eq!(snapshot.relocation_commits, 0);
        failure.owner.close();
    }
}

#[test]
fn b5_growth_rejects_unqualified_roots_children_tails_and_unscanned_families() {
    let domain = Domain::new();
    let mut foreign_word = 0_u64;
    assert_relocated_root_rejection(
        &domain,
        |_| ExecutionWord::direct(NonNull::from(&mut foreign_word), DirectKind::Boxed).unwrap(),
        |rejection| {
            matches!(
                rejection,
                B5RelocationRejection::DirectOutsideOwner {
                    location: RelocationWordLocation::Root(0)
                }
            )
        },
    );
    assert_relocated_root_rejection(
        &domain,
        |owner| {
            owner
                .direct_address_word_for_test(DirectSpace::Young, 1, DirectKind::Boxed)
                .unwrap()
        },
        |rejection| {
            matches!(
                rejection,
                B5RelocationRejection::DirectNotExactStart {
                    location: RelocationWordLocation::Root(0)
                }
            )
        },
    );
    assert_relocated_root_rejection(
        &domain,
        |owner| {
            owner
                .direct_address_word_for_test(DirectSpace::Young, 0, DirectKind::Cons)
                .unwrap()
        },
        |rejection| {
            matches!(
                rejection,
                B5RelocationRejection::DirectShapeMismatch {
                    location: RelocationWordLocation::Root(0)
                }
            )
        },
    );
    assert_relocated_root_rejection(
        &domain,
        |_| ExecutionWord::external(ExternalKind::Boxed, 3, 0).unwrap(),
        |rejection| {
            matches!(
                rejection,
                B5RelocationRejection::ExternalSlotOutOfBounds {
                    location: RelocationWordLocation::Root(0)
                }
            )
        },
    );
    assert_relocated_root_rejection(
        &domain,
        |_| ExecutionWord::external(ExternalKind::Boxed, 1, 1).unwrap(),
        |rejection| {
            matches!(
                rejection,
                B5RelocationRejection::ExternalOffsetNotRoot {
                    location: RelocationWordLocation::Root(0),
                    offset: 1
                }
            )
        },
    );
    assert_relocated_root_rejection(
        &domain,
        |_| ExecutionWord::external(ExternalKind::Cons, 1, 0).unwrap(),
        |rejection| {
            matches!(
                rejection,
                B5RelocationRejection::ExternalShapeMismatch {
                    location: RelocationWordLocation::Root(0)
                }
            )
        },
    );

    let (mut child_owner, child_roots) = relocation_fixture(&domain);
    child_owner
        .overwrite_descriptor_child_for_test(
            NonZeroU32::new(1).unwrap(),
            0,
            ExecutionWord::external(ExternalKind::Boxed, 1, 1).unwrap(),
        )
        .unwrap();
    let child_before = owner_projection_state(&child_owner);
    let child_failure = child_owner
        .grow_stopped(child_roots, RELOCATION_GROWTH)
        .err()
        .expect("an unqualified descriptor child cannot publish");
    assert!(matches!(
        child_failure.rejection,
        B5RelocationRejection::ExternalOffsetNotRoot {
            location: RelocationWordLocation::DescriptorChild {
                one_based_slot,
                index: 0
            },
            offset: 1,
        } if one_based_slot == NonZeroU32::new(1).unwrap()
    ));
    assert_eq!(owner_projection_state(&child_failure.owner), child_before);
    child_failure.owner.close();

    let (mut tail_owner, tail_roots) = relocation_fixture(&domain);
    tail_owner
        .overwrite_direct_tail_for_test(
            DirectSpace::Young,
            4,
            ObjectStorageWord::execution(nil_word()),
        )
        .unwrap();
    let tail_before = owner_projection_state(&tail_owner);
    let tail_failure = tail_owner
        .grow_stopped(tail_roots, RELOCATION_GROWTH)
        .err()
        .expect("a noncanonical reserved tail cannot publish");
    assert!(matches!(
        tail_failure.rejection,
        B5RelocationRejection::NoncanonicalDirectTail {
            space: DirectSpace::Young,
            index: 4,
        }
    ));
    assert_eq!(owner_projection_state(&tail_failure.owner), tail_before);
    tail_failure.owner.close();

    let unsupported_input = FreshB5Input {
        young: FreshDirectInput {
            words: vec![
                ObjectStorageWord::header(ObjectKind::Float, 1).unwrap(),
                ObjectStorageWord::from_raw(f64::INFINITY.to_bits()),
            ]
            .into_boxed_slice(),
            starts: vec![DirectStartShape::Boxed, DirectStartShape::Interior].into_boxed_slice(),
            capacity: 3,
        },
        old: FreshDirectInput::empty(),
        resident_descriptors: Box::new([]),
        descriptor_capacity: 0,
    };
    assert!(matches!(
        RegionSetOwner::build(&domain.lease, unsupported_input),
        Err(B5BuildRejection::InvalidAllocationLayout)
    ));
    let (mut unsupported_owner, _) = direct_float_owner(&domain, &[1.5]);
    unsupported_owner.core.as_mut().unwrap().young.words[1] =
        ObjectStorageWord::from_raw(f64::INFINITY.to_bits());
    let unsupported_before = owner_projection_state(&unsupported_owner);
    let unsupported_failure = unsupported_owner
        .grow_stopped(
            Box::new([]),
            B5Growth {
                young_capacity: 4,
                old_capacity: 0,
                cold_capacity: 0,
            },
        )
        .err()
        .expect("a nonfinite direct float cannot relocate");
    assert!(matches!(
        unsupported_failure.rejection,
        B5RelocationRejection::InvalidDirectFloat {
            space: DirectSpace::Young,
            index: 0,
        }
    ));
    assert_eq!(
        owner_projection_state(&unsupported_failure.owner),
        unsupported_before
    );
    unsupported_failure.owner.close();
}

#[test]
fn b5_direct_scanner_rejects_descriptor_only_families_typed() {
    let domain = Domain::new();
    let input_for = |kind| FreshB5Input {
        young: FreshDirectInput {
            words: vec![
                ObjectStorageWord::header(kind, 1).unwrap(),
                ObjectStorageWord::execution(nil_word()),
            ]
            .into_boxed_slice(),
            starts: vec![DirectStartShape::Boxed, DirectStartShape::Interior].into_boxed_slice(),
            capacity: 2,
        },
        old: FreshDirectInput::empty(),
        resident_descriptors: Box::new([]),
        descriptor_capacity: 0,
    };
    let growth = B5Growth {
        young_capacity: 3,
        old_capacity: 0,
        cold_capacity: 0,
    };

    // FlatMap and HamtMap each have selected direct allocations. This list
    // covers only families whose direct form must remain a typed cold record.
    for (kind, family, descriptor) in [
        (
            ObjectKind::MagicRef,
            TermFamily::MagicRef,
            DescriptorRecordKind::ResidentMagicRef,
        ),
        (
            ObjectKind::Fun,
            TermFamily::Fun,
            DescriptorRecordKind::ResidentFun,
        ),
        (
            ObjectKind::Port,
            TermFamily::Port,
            DescriptorRecordKind::ResidentPort,
        ),
        (
            ObjectKind::Resource,
            TermFamily::Resource,
            DescriptorRecordKind::ResidentResource,
        ),
        (
            ObjectKind::Pid,
            TermFamily::Pid,
            DescriptorRecordKind::ResidentPid,
        ),
        (
            ObjectKind::MatchContext,
            TermFamily::MatchContext,
            DescriptorRecordKind::ResidentMatchContext,
        ),
        (
            ObjectKind::NativeRecord,
            TermFamily::NativeRecord,
            DescriptorRecordKind::ResidentNativeRecord,
        ),
    ] {
        let owner = RegionSetOwner::build(&domain.lease, input_for(kind)).unwrap();
        let before = owner_projection_state(&owner);
        let failure = owner
            .grow_stopped(Box::new([]), growth)
            .err()
            .expect("a descriptor family cannot remain in direct storage");
        match failure.rejection {
            B5RelocationRejection::DirectFamilyRequiresDescriptor {
                space,
                index,
                family: observed_family,
                descriptor: observed_descriptor,
            } => {
                assert_eq!(space, DirectSpace::Young);
                assert_eq!(index, 0);
                assert_eq!(observed_family, family);
                assert_eq!(observed_descriptor, descriptor);
            }
            rejection => panic!("unexpected typed rejection: {rejection:?}"),
        }
        assert_eq!(owner_projection_state(&failure.owner), before);
        failure.owner.close();
    }
}

#[test]
fn b5_miri_growth_fault_matrix_preserves_original_authority_and_roots() {
    let domain = Domain::new();
    let mut faults = vec![
        RelocationFaultPoint::BeforePlanning,
        RelocationFaultPoint::BeforeAllocation,
        RelocationFaultPoint::AfterHeader,
        RelocationFaultPoint::AfterDescriptor,
    ];
    faults.extend((1..=9).map(RelocationFaultPoint::AfterYoungWord));
    faults.extend((1..=3).map(RelocationFaultPoint::AfterYoungStartByte));
    faults.extend((1..=7).map(RelocationFaultPoint::AfterOldWord));
    faults.extend((1..=2).map(RelocationFaultPoint::AfterOldStartByte));
    faults.push(RelocationFaultPoint::BeforeRootAllocation);
    faults.extend((1..=6).map(RelocationFaultPoint::AfterRootRewrite));
    faults.push(RelocationFaultPoint::BeforeDescriptorAllocation(1));
    faults.extend((1..=4).map(
        |completed| RelocationFaultPoint::AfterDescriptorChildRewrite {
            one_based_slot: 1,
            completed,
        },
    ));
    faults.push(RelocationFaultPoint::AfterDescriptorPayloadClone(1));
    faults.push(RelocationFaultPoint::AfterDescriptorRecord(1));
    faults.push(RelocationFaultPoint::AfterDescriptorSlot(1));
    faults.push(RelocationFaultPoint::BeforeDescriptorAllocation(2));
    faults.extend((1..=2).map(
        |completed| RelocationFaultPoint::AfterDescriptorChildRewrite {
            one_based_slot: 2,
            completed,
        },
    ));
    faults.push(RelocationFaultPoint::AfterDescriptorPayloadClone(2));
    faults.push(RelocationFaultPoint::AfterDescriptorRecord(2));
    faults.push(RelocationFaultPoint::AfterDescriptorSlot(2));
    faults.push(RelocationFaultPoint::BeforeSwap);

    for fault in faults {
        let (owner, roots) = relocation_fixture(&domain);
        let before = owner_projection_state(&owner);
        let original_roots_address = roots.as_ptr().addr();
        let original_roots = roots.clone();
        reset_test_lifecycle();
        let B5RelocationFailure {
            owner,
            roots,
            rejection,
        } = owner
            .grow_stopped_with_fault(roots, RELOCATION_GROWTH, fault)
            .err()
            .expect("every injected boundary remains before publication");
        assert!(matches!(
            rejection,
            B5RelocationRejection::Injected(actual) if actual == fault
        ));
        assert_eq!(roots, original_roots);
        assert_eq!(roots.as_ptr().addr(), original_roots_address);
        assert_eq!(owner_projection_state(&owner), before);

        let no_candidate = matches!(
            fault,
            RelocationFaultPoint::BeforePlanning | RelocationFaultPoint::BeforeAllocation
        );
        let expected_record_drops = match fault {
            RelocationFaultPoint::AfterDescriptorRecord(1)
            | RelocationFaultPoint::AfterDescriptorSlot(1)
            | RelocationFaultPoint::BeforeDescriptorAllocation(2)
            | RelocationFaultPoint::AfterDescriptorPayloadClone(2)
            | RelocationFaultPoint::AfterDescriptorChildRewrite {
                one_based_slot: 2, ..
            } => 1,
            RelocationFaultPoint::AfterDescriptorRecord(2)
            | RelocationFaultPoint::AfterDescriptorSlot(2)
            | RelocationFaultPoint::BeforeSwap => 2,
            _ => 0,
        };
        let snapshot = test_lifecycle();
        assert_eq!(snapshot.allocation_attempts, usize::from(!no_candidate));
        assert_eq!(snapshot.allocations, usize::from(!no_candidate));
        assert_eq!(snapshot.deallocations, usize::from(!no_candidate));
        assert_eq!(snapshot.initialized_records_dropped, expected_record_drops);
        assert_eq!(snapshot.relocation_attempts, 1);
        assert_eq!(snapshot.relocation_commits, 0);

        owner.close();
        let snapshot = test_lifecycle();
        assert_eq!(snapshot.deallocations, usize::from(!no_candidate) + 1);
        assert_eq!(
            snapshot.initialized_records_dropped,
            expected_record_drops + 2
        );
        assert_eq!(snapshot.close_terminalizations, 1);
    }
}

#[test]
fn b5_miri_expanded_record_faults_preserve_source_and_exact_drop_prefixes() {
    let domain = Domain::new();
    let mut faults = Vec::new();
    for one_based_slot in 1..=10 {
        faults.push((
            RelocationFaultPoint::BeforeDescriptorAllocation(one_based_slot),
            one_based_slot - 1,
        ));
        faults.push((
            RelocationFaultPoint::AfterDescriptorPayloadClone(one_based_slot),
            one_based_slot - 1,
        ));
        faults.push((
            RelocationFaultPoint::AfterDescriptorRecord(one_based_slot),
            one_based_slot,
        ));
        faults.push((
            RelocationFaultPoint::AfterDescriptorSlot(one_based_slot),
            one_based_slot,
        ));
    }

    for (fault, expected_candidate_drops) in faults {
        let (owner, roots) = all_admitted_relocation_fixture(&domain);
        let before = owner_projection_state(&owner);
        let original_roots = roots.clone();
        let original_roots_address = roots.as_ptr().addr();
        reset_test_lifecycle();

        let B5RelocationFailure {
            owner,
            roots,
            rejection,
        } = owner
            .grow_stopped_with_fault(roots, ALL_ADMITTED_GROWTH, fault)
            .err()
            .expect("every selected record boundary precedes publication");
        assert!(matches!(
            rejection,
            B5RelocationRejection::Injected(actual) if actual == fault
        ));
        assert_eq!(roots, original_roots);
        assert_eq!(roots.as_ptr().addr(), original_roots_address);
        assert_eq!(owner_projection_state(&owner), before);
        let snapshot = test_lifecycle();
        assert_eq!(snapshot.allocation_attempts, 1);
        assert_eq!(snapshot.allocations, 1);
        assert_eq!(snapshot.deallocations, 1);
        assert_eq!(
            snapshot.initialized_records_dropped,
            expected_candidate_drops
        );
        assert_eq!(snapshot.relocation_attempts, 1);
        assert_eq!(snapshot.relocation_commits, 0);

        owner.close();
        let snapshot = test_lifecycle();
        assert_eq!(snapshot.deallocations, 2);
        assert_eq!(
            snapshot.initialized_records_dropped,
            expected_candidate_drops + 10
        );
        assert_eq!(snapshot.close_terminalizations, 1);
    }
}

#[test]
fn b5_miri_expanded_build_faults_drop_only_initialized_typed_records() {
    let domain = Domain::new();
    let mut faults = Vec::new();
    for one_based_slot in 1..=10 {
        faults.push((
            BuildFaultPoint::AfterDescriptorRecord(one_based_slot),
            one_based_slot,
        ));
        faults.push((
            BuildFaultPoint::AfterDescriptorSlot(one_based_slot),
            one_based_slot,
        ));
    }
    faults.push((BuildFaultPoint::BeforePublication, 10));

    for (fault, expected_drops) in faults {
        reset_test_lifecycle();
        let rejection =
            RegionSetOwner::build_with_fault(&domain.lease, all_admitted_input(&domain), fault)
                .err()
                .expect("every selected build boundary precedes publication");
        assert!(matches!(rejection, B5BuildRejection::Injected(actual) if actual == fault));
        let snapshot = test_lifecycle();
        assert_eq!(snapshot.allocation_attempts, 1);
        assert_eq!(snapshot.allocations, 1);
        assert_eq!(snapshot.deallocations, 1);
        assert_eq!(snapshot.initialized_records_dropped, expected_drops);
        assert_eq!(snapshot.close_terminalizations, 0);
        assert_eq!(snapshot.drop_terminalizations, 0);
        assert_eq!(snapshot.exhaustion_terminalizations, 0);
    }
}

#[test]
fn b5_descriptor_projection_qualifies_generation_kind_and_exact_start() {
    let domain = Domain::new();
    let owner = RegionSetOwner::build(&domain.lease, inhabited_input()).unwrap();

    let first = owner
        .descriptor_reference(NonZeroU32::new(1).unwrap())
        .unwrap();
    match owner.project_descriptor(first).unwrap() {
        ResidentDescriptorView::NativeRecord(descriptor) => {
            assert_eq!(descriptor.field_count(), 3);
            assert_eq!(descriptor.children.len(), 4);
        }
        ResidentDescriptorView::Ref(_)
        | ResidentDescriptorView::MagicRef(_)
        | ResidentDescriptorView::Port(_)
        | ResidentDescriptorView::Resource(_)
        | ResidentDescriptorView::Pid(_)
        | ResidentDescriptorView::BinaryLease(_)
        | ResidentDescriptorView::MatchContext(_) => panic!("wrong concrete descriptor"),
    }

    let stale = DescriptorReference {
        generation: first.generation.successor().unwrap(),
        ..first
    };
    assert!(matches!(
        owner.project_descriptor(stale),
        Err(B5ProjectionRejection::SlotGenerationMismatch { .. })
    ));
    let wrong_kind = DescriptorReference {
        kind: DescriptorRecordKind::ResidentPort,
        ..first
    };
    assert!(matches!(
        owner.project_descriptor(wrong_kind),
        Err(B5ProjectionRejection::RecordKindMismatch { .. })
    ));

    let foreign_owner = RegionSetOwner::build(&domain.lease, inhabited_input()).unwrap();
    assert!(matches!(
        foreign_owner.project_descriptor(first),
        Err(B5ProjectionRejection::OwnerGenerationMismatch { .. })
    ));
    let foreign_reference = foreign_owner
        .descriptor_reference(NonZeroU32::new(1).unwrap())
        .unwrap();
    let wrong_scope = DescriptorReference {
        scope_epoch: foreign_reference.scope_epoch,
        ..first
    };
    assert!(matches!(
        owner.project_descriptor(wrong_scope),
        Err(B5ProjectionRejection::ScopeEpochMismatch { .. })
    ));
    foreign_owner.close();

    let second = owner
        .descriptor_reference(NonZeroU32::new(2).unwrap())
        .unwrap();
    match owner.project_descriptor(second).unwrap() {
        ResidentDescriptorView::NativeRecord(descriptor) => {
            assert_eq!(descriptor.field_count(), 2);
            assert_eq!(descriptor.children.len(), 3);
        }
        ResidentDescriptorView::Ref(_)
        | ResidentDescriptorView::MagicRef(_)
        | ResidentDescriptorView::Port(_)
        | ResidentDescriptorView::Resource(_)
        | ResidentDescriptorView::Pid(_)
        | ResidentDescriptorView::BinaryLease(_)
        | ResidentDescriptorView::MatchContext(_) => panic!("wrong concrete descriptor"),
    }
    owner.close();
}

#[test]
fn b5_payload_corruption_is_not_control_corruption_and_still_retires() {
    let domain = Domain::new();
    reset_test_lifecycle();
    let mut owner = RegionSetOwner::build(&domain.lease, inhabited_input()).unwrap();
    let reference = owner
        .descriptor_reference(NonZeroU32::new(1).unwrap())
        .unwrap();
    corrupt_cold_compound(&mut owner, NonZeroU32::new(1).unwrap());
    assert!(matches!(
        owner.project_descriptor(reference),
        Err(B5ProjectionRejection::DescriptorPayload(
            DescriptorPayloadRejection::NativeRecordDefinitionMissing
        ))
    ));
    owner.close();
    let snapshot = test_lifecycle();
    assert_eq!(snapshot.initialized_records_dropped, 2);
    assert_eq!(snapshot.deallocations, 1);
    assert_eq!(snapshot.close_terminalizations, 1);
}

#[test]
fn b5_miri_fault_matrix_drops_only_the_initialized_cold_prefix() {
    let domain = Domain::new();
    let faults = [
        BuildFaultPoint::BeforeAllocation,
        BuildFaultPoint::AfterHeader,
        BuildFaultPoint::AfterDescriptor,
        BuildFaultPoint::AfterYoungWord(1),
        BuildFaultPoint::AfterYoungWord(2),
        BuildFaultPoint::AfterYoungStartByte(1),
        BuildFaultPoint::AfterOldWord(1),
        BuildFaultPoint::AfterOldWord(2),
        BuildFaultPoint::AfterOldStartByte(1),
        BuildFaultPoint::AfterDescriptorRecord(1),
        BuildFaultPoint::AfterDescriptorSlot(1),
        BuildFaultPoint::AfterDescriptorRecord(2),
        BuildFaultPoint::AfterDescriptorSlot(2),
        BuildFaultPoint::BeforePublication,
    ];

    for fault in faults {
        reset_test_lifecycle();
        let rejection = RegionSetOwner::build_with_fault(&domain.lease, inhabited_input(), fault)
            .err()
            .expect("every selected boundary must fail before publication");
        assert!(matches!(rejection, B5BuildRejection::Injected(actual) if actual == fault));
        let snapshot = test_lifecycle();
        assert_eq!(snapshot.allocation_attempts, 1);
        if fault == BuildFaultPoint::BeforeAllocation {
            assert_eq!(snapshot.allocations, 0);
            assert_eq!(snapshot.deallocations, 0);
        } else {
            assert_eq!(snapshot.allocations, 1);
            assert_eq!(snapshot.deallocations, 1);
        }
        let expected_drops = match fault {
            BuildFaultPoint::AfterDescriptorRecord(1) | BuildFaultPoint::AfterDescriptorSlot(1) => {
                1
            }
            BuildFaultPoint::AfterDescriptorRecord(2)
            | BuildFaultPoint::AfterDescriptorSlot(2)
            | BuildFaultPoint::BeforePublication => 2,
            _ => 0,
        };
        assert_eq!(snapshot.initialized_records_dropped, expected_drops);
        assert_eq!(snapshot.close_terminalizations, 0);
        assert_eq!(snapshot.drop_terminalizations, 0);
        assert_eq!(snapshot.exhaustion_terminalizations, 0);
    }
}

#[test]
fn b5_invalid_geometry_faults_retire_the_safe_core() {
    let domain = Domain::new();

    reset_test_lifecycle();
    let physical_old_reservation_rejection = RegionSetOwner::build(
        &domain.lease,
        FreshB5Input {
            young: direct_input(2, DirectStartShape::Cons),
            old: direct_input(2, DirectStartShape::Cons),
            resident_descriptors: Box::new([]),
            descriptor_capacity: 0,
        },
    )
    .err()
    .expect("an allocated Old space reserves the complete physical extent");
    assert!(matches!(
        physical_old_reservation_rejection,
        B5BuildRejection::InvalidAllocationLayout
    ));
    assert_eq!(test_lifecycle().allocations, 0);

    reset_test_lifecycle();
    let direct_geometry_rejection = RegionSetOwner::build_with_fault(
        &domain.lease,
        inhabited_input(),
        BuildFaultPoint::CorruptLayoutControlBeforeValidation,
    )
    .err()
    .expect("inconsistent direct buffer geometry cannot publish");
    assert!(matches!(
        direct_geometry_rejection,
        B5BuildRejection::InvalidAllocationLayout
    ));
    assert_eq!(test_lifecycle().initialized_records_dropped, 2);
    assert_eq!(test_lifecycle().deallocations, 1);

    reset_test_lifecycle();
    let cold_geometry_rejection = RegionSetOwner::build_with_fault(
        &domain.lease,
        inhabited_input(),
        BuildFaultPoint::CorruptSlotControlBeforeValidation,
    )
    .err()
    .expect("inconsistent cold vector geometry cannot publish");
    assert!(matches!(
        cold_geometry_rejection,
        B5BuildRejection::InvalidAllocationLayout
    ));
    assert_eq!(test_lifecycle().initialized_records_dropped, 2);
    assert_eq!(test_lifecycle().deallocations, 1);
}

#[test]
fn b5_miri_live_base_projection_and_drop_use_strict_provenance() {
    let domain = Domain::new();
    reset_test_lifecycle();
    let owner = RegionSetOwner::build(&domain.lease, inhabited_input()).unwrap();
    let requested = owner.requested_bytes().unwrap();
    assert!(requested > size_of::<RegionSetCore>());
    owner
        .project_direct(DirectSpace::Young, 0, DirectStartShape::Boxed)
        .unwrap();
    let first = owner
        .descriptor_reference(NonZeroU32::new(1).unwrap())
        .unwrap();
    let second = owner
        .descriptor_reference(NonZeroU32::new(2).unwrap())
        .unwrap();
    assert!(matches!(
        owner.project_descriptor(first).unwrap(),
        ResidentDescriptorView::NativeRecord(_)
    ));
    assert!(matches!(
        owner.project_descriptor(second).unwrap(),
        ResidentDescriptorView::NativeRecord(_)
    ));
    drop(owner);
    let snapshot = test_lifecycle();
    assert_eq!(snapshot.allocations, 1);
    assert_eq!(snapshot.deallocations, 1);
    assert_eq!(snapshot.initialized_records_dropped, 2);
    assert_eq!(snapshot.drop_terminalizations, 1);
}

proptest! {
    #[test]
    fn b5_collection_matches_reference_reachability_for_cons_graphs(
        object_count in 1_usize..24,
        raw_edges in prop::collection::vec(prop::option::of(0_usize..64), 1..24),
        raw_roots in prop::collection::vec(0_usize..64, 0..16),
        spare_words in 0_usize..16,
    ) {
        let domain = Domain::new();
        let live_words = object_count * 2;
        let capacity = live_words + spare_words;
        let mut owner = RegionSetOwner::build(
            &domain.lease,
            FreshB5Input {
                young: direct_input_with_capacity(
                    live_words,
                    capacity,
                    DirectStartShape::Cons,
                ),
                old: FreshDirectInput::empty(),
                resident_descriptors: Box::new([]),
                descriptor_capacity: 0,
            },
        )
        .unwrap();
        let source_references = (0..object_count)
            .map(|index| {
                owner
                    .direct_execution_word_for_test(
                        DirectSpace::Young,
                        index * 2,
                        DirectKind::Cons,
                    )
                    .unwrap()
            })
            .collect::<Vec<_>>();
        let edges = (0..object_count)
            .map(|index| {
                raw_edges
                    .get(index)
                    .copied()
                    .flatten()
                    .map(|target| target % object_count)
            })
            .collect::<Vec<_>>();
        for (index, edge) in edges.iter().copied().enumerate() {
            owner
                .overwrite_direct_execution_for_test(
                    DirectSpace::Young,
                    index * 2,
                    edge.map_or_else(nil_word, |target| source_references[target]),
                )
                .unwrap();
            owner
                .overwrite_direct_execution_for_test(
                    DirectSpace::Young,
                    index * 2 + 1,
                    ExecutionWord::small(i64::try_from(index).unwrap()).unwrap(),
                )
                .unwrap();
        }
        let root_indices = raw_roots
            .iter()
            .map(|root| root % object_count)
            .collect::<Vec<_>>();
        let roots = root_indices
            .iter()
            .map(|index| source_references[*index])
            .collect::<Vec<_>>()
            .into_boxed_slice();

        let mut reachable = vec![false; object_count];
        let mut pending = root_indices.clone();
        while let Some(index) = pending.pop() {
            if std::mem::replace(&mut reachable[index], true) {
                continue;
            }
            if let Some(target) = edges[index] {
                pending.push(target);
            }
        }
        let mut destination_by_source = vec![COLLECTION_UNMAPPED; object_count];
        let mut reachable_count = 0_usize;
        for (source_index, is_reachable) in reachable.iter().copied().enumerate() {
            if is_reachable {
                destination_by_source[source_index] = reachable_count;
                reachable_count += 1;
            }
        }

        let success = owner
            .collect_stopped(roots)
            .ok()
            .expect("every canonical cons graph collects");
        prop_assert_eq!(success.report.reachable_young_objects, reachable_count);
        prop_assert_eq!(success.report.reachable_young_words, reachable_count * 2);
        prop_assert_eq!(success.report.reachable_old_objects, 0);
        prop_assert_eq!(success.report.reachable_descriptors, 0);
        prop_assert_eq!(success.report.replacement.young_len, reachable_count * 2);
        prop_assert_eq!(success.report.replacement.young_capacity, capacity);
        prop_assert_eq!(success.report.replacement.old_len, 0);
        prop_assert_eq!(success.report.replacement.cold_len, 0);

        for (root_offset, source_index) in root_indices.iter().copied().enumerate() {
            let expected = success
                .owner
                .direct_execution_word_for_test(
                    DirectSpace::Young,
                    destination_by_source[source_index] * 2,
                    DirectKind::Cons,
                )
                .unwrap();
            prop_assert_eq!(success.roots[root_offset], expected);
        }
        for source_index in 0..object_count {
            if !reachable[source_index] {
                continue;
            }
            let destination = destination_by_source[source_index] * 2;
            let expected_edge = edges[source_index].map_or_else(nil_word, |target| {
                success
                    .owner
                    .direct_execution_word_for_test(
                        DirectSpace::Young,
                        destination_by_source[target] * 2,
                        DirectKind::Cons,
                    )
                    .unwrap()
            });
            prop_assert_eq!(
                execution_at(&success.owner, DirectSpace::Young, destination),
                expected_edge
            );
            prop_assert_eq!(
                execution_at(&success.owner, DirectSpace::Young, destination + 1),
                ExecutionWord::small(i64::try_from(source_index).unwrap()).unwrap()
            );
        }
        let candidate = LiveB5Source::open(&success.owner).unwrap();
        let reachability = trace_b5_reachability(&candidate, &success.roots).unwrap();
        prop_assert!(reachability.is_complete(&candidate).unwrap());
        prop_assert_eq!(reachability.binary_vheap, B5BinaryVHeapScan::default());
        success.owner.close();
    }

    #[test]
    fn direct_hamt_alias_patterns_preserve_identity_across_growth(
        alias_pattern in prop::collection::vec(0_u8..3, 1..16),
    ) {
        let domain = Domain::new();
        let mut owner = RegionSetOwner::build_empty(&domain.lease).unwrap();
        let pairs = (0..40).map(|key| (key, key + 1)).collect::<Vec<_>>();
        let mut maps = Vec::new();
        for _ in 0..3 {
            super::map_semantic::append_canonical_direct_map(
                &mut owner, &domain, &mut maps, &pairs,
            );
        }
        let roots = alias_pattern.iter()
            .map(|selection| maps[usize::from(*selection)])
            .collect::<Vec<_>>()
            .into_boxed_slice();
        let descriptor = LiveB5Source::open(&owner).unwrap().descriptor;
        let success = owner.grow_stopped(
            roots,
            B5Growth {
                young_capacity: descriptor.young_capacity + 128,
                old_capacity: descriptor.old_capacity,
                cold_capacity: descriptor.cold_capacity,
            },
        ).ok().expect("the Direct map roots relocate");
        for (index, root) in success.roots.iter().enumerate() {
            for (other, other_root) in success.roots.iter().enumerate() {
                prop_assert_eq!(root == other_root, alias_pattern[index] == alias_pattern[other]);
            }
            prop_assert_eq!(resident_map_pairs(&success.owner, *root).len(), pairs.len());
        }
        success.owner.close();
    }

    #[test]
    fn b5_checked_layout_and_projection_match_safe_inputs(
        young_len in 0_usize..32,
        old_len in 0_usize..32,
        child_counts in prop::collection::vec(1_usize..16, 0..6),
    ) {
        let domain = Domain::new();
        let resident_descriptors = child_counts
            .iter()
            .copied()
            .map(|children| Some(cold_compound(children)))
            .collect::<Vec<_>>()
            .into_boxed_slice();
        let input = FreshB5Input {
            young: direct_input(young_len, DirectStartShape::Boxed),
            old: if old_len == 0 {
                direct_input(0, DirectStartShape::Boxed)
            } else {
                direct_input_with_capacity(
                    old_len,
                    old_len + young_len,
                    DirectStartShape::Boxed,
                )
            },
            resident_descriptors,
            descriptor_capacity: child_counts.len(),
        };
        let owner = RegionSetOwner::build(&domain.lease, input).unwrap();
        let expected_size = super::b5_families::physical_requested_bytes(&owner);
        prop_assert_eq!(owner.requested_bytes().unwrap(), expected_size);
        prop_assert_eq!(owner.is_empty().unwrap(), young_len == 0 && old_len == 0 && child_counts.is_empty());
        if young_len > 0 {
            prop_assert!(owner
                .project_direct(DirectSpace::Young, 0, DirectStartShape::Boxed)
                .is_ok());
        }
        if old_len > 0 {
            prop_assert!(owner
                .project_direct(DirectSpace::Old, 0, DirectStartShape::Boxed)
                .is_ok());
        }
        for (index, children) in child_counts.iter().copied().enumerate() {
            let reference = owner
                .descriptor_reference(NonZeroU32::new((index + 1) as u32).unwrap())
                .unwrap();
            match owner.project_descriptor(reference).unwrap() {
                ResidentDescriptorView::NativeRecord(descriptor) => {
                    prop_assert_eq!(descriptor.field_count(), children - 1);
                    prop_assert_eq!(descriptor.children.len(), children);
                }
                ResidentDescriptorView::Ref(_)
        | ResidentDescriptorView::MagicRef(_)
                | ResidentDescriptorView::Port(_)
                | ResidentDescriptorView::Resource(_)
                | ResidentDescriptorView::Pid(_)

                | ResidentDescriptorView::BinaryLease(_)
                | ResidentDescriptorView::MatchContext(_) => prop_assert!(false),
            }
        }
        owner.close();
    }

    #[test]
    fn b5_checked_growth_preserves_random_live_geometry_and_spare_tails(
        young_len in 0_usize..16,
        young_spare in 0_usize..8,
        young_growth in 1_usize..8,
        old_len in 0_usize..16,
        old_spare in 0_usize..8,
        old_growth in 1_usize..8,
        child_counts in prop::collection::vec(1_usize..12, 0..5),
        cold_spare in 0_usize..5,
        cold_growth in 1_usize..5,
    ) {
        let domain = Domain::new();
        let young_capacity = young_len + young_spare;
        let old_capacity = old_len + old_spare.max(young_len);
        let cold_capacity = child_counts.len() + cold_spare;
        let resident_descriptors = child_counts
            .iter()
            .copied()
            .map(|children| Some(cold_compound(children)))
            .collect::<Vec<_>>()
            .into_boxed_slice();
        let input = FreshB5Input {
            young: direct_input_with_capacity(
                young_len,
                young_capacity,
                DirectStartShape::Boxed,
            ),
            old: direct_input_with_capacity(
                old_len,
                old_capacity,
                DirectStartShape::Boxed,
            ),
            resident_descriptors,
            descriptor_capacity: cold_capacity,
        };
        let owner = RegionSetOwner::build(&domain.lease, input).unwrap();
        let identity = owner.root_scan_identity(&domain.lease).unwrap();
        let owner_generation = owner.owner_identity().unwrap().0;
        let roots = vec![
            nil_word(),
            ExecutionWord::small(young_len as i64).unwrap(),
            ExecutionWord::small(-(old_len as i64)).unwrap(),
        ]
        .into_boxed_slice();
        let growth = B5Growth {
            young_capacity: young_capacity + young_growth,
            old_capacity: old_capacity + old_growth,
            cold_capacity: cold_capacity + cold_growth,
        };
        let required_old_capacity = old_len + growth.young_capacity;
        let expected_old_capacity = if growth.old_capacity == 0 && old_len == 0 {
            0
        } else if required_old_capacity <= growth.old_capacity {
            growth.old_capacity
        } else {
            required_old_capacity.max(growth.old_capacity.saturating_mul(2))
        };
        let success = owner
            .grow_stopped(roots.clone(), growth)
            .ok()
            .expect("checked random geometry grows successfully");
        prop_assert_eq!(success.roots.as_ref(), roots.as_ref());
        prop_assert_eq!(success.owner.owner_identity().unwrap().0, owner_generation);
        prop_assert!(!identity.same_publication(
            &success.owner.root_scan_identity(&domain.lease).unwrap()
        ));
        prop_assert_eq!(
            success.report.replacement,
            CanonicalDescriptor {
                young_len,
                young_fragment_words: 0,
                young_survivor_words: 0,
                young_capacity: growth.young_capacity,
                old_len,
                old_capacity: expected_old_capacity,
                cold_len: child_counts.len(),
                cold_capacity: growth.cold_capacity,
            }
        );
        let source = LiveB5Source::open(&success.owner).unwrap();
        for index in young_len..growth.young_capacity {
            prop_assert_eq!(
                source.start(DirectSpace::Young, index).unwrap(),
                DirectStartShape::Vacant
            );
            prop_assert!(matches!(
                source.word(DirectSpace::Young, index).unwrap().decode_control(),
                Ok(ObjectStorageControl::Uninitialized)
            ));
        }
        for index in old_len..expected_old_capacity {
            prop_assert_eq!(
                source.start(DirectSpace::Old, index).unwrap(),
                DirectStartShape::Vacant
            );
            prop_assert!(matches!(
                source.word(DirectSpace::Old, index).unwrap().decode_control(),
                Ok(ObjectStorageControl::Uninitialized)
            ));
        }
        for (index, children) in child_counts.iter().copied().enumerate() {
            let reference = success
                .owner
                .descriptor_reference(NonZeroU32::new((index + 1) as u32).unwrap())
                .unwrap();
            match success.owner.project_descriptor(reference).unwrap() {
                ResidentDescriptorView::NativeRecord(descriptor) => {
                    prop_assert_eq!(descriptor.field_count(), children - 1);
                    prop_assert_eq!(descriptor.children.len(), children);
                }
                ResidentDescriptorView::Ref(_)
                | ResidentDescriptorView::MagicRef(_)
                | ResidentDescriptorView::Port(_)
                | ResidentDescriptorView::Resource(_)
                | ResidentDescriptorView::Pid(_)

                | ResidentDescriptorView::BinaryLease(_)
                | ResidentDescriptorView::MatchContext(_) => prop_assert!(false),
            }
        }
        success.owner.close();
    }

    #[test]
    fn b5_expanded_leaf_payloads_round_trip_checked_relocation(
        mut limbs in prop::collection::vec(any::<u64>(), 1..8),
        positive in any::<bool>(),
        float_bits in any::<u64>().prop_filter(
            "finite floating-point bits",
            |bits| f64::from_bits(*bits).is_finite(),
        ),
    ) {
        let domain = Domain::new();
        if limbs.len() == 1 {
            limbs[0] |= 1_u64 << 60;
        } else {
            *limbs.last_mut().unwrap() |= 1;
        }
        let sign = if positive {
            ResidentBigIntSign::Positive
        } else {
            ResidentBigIntSign::Negative
        };
        let mut input = all_admitted_input(&domain);
        let bigint_index = append_direct_object(&mut input.young, direct_bigint_words(sign, &limbs));
        let float_index = append_direct_object(&mut input.young, direct_float_words(f64::from_bits(float_bits)));
        input.old.capacity = input.old.words.len() + input.young.capacity;
        let growth = B5Growth {
            young_capacity: input.young.capacity + 4,
            old_capacity: input.old.words.len() + input.young.capacity + 6,
            cold_capacity: ALL_ADMITTED_GROWTH.cold_capacity,
        };
        let mut owner = RegionSetOwner::build(&domain.lease, input).unwrap();
        let young = owner
            .direct_execution_word_for_test(
                DirectSpace::Young,
                0,
                DirectKind::Boxed,
            )
            .unwrap();
        let binary = owner
            .direct_execution_word_for_test(
                DirectSpace::Young,
                4,
                DirectKind::Boxed,
            )
            .unwrap();
        owner
            .overwrite_descriptor_child_for_test(
                NonZeroU32::new(9).unwrap(),
                0,
                binary,
            )
            .unwrap();
        let bigint_root = owner.direct_execution_word_for_test(DirectSpace::Young, bigint_index, DirectKind::Boxed).unwrap();
        let float_root = owner.direct_execution_word_for_test(DirectSpace::Young, float_index, DirectKind::Boxed).unwrap();
        let roots = vec![
            float_root,
            bigint_root,
            young,
            external_word(1),
            external_word(2),
            external_word(3),
            external_word(4),
            external_word(5),
            external_word(6),
            external_word(7),
            binary,
            external_word(9),
            external_word(10),
        ]
        .into_boxed_slice();
        let success = match owner.grow_stopped(roots, growth) {
            Ok(success) => success,
            Err(failure) => panic!(
                "normalized typed leaves relocate: {:?}",
                failure.rejection
            ),
        };

        success.owner.with_owner_term_ref(success.roots[1], |term| {
            prop_assert_eq!(
                term.direct_bigint_view()
                    .unwrap()
                    .map(|view| (view.sign, view.iter_limbs().collect::<Vec<_>>())),
                Some((sign, limbs.clone()))
            );
            Ok(())
        }).unwrap()?;
        success.owner.with_owner_term_ref(success.roots[0], |term| {
            prop_assert_eq!(term.exact_f64().unwrap().unwrap().to_bits(), float_bits);
            Ok(())
        }).unwrap()?;
        success.owner.close();
    }

    #[test]
    fn b5_binary_windows_preserve_one_qualified_lease_across_relocation(
        payload_len in 194_usize..2048,
        start_byte in 0_u64..64,
        window_bytes in 65_u64..129,
        bit_start in 1_u64..8,
    ) {
        let domain = Domain::new();
        let payload: Arc<[u8]> = Arc::from(vec![0x5a; payload_len]);
        let mut young = FreshDirectInput::empty();
        let binary_index = append_direct_object(
            &mut young,
            leased_binary_words(
                ObjectKind::Binary,
                start_byte * 8,
                window_bytes * 8,
                1,
                DescriptorSlotGeneration::INITIAL,
            ),
        );
        let bit_binary_index = append_direct_object(
            &mut young,
            leased_binary_words(
                ObjectKind::BitBinary,
                bit_start,
                513,
                1,
                DescriptorSlotGeneration::INITIAL,
            ),
        );
        let inline_index = append_direct_object(
            &mut young,
            inline_binary_words(
                ObjectKind::BitBinary,
                7,
                &[0xfe00_0000_0000_0000],
            ),
        );
        let source_young_capacity = young.capacity;
        let owner = RegionSetOwner::build(
            &domain.lease,
            FreshB5Input {
                young,
                old: FreshDirectInput::empty(),
                resident_descriptors: vec![Some(binary_lease(
                    BinaryLeaseGeneration::Young,
                    Arc::clone(&payload),
                ))]
                .into_boxed_slice(),
                descriptor_capacity: 2,
            },
        )
        .unwrap();
        let roots = [binary_index, bit_binary_index, inline_index]
            .map(|index| {
                owner
                    .direct_execution_word_for_test(
                        DirectSpace::Young,
                        index,
                        DirectKind::Boxed,
                    )
                    .unwrap()
            })
            .into_iter()
            .collect::<Vec<_>>()
            .into_boxed_slice();
        let expected = B5BinaryVHeapScan {
            young_words: payload_len / BEAM_WORD_BYTES,
            old_words: 0,
            young_leases: 1,
            old_leases: 0,
        };
        prop_assert_eq!(owner.scan_binary_vheap(&roots).unwrap(), expected);

        let source_lease = owner
            .descriptor_reference(NonZeroU32::new(1).unwrap())
            .unwrap();
        let success = owner
            .grow_stopped(
                roots,
                B5Growth {
                    young_capacity: source_young_capacity + 3,
                    old_capacity: 2,
                    cold_capacity: 3,
                },
            )
            .ok()
            .expect("every admitted ordinary binary graph relocates");
        prop_assert_eq!(success.owner.scan_binary_vheap(&success.roots).unwrap(), expected);
        prop_assert!(matches!(
            success.owner.project_descriptor(source_lease),
            Err(B5ProjectionRejection::ScopeEpochMismatch { .. })
        ), "a stopped replacement rejects the stale binary qualification");
        let relocated_lease = success
            .owner
            .descriptor_reference(source_lease.one_based_slot)
            .unwrap();
        match success.owner.project_descriptor(relocated_lease).unwrap() {
            ResidentDescriptorView::BinaryLease(descriptor) => {
                let Some(bytes) = descriptor.owner().storage().ordinary_arc() else {
                    prop_assert!(
                        false,
                        "ordinary fixture must retain ordinary binary storage"
                    );
                    unreachable!()
                };
                prop_assert!(Arc::ptr_eq(bytes, &payload));
                prop_assert_eq!(descriptor.generation(), BinaryLeaseGeneration::Young);
            }
            ResidentDescriptorView::Ref(_)
            | ResidentDescriptorView::MagicRef(_)
            | ResidentDescriptorView::Port(_)
            | ResidentDescriptorView::Resource(_)
            | ResidentDescriptorView::Pid(_)
            | ResidentDescriptorView::MatchContext(_)
            | ResidentDescriptorView::NativeRecord(_) => prop_assert!(false),
        }
        success.owner.close();
        prop_assert_eq!(Arc::strong_count(&payload), 1);
    }

    #[test]
    fn b5_native_binary_windows_preserve_lease_and_allocation_identity(
        payload_len in 194_usize..2048,
        start_byte in 0_u64..64,
        window_bytes in 65_u64..129,
        bit_start in 1_u64..8,
    ) {
        let domain = Domain::new();
        let drops = Arc::new(AtomicUsize::new(0));
        let lease = native_binary_lease(vec![0x6b; payload_len], Arc::clone(&drops));
        let mut young = FreshDirectInput::empty();
        let binary_index = append_direct_object(
            &mut young,
            leased_binary_words(
                ObjectKind::Binary,
                start_byte * 8,
                window_bytes * 8,
                1,
                DescriptorSlotGeneration::INITIAL,
            ),
        );
        let bit_binary_index = append_direct_object(
            &mut young,
            leased_binary_words(
                ObjectKind::BitBinary,
                bit_start,
                513,
                1,
                DescriptorSlotGeneration::INITIAL,
            ),
        );
        let source_young_capacity = young.capacity;
        let owner = RegionSetOwner::build(
            &domain.lease,
            FreshB5Input {
                young,
                old: FreshDirectInput::empty(),
                resident_descriptors: vec![Some(native_resource_binary_descriptor(
                    BinaryLeaseGeneration::Young,
                    lease.clone(),
                ))]
                .into_boxed_slice(),
                descriptor_capacity: 2,
            },
        )
        .unwrap();
        let roots = [binary_index, bit_binary_index]
            .map(|index| {
                owner
                    .direct_execution_word_for_test(
                        DirectSpace::Young,
                        index,
                        DirectKind::Boxed,
                    )
                    .unwrap()
            })
            .into_iter()
            .collect::<Vec<_>>()
            .into_boxed_slice();
        let expected = B5BinaryVHeapScan {
            young_words: payload_len / BEAM_WORD_BYTES,
            old_words: 0,
            young_leases: 1,
            old_leases: 0,
        };
        prop_assert_eq!(owner.scan_binary_vheap(&roots).unwrap(), expected);
        let source_reference = owner
            .descriptor_reference(NonZeroU32::new(1).unwrap())
            .unwrap();
        let success = owner
            .grow_stopped(
                roots,
                B5Growth {
                    young_capacity: source_young_capacity + 3,
                    old_capacity: 2,
                    cold_capacity: 3,
                },
            )
            .ok()
            .expect("every admitted native binary graph relocates");
        prop_assert_eq!(success.owner.scan_binary_vheap(&success.roots).unwrap(), expected);
        prop_assert!(matches!(
            success.owner.project_descriptor(source_reference),
            Err(B5ProjectionRejection::ScopeEpochMismatch { .. })
        ), "a stopped replacement rejects the stale native binary qualification");
        let relocated_reference = success
            .owner
            .descriptor_reference(source_reference.one_based_slot)
            .unwrap();
        match success
            .owner
            .project_descriptor(relocated_reference)
            .unwrap()
        {
            ResidentDescriptorView::BinaryLease(descriptor) => {
                let Some(relocated) =
                    descriptor.owner().storage().native_resource_lease()
                else {
                    prop_assert!(false, "native fixture must retain native storage");
                    unreachable!()
                };
                prop_assert!(relocated.same_binary_lease(&lease));
                prop_assert!(relocated.allocation().same_allocation(&lease.allocation()));
                prop_assert_eq!(descriptor.generation(), BinaryLeaseGeneration::Young);
            }
            ResidentDescriptorView::Ref(_)
            | ResidentDescriptorView::MagicRef(_)
            | ResidentDescriptorView::Port(_)
            | ResidentDescriptorView::Resource(_)
            | ResidentDescriptorView::Pid(_)
            | ResidentDescriptorView::MatchContext(_)
            | ResidentDescriptorView::NativeRecord(_) => prop_assert!(false),
        }
        success.owner.close();
        prop_assert_eq!(lease.strong_count(), 1);
        drop(lease);
        prop_assert_eq!(drops.load(Ordering::SeqCst), 1);
    }
}

#[test]
fn descriptor_inputs_reject_inexact_child_ownership() {
    assert!(matches!(
        validate_canonical_bigint_slice(ResidentBigIntSign::Positive, &[]),
        Err(BigIntPayloadRejection::EmptyMagnitude)
    ));
    assert!(matches!(
        validate_canonical_bigint_slice(ResidentBigIntSign::Negative, &[7, 0]),
        Err(BigIntPayloadRejection::LeadingZeroLimb)
    ));
    assert!(matches!(
        validate_canonical_bigint_slice(ResidentBigIntSign::Positive, &[7]),
        Err(BigIntPayloadRejection::SmallRangeMagnitude)
    ));
    assert!(matches!(
        ResidentNativeRecordDescriptor::new(Box::new([])),
        Err(DescriptorInputRejection::NativeRecordDefinitionMissing)
    ));
    let generation = DescriptorSlotGeneration::INITIAL.successor().unwrap();
    assert_eq!(generation.get(), 2);

    let invalid_boxed = FreshB5Input {
        young: FreshDirectInput {
            words: vec![ObjectStorageWord::execution(nil_word())].into_boxed_slice(),
            starts: vec![DirectStartShape::Boxed].into_boxed_slice(),
            capacity: 1,
        },
        old: FreshDirectInput::empty(),
        resident_descriptors: Box::new([]),
        descriptor_capacity: 0,
    };
    assert!(matches!(
        B5LayoutPlan::prepare(&invalid_boxed),
        Err(B5BuildRejection::InvalidDirectStart {
            space: DirectSpace::Young,
            index: 0,
        })
    ));

    let truncated_cons = FreshB5Input {
        young: FreshDirectInput {
            words: vec![ObjectStorageWord::execution(nil_word())].into_boxed_slice(),
            starts: vec![DirectStartShape::Cons].into_boxed_slice(),
            capacity: 1,
        },
        old: FreshDirectInput::empty(),
        resident_descriptors: Box::new([]),
        descriptor_capacity: 0,
    };
    assert!(matches!(
        B5LayoutPlan::prepare(&truncated_cons),
        Err(B5BuildRejection::InvalidDirectStart {
            space: DirectSpace::Young,
            index: 0,
        })
    ));
}

#[test]
fn collection_admission_refusal_preserves_original_roots_and_allocates_no_destination() {
    let domain = Domain::new();
    let mut owner = RegionSetOwner::build(&domain.lease, inhabited_input()).unwrap();
    let young = owner
        .direct_execution_word_for_test(DirectSpace::Young, 0, DirectKind::Boxed)
        .unwrap();
    let old = owner
        .direct_execution_word_for_test(DirectSpace::Old, 0, DirectKind::Cons)
        .unwrap();
    let mut roots = vec![young, young, old];
    let original_roots = roots.clone();
    let before = owner_projection_state(&owner);
    let selected = Some(RegionSetCollectionRootRange::new(1, 2));
    let mut admitted = None;
    reset_test_lifecycle();
    let refused = owner
        .compact_stopped_roots_with_collection_admission(
            &domain.lease,
            RegionSetCollectionKind::Minor,
            &mut roots,
            selected,
            |excluded| {
                assert_eq!(excluded.young_direct_words_before, 0);
                assert_eq!(excluded.old_direct_words_before, 2);
                admitted = Some(excluded);
                false
            },
        )
        .unwrap();
    assert!(refused.is_none());
    assert_eq!(roots, original_roots);
    assert_eq!(owner_projection_state(&owner), before);
    let lifecycle = test_lifecycle();
    assert_eq!(lifecycle.allocation_attempts, 0);
    assert_eq!(lifecycle.allocations, 0);
    assert_eq!(lifecycle.deallocations, 0);
    assert_eq!(lifecycle.relocation_commits, 0);
    assert_eq!(lifecycle.initialized_records_dropped, 0);

    // Before attribution precedes Minor's implicit old-root retention. Full
    // and Minor therefore agree on this source delta despite different final
    // generation projection and final reachability marks.
    owner
        .compact_stopped_roots_with_collection_admission(
            &domain.lease,
            RegionSetCollectionKind::Full,
            &mut roots,
            selected,
            |full| {
                let minor = admitted.unwrap();
                assert_eq!(
                    (
                        full.young_heap_words_before,
                        full.young_fragment_words_before,
                        full.old_heap_words_before,
                        full.young_survivor_words_before,
                        full.young_direct_words_before,
                        full.old_direct_words_before,
                        full.young_binary_words_before,
                        full.old_binary_words_before
                    ),
                    (
                        minor.young_heap_words_before,
                        minor.young_fragment_words_before,
                        minor.old_heap_words_before,
                        minor.young_survivor_words_before,
                        minor.young_direct_words_before,
                        minor.old_direct_words_before,
                        minor.young_binary_words_before,
                        minor.old_binary_words_before
                    )
                );
                assert_ne!(
                    (full.young_direct_words_after, full.old_direct_words_after),
                    (minor.young_direct_words_after, minor.old_direct_words_after)
                );
                false
            },
        )
        .unwrap();
    assert_eq!(roots, original_roots);
    assert_eq!(owner_projection_state(&owner), before);

    let commit = owner
        .compact_stopped_roots_with_collection_admission(
            &domain.lease,
            RegionSetCollectionKind::Minor,
            &mut roots,
            selected,
            |excluded| {
                assert_eq!(Some(excluded), admitted);
                true
            },
        )
        .unwrap()
        .unwrap();
    assert_eq!(Some(commit.report.excluded), admitted);
    assert_eq!(test_lifecycle().relocation_commits, 1);
}

#[test]
fn deferred_collection_retains_marks_and_rejects_other_owner_or_root_coordinates() {
    let domain = Domain::new();
    let mut owner = RegionSetOwner::build(&domain.lease, inhabited_input()).unwrap();
    let young = owner
        .direct_execution_word_for_test(DirectSpace::Young, 0, DirectKind::Boxed)
        .unwrap();
    let old = owner
        .direct_execution_word_for_test(DirectSpace::Old, 0, DirectKind::Cons)
        .unwrap();
    let mut roots = vec![young, young, old];
    let before = owner_projection_state(&owner);
    reset_test_lifecycle();
    let deferred = owner
        .compact_stopped_roots_with_retained_admission(
            &domain.lease,
            RegionSetCollectionKind::Minor,
            &mut roots,
            Some(RegionSetCollectionRootRange::new(1, 2)),
            |_| false,
        )
        .unwrap()
        .unwrap_err();
    assert_eq!(owner_projection_state(&owner), before);
    assert_eq!(test_lifecycle().allocation_attempts, 0);
    assert_eq!(test_lifecycle().relocation_attempts, 1);

    let mut changed_roots = roots.clone();
    changed_roots[1] = ExecutionWord::small(7).unwrap();
    let (deferred, error) = owner
        .resume_deferred_collection(&domain.lease, &mut changed_roots, deferred)
        .unwrap_err();
    assert_eq!(error, RegionSetCollectionRejection::DeferredSourceChanged);
    assert_eq!(owner_projection_state(&owner), before);
    assert_eq!(test_lifecycle().allocation_attempts, 0);

    let foreign_domain = Domain::new();
    let mut foreign = RegionSetOwner::build(&foreign_domain.lease, inhabited_input()).unwrap();
    let foreign_before = owner_projection_state(&foreign);
    reset_test_lifecycle();
    let (deferred, error) = foreign
        .resume_deferred_collection(&foreign_domain.lease, &mut roots, deferred)
        .unwrap_err();
    assert_eq!(error, RegionSetCollectionRejection::DeferredSourceChanged);
    assert_eq!(owner_projection_state(&foreign), foreign_before);
    assert_eq!(test_lifecycle().allocation_attempts, 0);
    let commit = owner
        .resume_deferred_collection(&domain.lease, &mut roots, deferred)
        .unwrap();
    assert_eq!(commit.report.excluded.old_direct_words_before, 2);
    assert_eq!(commit.report.excluded.young_direct_words_before, 0);
    assert_eq!(test_lifecycle().relocation_attempts, 0);
    assert_eq!(test_lifecycle().relocation_commits, 1);
}

#[test]
fn iovec_copied_arena_refusal_preserves_original_allocation_and_progress() {
    let mut bytes = vec![0x5a; 4097];
    let pointer = bytes.as_ptr();
    let capacity = bytes.capacity();
    crate::binary_storage::arm_prepared_owner_allocation_fault();
    let refusal =
        PreparedResidentBinaryMatchSource::try_from_iovec_copied_bytes_in_place(&mut bytes);
    assert!(matches!(
        refusal,
        Err(RegionSetTermBuildRejection::Allocation)
    ));
    assert_eq!(bytes.as_ptr(), pointer);
    assert_eq!(bytes.capacity(), capacity);
    assert_eq!(bytes.len(), 4097);
    assert!(bytes.iter().all(|byte| *byte == 0x5a));
    let source =
        PreparedResidentBinaryMatchSource::try_from_iovec_copied_bytes_in_place(&mut bytes)
            .unwrap();
    assert!(bytes.is_empty());
    assert_eq!(source.bytes().as_ptr(), pointer);
    assert_eq!(source.bytes().len(), 4097);
}

#[test]
fn collection_young_floor_preserves_live_capacity_and_releases_dead_highwater() {
    let domain = Domain::new();
    for (live, kind, expected_capacity) in [
        (true, RegionSetCollectionKind::Full, 256),
        (false, RegionSetCollectionKind::Full, 7),
        (true, RegionSetCollectionKind::Minor, 256),
        (true, RegionSetCollectionKind::Hibernate, 2),
    ] {
        let mut owner = RegionSetOwner::build(
            &domain.lease,
            FreshB5Input {
                young: direct_input_with_capacity(2, 256, DirectStartShape::Cons),
                old: FreshDirectInput::empty(),
                resident_descriptors: Box::new([]),
                descriptor_capacity: 0,
            },
        )
        .unwrap();
        let mut roots = if live {
            vec![
                owner
                    .direct_execution_word_for_test(DirectSpace::Young, 0, DirectKind::Cons)
                    .unwrap(),
            ]
        } else {
            Vec::new()
        };
        let mut selected = None;
        owner
            .compact_stopped_roots_with_admitted_layout(
                &domain.lease,
                kind,
                &mut roots,
                None,
                |_| true,
                |facts| {
                    selected = Some(facts);
                    7
                },
            )
            .unwrap()
            .unwrap();
        let source = LiveB5Source::open(&owner).unwrap();
        assert_eq!(source.descriptor.young_capacity, expected_capacity);
        assert_eq!(
            selected.unwrap().destination_young_words,
            source.descriptor.young_len
        );
        if !live {
            assert_eq!(source.core.cold.capacity() - source.core.cold.len(), 0);
        }
    }
}

#[test]
fn empty_deferred_collection_retains_positive_floor_without_early_publication() {
    let domain = Domain::new();
    let mut owner = RegionSetOwner::build_empty(&domain.lease).unwrap();
    let before = owner_projection_state(&owner);
    let mut roots = [];
    reset_test_lifecycle();
    let deferred = owner
        .compact_stopped_roots_with_admitted_layout(
            &domain.lease,
            RegionSetCollectionKind::Full,
            &mut roots,
            None,
            |_| false,
            |_| panic!("refused header-only admission does not select geometry"),
        )
        .unwrap()
        .unwrap_err();
    assert_eq!(owner_projection_state(&owner), before);
    assert_eq!(test_lifecycle().allocation_attempts, 0);
    assert!(deferred.trace.is_none());
    owner
        .resume_deferred_collection_with_layout(&domain.lease, &mut roots, deferred, |facts| {
            assert_eq!(facts.destination_young_words, 0);
            31
        })
        .unwrap();
    assert_eq!(
        LiveB5Source::open(&owner)
            .unwrap()
            .descriptor
            .young_capacity,
        31
    );
    assert_eq!(test_lifecycle().relocation_commits, 1);
}

#[test]
fn collection_young_floor_faults_preserve_source_and_roots() {
    let domain = Domain::new();
    let owner = RegionSetOwner::build(&domain.lease, inhabited_input()).unwrap();
    let roots = [owner
        .direct_execution_word_for_test(DirectSpace::Young, 0, DirectKind::Boxed)
        .unwrap()];
    let before = owner_projection_state(&owner);
    for fault in [
        RelocationFaultPoint::BeforeAllocation,
        RelocationFaultPoint::BeforeCandidateValidation,
    ] {
        let prepared = owner.prepare_stopped_collection_with_admission(
            Some(&domain.lease),
            &roots,
            B5CollectionMode::Full,
            None,
            &RelocationFaultSelector::selected(fault),
            |_| true,
            |_| 1024,
        );
        assert!(prepared.is_err());
        assert_eq!(owner_projection_state(&owner), before);
        assert_eq!(
            roots[0],
            owner
                .direct_execution_word_for_test(DirectSpace::Young, 0, DirectKind::Boxed)
                .unwrap()
        );
    }
}

#[test]
fn collection_refusal_precedes_fallible_planner_buffers() {
    let domain = Domain::new();
    let owner = RegionSetOwner::build(&domain.lease, inhabited_input()).unwrap();
    let roots = [owner
        .direct_execution_word_for_test(DirectSpace::Young, 0, DirectKind::Boxed)
        .unwrap()];
    let before = owner_projection_state(&owner);
    let faults = RelocationFaultSelector::selected(RelocationFaultPoint::BeforeCollectionPlan);
    let mut reached_admission = false;
    reset_test_lifecycle();
    let attempt = owner
        .prepare_stopped_collection_with_admission(
            Some(&domain.lease),
            &roots,
            B5CollectionMode::Full,
            None,
            &faults,
            |_| {
                reached_admission = true;
                false
            },
            |_| panic!("refused admission does not select geometry"),
        )
        .expect("refusal does not allocate planner buffers");
    let PreparedB5CollectionAttempt::Deferred(mut trace) = attempt else {
        panic!("the original max-heap event precedes planning");
    };
    assert!(reached_admission);
    assert_eq!(test_lifecycle().allocation_attempts, 0);
    assert_eq!(owner_projection_state(&owner), before);
    let resumed = owner.finish_stopped_collection_trace(
        Some(&domain.lease),
        &roots,
        LiveB5Source::open(&owner).unwrap(),
        &mut trace,
        1024,
        None,
        &faults,
    );
    assert!(matches!(
        resumed,
        Err(B5RelocationRejection::Injected(
            RelocationFaultPoint::BeforeCollectionPlan
        ))
    ));
    assert_eq!(owner_projection_state(&owner), before);
    assert_eq!(test_lifecycle().allocation_attempts, 0);
}

fn literal_area_append_expected_bytes(
    source: &[u8],
    source_start: u64,
    source_bits: u64,
    tail: &[u8],
    tail_bits: u64,
) -> Vec<u8> {
    let result_bits = source_bits + tail_bits;
    let mut result = vec![0; usize::try_from(result_bits.div_ceil(8)).unwrap()];
    for result_bit in 0..result_bits {
        let (bytes, source_bit) = if result_bit < source_bits {
            (source, source_start + result_bit)
        } else {
            (tail, result_bit - source_bits)
        };
        let source_mask = 0x80_u8 >> u32::try_from(source_bit % 8).unwrap();
        if bytes[usize::try_from(source_bit / 8).unwrap()] & source_mask != 0 {
            let result_mask = 0x80_u8 >> u32::try_from(result_bit % 8).unwrap();
            result[usize::try_from(result_bit / 8).unwrap()] |= result_mask;
        }
    }
    result
}

#[test]
fn literal_area_binary_projection_and_active_append_preserve_exact_window() {
    for alias_bit_len in [2040, 2045] {
        check_literal_area_binary_projection_and_active_append(alias_bit_len);
    }
}

fn check_literal_area_binary_projection_and_active_append(alias_bit_len: u64) {
    let domain = Domain::new();
    let fragments = HamtFragmentDomain::new(&domain.vm);
    let proof = execution_word_proof();
    let segment = SegmentId::new(1).unwrap();
    let carrier_bytes: Arc<[u8]> = vec![0xb6, 0x6d]
        .into_iter()
        .cycle()
        .take(300)
        .collect::<Vec<_>>()
        .into();
    let carrier_pointer = carrier_bytes.as_ptr();
    let expected_carrier_bytes = carrier_bytes.to_vec();
    let carrier_weak = Arc::downgrade(&carrier_bytes);
    let binary_source = fragments
        .fragment_domain
        .begin_binary_source(BinaryStorage::ordinary(carrier_bytes.clone()))
        .map_err(|failure| failure.rejection)
        .unwrap();
    let mut manifest = fragments.fragment_domain.begin_manifest().unwrap();
    let lease_id = manifest
        .acquire(&binary_source, segment, WordOffset::new(4).unwrap())
        .unwrap();
    drop(binary_source);
    drop(carrier_bytes);

    // The alias object at word 5 selects an unaligned window in the carrier
    // at word 0. Inline, empty, and tuple roots cover the other append sources.
    let alias_bit_start = 3_u64;
    let (alias_kind, alias_shape) = if alias_bit_len.is_multiple_of(8) {
        (ObjectKind::Binary, FragmentObjectShape::Binary)
    } else {
        (ObjectKind::BitBinary, FragmentObjectShape::BitBinary)
    };
    let inline_bytes = [0x5a_u8; 64];
    let mut words = vec![
        proof.fragment_header(ObjectKind::Binary, 4).unwrap(),
        proof.fragment_bigint_limb(BINARY_WINDOW_LEASED),
        proof.fragment_bigint_limb(2400),
        proof.fragment_bigint_limb(0),
        proof.fragment_bigint_limb(u64::from(lease_id.get().get())),
        proof.fragment_header(alias_kind, 4).unwrap(),
        proof.fragment_bigint_limb(BINARY_WINDOW_ALIAS),
        proof.fragment_bigint_limb(alias_bit_len),
        proof.fragment_bigint_limb(alias_bit_start),
        proof.fragment_local(
            FragmentReferenceKind::Boxed,
            segment,
            WordOffset::new(0).unwrap(),
        ),
        proof.fragment_header(ObjectKind::Binary, 10).unwrap(),
        proof.fragment_bigint_limb(BINARY_WINDOW_INLINE),
        proof.fragment_bigint_limb(512),
    ];
    for bytes in inline_bytes.chunks_exact(8) {
        words.push(proof.fragment_bigint_limb(u64::from_be_bytes(bytes.try_into().unwrap())));
    }
    words.extend([
        proof.fragment_header(ObjectKind::Binary, 2).unwrap(),
        proof.fragment_bigint_limb(BINARY_WINDOW_INLINE),
        proof.fragment_bigint_limb(0),
        proof.fragment_header(ObjectKind::Tuple, 1).unwrap(),
        proof.fragment_small(37).unwrap(),
    ]);
    let structural = proof.structural_fragment_segment(
        segment,
        WordCount::new(26).unwrap(),
        words,
        vec![
            proof.fragment_object_start(WordOffset::new(0).unwrap(), FragmentObjectShape::Binary),
            proof.fragment_object_start(WordOffset::new(5).unwrap(), alias_shape),
            proof.fragment_object_start(WordOffset::new(10).unwrap(), FragmentObjectShape::Binary),
            proof.fragment_object_start(WordOffset::new(21).unwrap(), FragmentObjectShape::Binary),
            proof.fragment_object_start(WordOffset::new(24).unwrap(), FragmentObjectShape::Tuple),
        ],
    );
    let roots = [5, 10, 21, 24].map(|offset| {
        proof.fragment_root_location(
            FragmentRootShape::Boxed,
            segment,
            WordOffset::new(offset).unwrap(),
        )
    });
    let candidate = proof.fragment_storage_seal_candidate(vec![structural], roots.into());
    let (storage, _) = candidate.seal().unwrap().into_parts();
    let shared = fragments
        .fragment_domain
        .begin_local(storage, manifest.seal())
        .unwrap()
        .seal()
        .unwrap()
        .into_shared()
        .unwrap();
    let mut roots = shared.publish_roots().unwrap().into_roots();
    drop(shared);
    let alias_root = roots.remove(0);
    let inline_root = roots.remove(0);
    let empty_root = roots.remove(0);
    let tuple_root = roots.remove(0);
    let semantic = PersistentSemanticForest::from_module_literal_roots(
        vec![
            PersistentRoot::from_module_literal_fragment(alias_root.clone()),
            PersistentRoot::from_module_literal_fragment(inline_root.clone()),
            PersistentRoot::from_module_literal_fragment(empty_root.clone()),
            PersistentRoot::from_module_literal_fragment(tuple_root.clone()),
        ],
        &[],
    )
    .unwrap();
    let area_words =
        crate::execution_word::persistent_map_store::module_literal_area_words(&semantic)
            .unwrap()
            .unwrap();
    let root_words = (0..4)
        .map(|index| {
            crate::execution_word::persistent_map_store::module_literal_root_words(&semantic, index)
                .unwrap()
                .unwrap()
        })
        .collect::<Vec<_>>()
        .into_boxed_slice();
    let area = ResidentLiteralArea::from_roots(
        vec![
            alias_root.clone(),
            inline_root.clone(),
            empty_root.clone(),
            tuple_root.clone(),
        ],
        area_words,
        root_words,
    )
    .unwrap();
    area.enable_admission().unwrap();

    // The context is the only process root. Its source remains the original
    // literal for inline and leased windows through each collection kind.
    for (offset, expected_bits) in [(5, alias_bit_len), (10, 512)] {
        let mut match_owner = RegionSetOwner::build(
            &domain.lease,
            FreshB5Input {
                young: direct_input_with_capacity(0, 64, DirectStartShape::Vacant),
                old: FreshDirectInput::empty(),
                resident_descriptors: vec![Some(ResidentDescriptorInput::LiteralArea(
                    area.clone(),
                ))]
                .into_boxed_slice(),
                descriptor_capacity: 4,
            },
        )
        .unwrap();
        let word = ExecutionWord::external(ExternalKind::Boxed, 1, offset).unwrap();
        let mut source = match_owner
            .with_owner_term_ref(word, |term| {
                term.prepare_binary_match_source().unwrap().unwrap()
            })
            .unwrap();
        assert!(source.skip(3));
        let recipe = PreparedTermBuildPlan::build(1, |builder, roots| {
            let context = builder.binary_match_context_from_root(roots.get(0).unwrap(), &source)?;
            builder.select_result(context)
        })
        .unwrap();
        let plan = recipe
            .prepare_same_vm_process_term_build(
                |_| -> Result<AtomIndex, core::convert::Infallible> { unreachable!() },
                TermBuildRootMap::from_complete_inventory_ordinals(1, Box::new([0])).unwrap(),
            )
            .unwrap();
        let commit = match_owner
            .install_prepared_term_build(
                &domain.lease,
                Box::new([word]),
                RegionSetFragmentInstallVHeapBase::default(),
                plan,
            )
            .unwrap();
        let mut context = commit.exported_root;
        for mode in [
            B5CollectionMode::Minor,
            B5CollectionMode::Minor,
            B5CollectionMode::Full,
            B5CollectionMode::Hibernate,
        ] {
            let collected = match_owner
                .collect_stopped_for(&domain.lease, Box::new([context]), mode, None)
                .ok()
                .expect("literal-backed context survives collection");
            match_owner = collected.owner;
            context = collected.roots[0];
            let live = LiveB5Source::open_region_set_detach(&match_owner).unwrap();
            let DecodedExecutionWord::External(reference) = context.decode().unwrap() else {
                panic!("context descriptor")
            };
            let descriptor = live
                .project_match_context(reference.owner_slot() as usize - 1)
                .unwrap();
            assert!(matches!(
                descriptor.source.decode().unwrap(),
                DecodedExecutionWord::External(_)
            ));
            assert_eq!(
                match_owner
                    .scan_binary_vheap(&[context])
                    .unwrap()
                    .young_words,
                0
            );
            let observed = match_owner
                .with_owner_term_ref(context, |term| {
                    let snapshot = term.prepare_binary_match_source().unwrap().unwrap();
                    (term.binary_match_position().unwrap(), snapshot.bit_end)
                })
                .unwrap();
            assert_eq!(observed, (Some(3), expected_bits));
        }
        match_owner
            .with_owner_term_ref(context, |term| {
                term.with_scalar_binary_match_source(|view| {
                    let view = view.unwrap();
                    assert_eq!(view.bit_position, 3);
                    Ok(((), Some(4)))
                })
                .unwrap();
                assert_eq!(term.binary_match_position().unwrap(), Some(4));
            })
            .unwrap();
        match_owner.close();
    }
    drop(semantic);
    drop((alias_root, inline_root, empty_root, tuple_root, roots));

    let mut owner = RegionSetOwner::build(
        &domain.lease,
        FreshB5Input {
            young: direct_input_with_capacity(0, 64, DirectStartShape::Vacant),
            old: FreshDirectInput::empty(),
            resident_descriptors: vec![Some(ResidentDescriptorInput::LiteralArea(area.clone()))]
                .into_boxed_slice(),
            descriptor_capacity: 4,
        },
    )
    .unwrap();
    let alias_word = ExecutionWord::external(ExternalKind::Boxed, 1, 5).unwrap();
    let inline_word = ExecutionWord::external(ExternalKind::Boxed, 1, 10).unwrap();
    let empty_word = ExecutionWord::external(ExternalKind::Boxed, 1, 21).unwrap();
    let tuple_word = ExecutionWord::external(ExternalKind::Boxed, 1, 24).unwrap();
    let alias_binary_layout = owner
        .with_owner_term_ref(alias_word, |term| {
            (
                term.bitstring_is_inline(),
                term.bitstring_referenced_byte_size(),
            )
        })
        .unwrap();
    assert_eq!(alias_binary_layout, (Ok(Some(false)), Ok(Some(300))));
    let aligned_bytes = owner
        .with_owner_term_ref(alias_word, |term| term.copy_aligned_bitstring_bytes())
        .unwrap()
        .unwrap();
    let expected_bytes = alias_bit_len.is_multiple_of(8).then(|| {
        literal_area_append_expected_bytes(
            &expected_carrier_bytes,
            alias_bit_start,
            alias_bit_len,
            &[],
            0,
        )
    });
    assert_eq!(aligned_bytes, expected_bytes);
    let inline_binary_layout = owner
        .with_owner_term_ref(inline_word, |term| {
            (
                term.bitstring_is_inline(),
                term.bitstring_referenced_byte_size(),
            )
        })
        .unwrap();
    assert_eq!(inline_binary_layout, (Ok(Some(true)), Ok(Some(64))));
    let (alias_is_context, alias_position, alias_updated, context_source, mut alias_source) = owner
        .with_owner_term_ref(alias_word, |term| {
            (
                term.is_binary_match_context().unwrap(),
                term.binary_match_position().unwrap(),
                term.set_binary_match_position(1).unwrap(),
                term.prepare_match_context_source().unwrap(),
                term.prepare_binary_match_source().unwrap().unwrap(),
            )
        })
        .unwrap();
    assert!(!alias_is_context);
    assert_eq!(alias_position, Some(0));
    assert!(!alias_updated);
    assert!(context_source.is_none());
    assert_eq!(alias_source.bit_len, alias_bit_len);
    assert_eq!(alias_source.bit_position, 0);
    assert_eq!(alias_source.bit_end, alias_bit_len);
    assert!(!alias_source.root_alias_eligible);
    assert_eq!(alias_source.original_context_cursor, None);
    let PreparedResidentBinaryMatchBacking::Leased {
        descriptor: BinaryMatchLease::Owned(descriptor),
        bit_start,
    } = &alias_source.backing
    else {
        panic!("an area alias retains its exact leased carrier")
    };
    assert_eq!(*bit_start, alias_bit_start);
    assert_eq!(
        descriptor.owner.accessible_bytes().as_ptr(),
        carrier_pointer
    );

    let (inline_is_context, inline_position, inline_updated, inline_context, mut inline_source) =
        owner
            .with_owner_term_ref(inline_word, |term| {
                (
                    term.is_binary_match_context().unwrap(),
                    term.binary_match_position().unwrap(),
                    term.set_binary_match_position(1).unwrap(),
                    term.prepare_match_context_source().unwrap(),
                    term.prepare_binary_match_source().unwrap().unwrap(),
                )
            })
            .unwrap();
    assert!(!inline_is_context);
    assert_eq!(inline_position, Some(0));
    assert!(!inline_updated);
    assert!(inline_context.is_none());
    assert_eq!(inline_source.bit_len, 512);
    assert_eq!(inline_source.bit_position, 0);
    assert_eq!(inline_source.bit_end, 512);
    assert!(!inline_source.root_alias_eligible);
    assert_eq!(inline_source.original_context_cursor, None);
    let PreparedResidentBinaryMatchBacking::Inline(bytes) = &inline_source.backing else {
        panic!("a bounded literal-area binary is copied inline")
    };
    assert_eq!(bytes.bytes.as_slice(), &inline_bytes[..]);

    let publication = owner.root_scan_identity(&domain.lease).unwrap();
    let checked_empty = owner
        .install_active_writable_append(
            &domain.lease,
            Box::new([alias_word]),
            0,
            OwnedBitstringBytes::try_from_vec(Vec::new(), 0).unwrap(),
            RegionSetWritableAppendMode::Checked,
            RegionSetFragmentInstallVHeapBase::default(),
        )
        .unwrap();
    assert_eq!(checked_empty.exported_root, alias_word);
    assert!(checked_empty.rewritten_existing_roots.is_none());
    assert_eq!(checked_empty.copied_bits, 0);
    assert_eq!(checked_empty.allocation_words, 0);
    assert!(publication.same_publication(&owner.root_scan_identity(&domain.lease).unwrap()));

    let alias_tail = [0xd5, 0xa0];
    let alias_tail_bits = 11;
    let expected_alias = literal_area_append_expected_bytes(
        &expected_carrier_bytes,
        alias_bit_start,
        alias_bit_len,
        &alias_tail,
        alias_tail_bits,
    );
    let local_alias = owner
        .try_install_nonmoving_active_writable_append(
            &domain.lease,
            Box::new([alias_word]),
            0,
            OwnedBitstringBytes::try_from_vec(alias_tail.to_vec(), alias_tail_bits).unwrap(),
            RegionSetWritableAppendMode::Private,
            RegionSetFragmentInstallVHeapBase::default(),
        )
        .unwrap()
        .unwrap_or_else(|_| panic!("the literal-area prefix and fresh writer fit locally"));
    assert!(local_alias.rewritten_existing_roots.is_none());
    assert_eq!(local_alias.copied_bits, alias_bit_len);
    assert!(publication.same_publication(&owner.root_scan_identity(&domain.lease).unwrap()));
    let alias_state = active_writable_state(&owner, local_alias.exported_root);
    assert_eq!(alias_state.5, expected_alias);
    assert_eq!(local_alias.allocation_words, ERL_REFC_BITS_WORDS);
    assert_eq!(
        local_alias.replacement_young_binary_words,
        alias_state.4 / BEAM_WORD_BYTES
    );
    assert_eq!(local_alias.replacement_old_binary_words, 0);
    let unchanged_alias = owner
        .with_owner_term_ref(alias_word, |term| {
            let source = term.prepare_binary_match_source().unwrap().unwrap();
            (
                source.bit_len,
                source.backing_bit_start(),
                source.bytes().to_vec(),
            )
        })
        .unwrap();
    assert_eq!(unchanged_alias.0, alias_bit_len);
    assert_eq!(unchanged_alias.1, alias_bit_start);
    assert_eq!(unchanged_alias.2, expected_carrier_bytes);

    let inline_tail = [0xa5];
    let expected_inline =
        literal_area_append_expected_bytes(&inline_bytes, 0, 512, &inline_tail, 8);
    let local_inline = owner
        .try_install_nonmoving_active_writable_append(
            &domain.lease,
            Box::new([inline_word]),
            0,
            OwnedBitstringBytes::try_from_vec(inline_tail.to_vec(), 8).unwrap(),
            RegionSetWritableAppendMode::Checked,
            RegionSetFragmentInstallVHeapBase::default(),
        )
        .unwrap()
        .unwrap_or_else(|_| panic!("the inline literal-area prefix fits its writer tail"));
    assert!(local_inline.rewritten_existing_roots.is_none());
    let inline_state = active_writable_state(&owner, local_inline.exported_root);
    assert_eq!(inline_state.5, expected_inline);
    assert_eq!(local_inline.allocation_words, ERL_REFC_BITS_WORDS);
    assert_eq!(
        local_inline.replacement_young_binary_words,
        inline_state.4 / BEAM_WORD_BYTES
    );
    assert_eq!(local_inline.replacement_old_binary_words, 0);
    assert_eq!(
        owner
            .with_owner_term_ref(inline_word, |term| term.as_binary_bytes().unwrap())
            .unwrap(),
        Some(inline_bytes.to_vec())
    );

    let checked_empty_binary = owner
        .try_install_nonmoving_active_writable_append(
            &domain.lease,
            Box::new([empty_word]),
            0,
            OwnedBitstringBytes::try_from_vec(Vec::new(), 0).unwrap(),
            RegionSetWritableAppendMode::Checked,
            RegionSetFragmentInstallVHeapBase::default(),
        )
        .unwrap()
        .unwrap_or_else(|_| panic!("a checked empty append preserves an empty area binary"));
    assert_eq!(checked_empty_binary.exported_root, empty_word);
    assert_eq!(checked_empty_binary.allocation_words, 0);
    assert_eq!(checked_empty_binary.copied_bits, 0);

    let empty_tail = [0xa0];
    let local_empty = owner
        .try_install_nonmoving_active_writable_append(
            &domain.lease,
            Box::new([empty_word]),
            0,
            OwnedBitstringBytes::try_from_vec(empty_tail.to_vec(), 3).unwrap(),
            RegionSetWritableAppendMode::Private,
            RegionSetFragmentInstallVHeapBase::default(),
        )
        .unwrap()
        .unwrap_or_else(|_| panic!("an empty literal-area binary seeds a fresh writer"));
    let empty_state = owner
        .with_owner_term_ref(local_empty.exported_root, |term| {
            let source = term.prepare_binary_match_source().unwrap().unwrap();
            (source.bit_len, source.bytes().to_vec())
        })
        .unwrap();
    assert_eq!(empty_state, (3, empty_tail.to_vec()));
    assert_eq!(local_empty.allocation_words, ERL_REFC_BITS_WORDS);

    let failure = owner
        .install_active_writable_append(
            &domain.lease,
            Box::new([tuple_word]),
            0,
            OwnedBitstringBytes::try_from_vec(vec![0x80], 1).unwrap(),
            RegionSetWritableAppendMode::Checked,
            RegionSetFragmentInstallVHeapBase::default(),
        )
        .expect_err("a public tuple in a literal area remains a non-bitstring");
    assert_eq!(failure.existing_roots.as_ref(), &[tuple_word]);
    assert_eq!(failure.tail.bytes, vec![0x80]);
    assert_eq!(
        failure.rejection,
        RegionSetWritableAppendRejection::NotBitstring
    );
    assert!(publication.same_publication(&owner.root_scan_identity(&domain.lease).unwrap()));

    let mut moving_owner = RegionSetOwner::build(
        &domain.lease,
        FreshB5Input {
            young: direct_input_with_capacity(0, 0, DirectStartShape::Vacant),
            old: FreshDirectInput::empty(),
            resident_descriptors: vec![Some(ResidentDescriptorInput::LiteralArea(area.clone()))]
                .into_boxed_slice(),
            descriptor_capacity: 4,
        },
    )
    .unwrap();
    let moving = moving_owner
        .install_active_writable_append(
            &domain.lease,
            Box::new([alias_word, inline_word, empty_word, tuple_word]),
            0,
            OwnedBitstringBytes::try_from_vec(alias_tail.to_vec(), alias_tail_bits).unwrap(),
            RegionSetWritableAppendMode::Private,
            RegionSetFragmentInstallVHeapBase::default(),
        )
        .unwrap();
    let moved_roots = moving
        .rewritten_existing_roots
        .expect("a missing direct tail uses complete-root relocation");
    assert_eq!(moved_roots.len(), 4);
    let moving_state = active_writable_state(&moving_owner, moving.exported_root);
    assert_eq!(moving_state.5, expected_alias);
    assert_eq!(moving.allocation_words, ERL_REFC_BITS_WORDS);
    assert_eq!(
        moving.replacement_young_binary_words,
        moving_state.4 / BEAM_WORD_BYTES
    );
    assert_eq!(moving.replacement_old_binary_words, 0);
    assert_eq!(
        moving_owner
            .with_owner_term_ref(moved_roots[0], |term| {
                let source = term.prepare_binary_match_source().unwrap().unwrap();
                (
                    source.bit_len,
                    source.backing_bit_start(),
                    source.bytes().to_vec(),
                )
            })
            .unwrap(),
        (
            alias_bit_len,
            alias_bit_start,
            expected_carrier_bytes.clone()
        )
    );

    moving_owner.close();
    owner.close();
    drop(area);
    drop(fragments);
    assert!(carrier_weak.upgrade().is_some());
    assert!(matches!(
        alias_source.get_integer(8, ResidentBinaryMatchFlags::default()),
        Some(PreparedResidentBinaryMatchValue::Small(0xb3))
    ));
    assert!(matches!(
        inline_source.get_integer(8, ResidentBinaryMatchFlags::default()),
        Some(PreparedResidentBinaryMatchValue::Small(0x5a))
    ));
    drop(alias_source);
    assert!(carrier_weak.upgrade().is_none());
}

#[test]
fn active_binary_append_rejects_match_context_without_mutating_owner() {
    let domain = Domain::new();
    let BinaryGraphFixture { owner, roots, .. } = binary_graph_fixture(&domain);
    let mut owner = owner;
    let context = roots[2];
    let position = owner
        .with_owner_term_ref(context, |term| term.binary_match_position().unwrap())
        .unwrap();
    assert_eq!(position, Some(17));

    let publication = owner.root_scan_identity(&domain.lease).unwrap();
    let failure = owner
        .install_active_writable_append(
            &domain.lease,
            Box::new([context]),
            0,
            OwnedBitstringBytes::try_from_vec(vec![0x80], 1).unwrap(),
            RegionSetWritableAppendMode::Checked,
            RegionSetFragmentInstallVHeapBase::default(),
        )
        .expect_err("a match cursor is not an appendable binary root");
    assert_eq!(failure.existing_roots.as_ref(), &[context]);
    assert_eq!(failure.tail.bytes, vec![0x80]);
    assert_eq!(failure.tail.bit_len, 1);
    assert_eq!(
        failure.rejection,
        RegionSetWritableAppendRejection::NotBitstring
    );
    assert!(publication.same_publication(&owner.root_scan_identity(&domain.lease).unwrap()));
    assert_eq!(
        owner
            .with_owner_term_ref(context, |term| term.binary_match_position().unwrap())
            .unwrap(),
        position
    );
    owner.close();
}

#[test]
fn match_context_retains_its_source_after_original_root_dies() {
    for inline in [false, true] {
        let domain = Domain::new();
        let fixture = binary_graph_fixture_with_cold_capacity(&domain, 6);
        let mut owner = fixture.owner;
        let binary = owner
            .direct_execution_word_for_test(
                DirectSpace::Young,
                if inline {
                    fixture.young_inline_index
                } else {
                    fixture.young_binary_index
                },
                DirectKind::Boxed,
            )
            .unwrap();
        let mut roots = fixture.roots.into_vec();
        roots.push(binary);
        let ordinal = roots.len() - 1;
        let source = owner
            .with_owner_term_ref(binary, |term| {
                term.prepare_binary_match_source().unwrap().unwrap()
            })
            .unwrap();
        let inline_words = 2 + usize::try_from(source.bit_len.div_ceil(64)).unwrap();
        let plan = PreparedTermBuildCohortPlan::build(1, |builder, local| {
            let first = builder.binary_match_context_from_root(local.get(0).unwrap(), &source)?;
            let second = builder.binary_match_context_from_root(local.get(0).unwrap(), &source)?;
            builder.select_cohort_results(&[first, second])
        })
        .unwrap()
        .into_transaction_plan()
        .prepare_same_vm_process_term_build(
            |_| -> Result<AtomIndex, core::convert::Infallible> { unreachable!() },
            TermBuildRootMap::from_complete_inventory_ordinals(roots.len(), Box::new([ordinal]))
                .unwrap(),
        )
        .unwrap();
        let before = owner.heap_word_observation();
        let binary_base = owner.scan_binary_vheap(&roots).unwrap();
        let original_binary = binary;
        let commit = owner
            .install_prepared_term_build(
                &domain.lease,
                roots.into_boxed_slice(),
                RegionSetFragmentInstallVHeapBase {
                    young_binary_words: binary_base.young_words,
                    old_binary_words: binary_base.old_words,
                },
                plan,
            )
            .unwrap();
        {
            let original_binary = commit
                .rewritten_existing_roots
                .as_ref()
                .map_or(original_binary, |rewritten| rewritten[ordinal]);
            let source = LiveB5Source::open(&owner).unwrap();
            for context in commit.cohort_outputs.as_ref().unwrap().iter().copied() {
                let DecodedExecutionWord::External(context) = context.decode().unwrap() else {
                    panic!("the result is a match context");
                };
                let (_, _, record) = source
                    .record_pointer(context.owner_slot() as usize - 1)
                    .unwrap();
                let context_source = record.match_context().source;
                if inline {
                    assert_eq!(context_source, original_binary);
                } else {
                    let lease_slot = |word: ExecutionWord| {
                        let DecodedExecutionWord::Direct(reference) = word.decode().unwrap() else {
                            panic!("the binary source is direct");
                        };
                        let (space, index, _) = source
                            .direct_coordinate(reference, RelocationWordLocation::Root(0))
                            .unwrap();
                        let ObjectStorageControl::Header(header) =
                            source.word(space, index).unwrap().decode_control().unwrap()
                        else {
                            panic!("the binary source has a header");
                        };
                        let lease = source
                            .validate_binary_window(space, index, header)
                            .unwrap()
                            .lease
                            .unwrap();
                        (lease.slot_index, lease.slot_generation)
                    };
                    assert_eq!(lease_slot(context_source), lease_slot(original_binary));
                }
            }
        }
        // Keep only the context so collection must retain its actual source,
        // rather than relying on the original binary or fixture roots.
        roots = commit.cohort_outputs.unwrap().into_vec();
        assert_eq!(commit.allocation_words, 2 * ERL_SUB_BITS_WORDS);
        assert_eq!(
            owner.heap_word_observation().young_words,
            before.young_words + 2 * ERL_SUB_BITS_WORDS
        );

        for _ in 0..2 {
            owner
                .compact_stopped_roots(&domain.lease, RegionSetCollectionKind::Full, &mut roots)
                .unwrap();
            let DecodedExecutionWord::External(reference) = roots.last().unwrap().decode().unwrap()
            else {
                panic!("a match context remains a cold descriptor");
            };
            let source = LiveB5Source::open(&owner).unwrap();
            let (_, _, record) = source
                .record_pointer(reference.owner_slot() as usize - 1)
                .unwrap();
            let DecodedExecutionWord::Direct(backing) =
                record.match_context().source.decode().unwrap()
            else {
                panic!("the context retains its direct binary source");
            };
            let (space, index, _) = source
                .direct_coordinate(backing, RelocationWordLocation::Root(0))
                .unwrap();
            assert_eq!(
                source.word(space, index + 1).unwrap().raw(),
                if inline {
                    BINARY_WINDOW_INLINE
                } else {
                    BINARY_WINDOW_MATCH_BACKING
                }
            );
            let end = direct_object_end(&source, space, index).unwrap();
            assert_eq!(
                collection::direct_object_heap_words(&source, space, index, end).unwrap(),
                if inline { inline_words } else { 0 }
            );
            assert_eq!(
                owner.heap_word_observation().young_words,
                2 * ERL_SUB_BITS_WORDS + if inline { inline_words } else { 3 }
            );
            assert_heap_stock_matches_census(&owner);
        }
        owner.close();
    }
}

#[test]
fn b5_compact_binary_flags_and_full_fallback_preserve_exact_stock() {
    let bytes: Arc<[u8]> = Arc::from(vec![0x6b; 128]);
    let allocator = capture_allocator();
    for generation in [BinaryLeaseGeneration::Young, BinaryLeaseGeneration::Old] {
        for borrowed in [false, true] {
            for purpose in [
                BinaryLeasePurpose::Ordinary,
                BinaryLeasePurpose::TemporaryInline,
            ] {
                for settled in [false, true] {
                    let mut input = ResidentBinaryLeaseDescriptor::try_from_storage(
                        generation,
                        BinaryStorage::ordinary(Arc::clone(&bytes)),
                    )
                    .ok()
                    .unwrap();
                    input.borrowed_immutable = borrowed;
                    input.purpose = purpose;
                    let charge = if borrowed || purpose == BinaryLeasePurpose::TemporaryInline {
                        0
                    } else {
                        16
                    };
                    input.policy_credited_words = if settled { charge } else { 0 };
                    let mut record = ColdRecord::prepare(
                        ResidentDescriptorInput::BinaryLease(input),
                        &allocator,
                    )
                    .unwrap();
                    assert!(matches!(record, ColdRecord::BinaryLease(_)));
                    assert_eq!(record.boxed_requested_bytes(), 0);
                    assert!(record.binary_lease_mut().is_none());
                    let view = record.binary_lease();
                    view.validate_process_ownership().unwrap();
                    assert_eq!(view.owner().retained_byte_charge(), 128);
                    assert_eq!(view.generation(), generation);
                    assert_eq!(view.borrowed_immutable(), borrowed);
                    assert_eq!(view.purpose(), purpose);
                    assert_eq!(view.policy_charge_words(), charge);
                    assert_eq!(
                        view.policy_credited_words(),
                        if settled { charge } else { 0 }
                    );
                    for destination in [BinaryLeaseGeneration::Old, BinaryLeaseGeneration::Young] {
                        record.settle_binary_generation(destination);
                        let view = record.binary_lease();
                        assert_eq!(view.generation(), destination);
                        assert_eq!(view.borrowed_immutable(), borrowed);
                        assert_eq!(view.purpose(), purpose);
                        assert_eq!(view.policy_credited_words(), charge);
                        assert_eq!(view.owner().retained_byte_charge(), 128);
                    }
                    drop_cold_record(record);
                    assert_eq!(Arc::strong_count(&bytes), 1);
                }
            }
        }
    }
    for (epoch, active, credit) in [
        (1, true, 16),
        (1, false, 16),
        (0, false, 7),
        (0, false, usize::MAX),
    ] {
        let mut input = if active {
            ResidentBinaryLeaseDescriptor::try_active_writable(128).unwrap()
        } else {
            ResidentBinaryLeaseDescriptor::try_from_storage(
                BinaryLeaseGeneration::Young,
                BinaryStorage::ordinary(Arc::clone(&bytes)),
            )
            .ok()
            .unwrap()
        };
        input.writable_epoch = epoch;
        input.policy_credited_words = credit;
        let mut record =
            ColdRecord::prepare(ResidentDescriptorInput::BinaryLease(input), &allocator).unwrap();
        assert!(matches!(record, ColdRecord::WritableBinaryLease(_)));
        assert_eq!(
            record.boxed_requested_bytes(),
            size_of::<ResidentBinaryLeaseDescriptor>()
        );
        assert!(record.binary_lease_mut().is_some());
        let view = record.binary_lease();
        view.validate_process_ownership().unwrap();
        assert_eq!(view.writable_epoch(), epoch);
        assert_eq!(view.writable_active(), active);
        assert_eq!(view.policy_credited_words(), credit);
        record.settle_binary_generation(BinaryLeaseGeneration::Old);
        let view = record.binary_lease();
        assert_eq!(view.writable_epoch(), epoch);
        assert_eq!(view.writable_active(), active);
        assert_eq!(view.generation(), BinaryLeaseGeneration::Old);
        assert_eq!(view.policy_credited_words(), 16);
        drop_cold_record(record);
        assert_eq!(Arc::strong_count(&bytes), 1);
    }
}

#[test]
fn scratch_reset_retires_cold_payloads_and_retains_initialized_buffers() {
    let domain = Domain::new();
    let manifest_drops = Arc::new(AtomicUsize::new(0));
    let lease = panicking_native_binary_lease(Arc::clone(&manifest_drops));
    let young = FreshDirectInput {
        words: vec![
            ObjectStorageWord::header(ObjectKind::Tuple, 2).unwrap(),
            ObjectStorageWord::execution(nil_word()),
            ObjectStorageWord::execution(nil_word()),
        ]
        .into_boxed_slice(),
        starts: vec![
            DirectStartShape::Boxed,
            DirectStartShape::Interior,
            DirectStartShape::Interior,
        ]
        .into_boxed_slice(),
        capacity: 32,
    };
    let mut owner = RegionSetOwner::build(
        &domain.lease,
        FreshB5Input {
            young,
            old: FreshDirectInput {
                words: vec![
                    ObjectStorageWord::header(ObjectKind::Tuple, 1).unwrap(),
                    ObjectStorageWord::execution(nil_word()),
                ]
                .into_boxed_slice(),
                starts: vec![DirectStartShape::Boxed, DirectStartShape::Interior]
                    .into_boxed_slice(),
                capacity: 17,
            },
            resident_descriptors: vec![
                Some(native_resource_binary_descriptor(
                    BinaryLeaseGeneration::Young,
                    lease,
                )),
                Some(cold_integer(5)),
            ]
            .into_boxed_slice(),
            descriptor_capacity: 4,
        },
    )
    .unwrap();
    let core = owner.core.as_ref().unwrap();
    let words = core.young.words.as_ptr();
    let bytes = core.requested_bytes();
    let stamp = owner.root_scan_identity(&domain.lease).unwrap();
    assert_eq!(
        owner.reset_for_scratch_build(&domain.lease).unwrap(),
        (true, true)
    );
    assert_eq!(manifest_drops.load(Ordering::SeqCst), 1);
    let core = owner.core.as_ref().unwrap();
    core.validate_geometry().unwrap();
    for buffer in [&core.young, &core.old] {
        for index in 0..buffer.words.len() {
            assert_eq!(buffer.start(index).unwrap().shape, DirectStartShape::Vacant);
            assert!(matches!(
                buffer.word(index).unwrap().decode_control(),
                Ok(ObjectStorageControl::Uninitialized)
            ));
        }
    }
    assert_eq!(core.young.words.as_ptr(), words);
    assert!(core.requested_bytes() <= bytes);
    assert_eq!(core.descriptor.young_len, 0);
    assert_eq!(core.descriptor.cold_len, 0);
    assert_eq!(core.cold_occupied, 0);
    assert_eq!(
        core.heap_word_stock,
        RegionSetHeapWordObservation::default()
    );
    assert_eq!(core.physical_binary_stock, B5BinaryVHeapScan::default());
    assert!(!stamp.same_publication(&owner.root_scan_identity(&domain.lease).unwrap()));
    // A second reset neither drops the same payload again nor sees an incident.
    assert_eq!(
        owner.reset_for_scratch_build(&domain.lease).unwrap(),
        (true, false)
    );
    assert_eq!(manifest_drops.load(Ordering::SeqCst), 1);
}

#[test]
fn scratch_reset_rejects_foreign_lease_without_withdrawing_values() {
    let domain = Domain::new();
    let foreign = Domain::new();
    let mut owner = RegionSetOwner::new_empty(&domain.lease).unwrap();
    let before = owner_projection_state(&owner);
    assert_eq!(
        owner.reset_for_scratch_build(&foreign.lease),
        Err(TermDomainClockRejection::DomainMismatch)
    );
    assert_eq!(owner_projection_state(&owner), before);
}
