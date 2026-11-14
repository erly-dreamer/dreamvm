//! Young-only collection through real roots and original carrier receipts.

use super::*;

#[test]
fn deferred_minor_retarget_uses_full_binary_charge_and_survivor_age() {
    let domain = Domain::new();
    let bytes = vec![0xa5; 65];
    let (mut owner, writer, _) = active_writable_fixture(&domain, 4096, &bytes, 520);
    let mut roots = [writer];
    for _ in 0..2 {
        owner
            .compact_stopped_roots(&domain.lease, RegionSetCollectionKind::Minor, &mut roots)
            .unwrap();
    }
    assert!(
        owner
            .pin_writable_binary_for_match_context(roots[0])
            .unwrap()
    );
    let (old_credit, current_charge) = {
        let source = LiveB5Source::open(&owner).unwrap();
        let (_, _, record) = source.record_pointer(0).unwrap();
        let lease = record.binary_lease();
        (lease.policy_credited_words(), lease.policy_charge_words())
    };
    assert_ne!(old_credit, current_charge);
    let deferred = owner
        .compact_stopped_roots_with_admitted_layout_and_fragments(
            &domain.lease,
            RegionSetCollectionKind::Minor,
            &mut roots,
            Some(RegionSetCollectionRootSelection::Range(
                RegionSetCollectionRootRange::new(0, 1),
            )),
            &literal_area_scan::NoRetainedFragments,
            |_| false,
            |_| panic!("refusal precedes layout"),
        )
        .unwrap()
        .expect_err("the original Minor is deferred");
    let commit = owner
        .resume_deferred_collection_as(
            &domain.lease,
            &mut roots,
            deferred,
            RegionSetCollectionKind::Full,
            &literal_area_scan::NoRetainedFragments,
            None,
            |_| 0,
        )
        .unwrap();
    let excluded = commit.report.excluded;
    assert_eq!(excluded.old_binary_credited_words_before, old_credit);
    assert_eq!(excluded.young_binary_policy_words_after, current_charge);
    assert_eq!(excluded.old_binary_policy_words_after, 0);
    assert_eq!(
        excluded.young_survivor_words_after,
        excluded.young_heap_words_after
    );
    assert_eq!(excluded.old_heap_words_after, 0);
    owner.close();
}

fn prepare(
    plan: PreparedTermBuildPlan,
    root_count: usize,
    local_roots: Box<[usize]>,
) -> PreparedTermBuild {
    plan.prepare_same_vm_process_term_build(
        |atom| Ok::<_, core::convert::Infallible>(atom_registry::intern_atom(&atom)),
        TermBuildRootMap::from_complete_inventory_ordinals(root_count, local_roots).unwrap(),
    )
    .unwrap()
}

fn install(
    owner: &mut RegionSetOwner,
    domain: &Domain,
    roots: &mut Vec<ExecutionWord>,
    plan: PreparedTermBuild,
) -> RegionSetTermBuildCommit {
    let commit = owner
        .install_prepared_term_build(
            &domain.lease,
            roots.clone().into_boxed_slice(),
            RegionSetFragmentInstallVHeapBase::default(),
            plan,
        )
        .unwrap();
    if let Some(rewritten) = &commit.rewritten_existing_roots {
        *roots = rewritten.to_vec();
    }
    commit
}

fn fields(owner: &RegionSetOwner, root: ExecutionWord) -> Vec<ExecutionWord> {
    let count = owner
        .with_owner_term_ref(root, |term| term.tuple_arity().unwrap().unwrap())
        .unwrap();
    (0..count)
        .map(|index| {
            let mut child = ExecutionWord::nil();
            assert!(
                owner
                    .project_owner_tuple_element_into(root, index, &mut child)
                    .unwrap()
            );
            child
        })
        .collect()
}

fn collect(
    owner: &mut RegionSetOwner,
    domain: &Domain,
    roots: &mut [ExecutionWord],
    kind: RegionSetCollectionKind,
    selection: Option<RegionSetCollectionRootSelection<'_>>,
    spans: &dyn RegionSetRetainedFragmentSource,
) -> RegionSetCollectionCommit {
    owner
        .compact_stopped_roots_with_admitted_layout_and_fragments(
            &domain.lease,
            kind,
            roots,
            selection,
            spans,
            |_| true,
            |_| 0,
        )
        .unwrap()
        .unwrap()
}

#[test]
fn retained_deferred_magic_alias_and_minor_full_retry_keep_credit_unsettled() {
    for ordinary_alias in [false, true] {
        for retry_full in [false, true] {
            let domain = Domain::new();
            let mut owner = RegionSetOwner::build_empty(&domain.lease).unwrap();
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
            let plan = PreparedTermBuildPlan::build(0, |builder, _| {
                let root = builder.magic_reference(identity, payload)?;
                builder.select_result(root)
            })
            .unwrap();
            let built = install(
                &mut owner,
                &domain,
                &mut Vec::new(),
                prepare(plan, 0, Box::new([])).with_incoming_message_allocation(None),
            );
            let root = built.exported_root;
            let DecodedExecutionWord::External(reference) = root.decode().unwrap() else {
                panic!("magic shell is external");
            };
            let record =
                &mut owner.core.as_mut().unwrap().cold[reference.owner_slot() as usize - 1].record;
            let ColdRecord::MagicRef(magic) = record else {
                panic!("magic shell is resident")
            };
            magic.0.as_mut().unwrap().policy_settled = false;
            let mut roots = [
                if ordinary_alias {
                    root
                } else {
                    ExecutionWord::nil()
                },
                root,
            ];
            let spans = vec![built.fragment_span.unwrap()].into_boxed_slice();
            if retry_full {
                let deferred = owner
                    .compact_stopped_roots_with_admitted_layout_and_fragments(
                        &domain.lease,
                        RegionSetCollectionKind::Minor,
                        &mut roots,
                        None,
                        &spans,
                        |_| false,
                        |_| panic!("refusal precedes layout"),
                    )
                    .unwrap()
                    .expect_err("Minor admission is deferred");
                let commit = owner
                    .resume_deferred_collection_as(
                        &domain.lease,
                        &mut roots,
                        deferred,
                        RegionSetCollectionKind::Full,
                        &spans,
                        None,
                        |_| 0,
                    )
                    .unwrap();
                assert_eq!(commit.report.young_binary_policy_words, 0);
            } else {
                let placements = [
                    RegionSetHeapRootPlacement::Ordinary,
                    RegionSetHeapRootPlacement::OffHeap,
                ];
                let commit = collect(
                    &mut owner,
                    &domain,
                    &mut roots,
                    RegionSetCollectionKind::Minor,
                    Some(RegionSetCollectionRootSelection::Placements(&placements)),
                    &spans,
                );
                assert_eq!(commit.report.young_binary_policy_words, 0);
                assert_eq!(commit.report.excluded.young_binary_policy_words_after, 0);
            }
            let DecodedExecutionWord::External(reference) = roots[1].decode().unwrap() else {
                panic!("retained magic shell stays external");
            };
            let source = LiveB5Source::open(&owner).unwrap();
            assert_eq!(
                source
                    .record_pointer(reference.owner_slot() as usize - 1)
                    .unwrap()
                    .2
                    .magic_ref()
                    .policy_credited_words(),
                0
            );
            owner.close();
        }
    }
}

#[test]
fn young_minor_arbitrary_old_range_and_placements_remain_exact() {
    for placements_query in [false, true] {
        let domain = Domain::new();
        let mut owner = RegionSetOwner::build_empty(&domain.lease).unwrap();
        let plan = PreparedTermBuildPlan::build(0, |builder, _| {
            let nil = builder.nil()?;
            let value = builder.small(7)?;
            let shared = builder.cons(value, nil)?;
            let ordinary = builder.tuple(&[shared])?;
            let exclusive = builder.cons(value, shared)?;
            let garbage = builder.tuple(&[value])?;
            let root = builder.tuple(&[ordinary, exclusive, exclusive, garbage])?;
            builder.select_result(root)
        })
        .unwrap();
        let built = install(
            &mut owner,
            &domain,
            &mut Vec::new(),
            prepare(plan, 0, Box::new([])),
        );
        let mut roots = vec![built.exported_root];
        for _ in 0..2 {
            owner
                .compact_stopped_roots(&domain.lease, RegionSetCollectionKind::Minor, &mut roots)
                .unwrap();
        }
        // Promote through the real collector, then abandon the outer tuple
        // and one of its children. Their occupied Old stock must remain.
        roots = fields(&owner, roots[0]);
        roots.truncate(3);
        let original_roots = roots.clone();
        let source = LiveB5Source::open(&owner).unwrap();
        let old_pointer = source.core.old.words.as_ptr().addr();
        let old_words = source.core.old.words[..source.descriptor.old_len].to_vec();
        let original_stock = owner.heap_word_observation();
        assert_eq!(original_stock.old_words, 13);
        let placements = [
            RegionSetHeapRootPlacement::Ordinary,
            RegionSetHeapRootPlacement::OffHeap,
            RegionSetHeapRootPlacement::OffHeap,
        ];
        let selection = if placements_query {
            RegionSetCollectionRootSelection::Placements(&placements)
        } else {
            RegionSetCollectionRootSelection::Range(RegionSetCollectionRootRange::new(1, 2))
        };
        let before = owner_projection_state(&owner);
        let mut before_exclusion = None;
        let refused = owner
            .compact_stopped_roots_with_admitted_layout_and_fragments(
                &domain.lease,
                RegionSetCollectionKind::Minor,
                &mut roots,
                Some(selection),
                &literal_area_scan::NoRetainedFragments,
                |excluded| {
                    before_exclusion = Some(excluded);
                    false
                },
                |_| panic!("refusal precedes destination geometry"),
            )
            .unwrap();
        assert!(refused.is_err());
        drop(refused);
        assert_eq!(owner_projection_state(&owner), before);
        assert_eq!(roots, original_roots);
        let excluded = before_exclusion.unwrap();
        assert_eq!(excluded.old_heap_words_before, 2);
        assert_eq!(excluded.old_direct_words_before, 2);
        assert_eq!(excluded.young_heap_words_before, 0);
        for _ in 0..2 {
            let committed = collect(
                &mut owner,
                &domain,
                &mut roots,
                RegionSetCollectionKind::Minor,
                Some(selection),
                &literal_area_scan::NoRetainedFragments,
            );
            assert_eq!(committed.report.excluded, excluded);
            assert_eq!(roots, original_roots);
            assert_eq!(owner.heap_word_observation(), original_stock);
            let source = LiveB5Source::open(&owner).unwrap();
            assert_eq!(source.core.old.words.as_ptr().addr(), old_pointer);
            assert_eq!(
                &source.core.old.words[..source.descriptor.old_len],
                &old_words
            );
            assert!(source.core.young_cold_slots.is_empty());
        }
        // Full can now reclaim the abandoned Old tuple and garbage, while
        // retaining the ordinary/shared graph and the selected exclusive cons.
        collect(
            &mut owner,
            &domain,
            &mut roots,
            RegionSetCollectionKind::Full,
            Some(selection),
            &literal_area_scan::NoRetainedFragments,
        );
        assert_eq!(owner.heap_word_observation().old_words, 0);
        assert_eq!(owner.heap_word_observation().young_words, 6);
        owner.close();
    }
}

#[test]
fn young_minor_fragment_receipt_does_not_certify_an_old_descendant() {
    for ordinary_alias in [false, true] {
        let domain = Domain::new();
        let mut owner = RegionSetOwner::build_empty(&domain.lease).unwrap();
        let plan = PreparedTermBuildPlan::build(0, |builder, _| {
            let value = builder.small(7)?;
            let old = builder.tuple(&[value])?;
            builder.select_result(old)
        })
        .unwrap();
        let built = install(
            &mut owner,
            &domain,
            &mut Vec::new(),
            prepare(plan, 0, Box::new([])),
        );
        let mut roots = vec![built.exported_root];
        for _ in 0..2 {
            owner
                .compact_stopped_roots(&domain.lease, RegionSetCollectionKind::Minor, &mut roots)
                .unwrap();
        }
        // The public builder can wrap an existing resident root in a Fresh
        // message allocation. Its genuine span does not prove Young closure.
        let plan = PreparedTermBuildPlan::build(1, |builder, input| {
            let old = builder.existing(input.first().unwrap())?;
            let payload = builder.tuple(&[old])?;
            builder.select_result(payload)
        })
        .unwrap();
        let built = install(
            &mut owner,
            &domain,
            &mut roots,
            prepare(plan, 1, Box::new([0])).with_incoming_message_allocation(None),
        );
        let old_root = roots[0];
        let mut roots = [
            if ordinary_alias {
                old_root
            } else {
                ExecutionWord::nil()
            },
            built.exported_root,
        ];
        let mut spans: Box<[RegionSetLiteralAreaFragmentSpan]> =
            vec![built.fragment_span.unwrap()].into_boxed_slice();
        let placements = [
            RegionSetHeapRootPlacement::Ordinary,
            RegionSetHeapRootPlacement::OffHeap,
        ];
        for _ in 0..2 {
            let committed = collect(
                &mut owner,
                &domain,
                &mut roots,
                RegionSetCollectionKind::Minor,
                Some(RegionSetCollectionRootSelection::Placements(&placements)),
                &spans,
            );
            assert_eq!(
                committed.report.excluded.old_heap_words_before,
                if ordinary_alias { 0 } else { 2 }
            );
            assert_eq!(
                committed.report.excluded.old_heap_words_after,
                if ordinary_alias { 0 } else { 2 }
            );
            assert_eq!(committed.report.excluded.young_fragment_words_before, 2);
            assert_eq!(committed.report.excluded.young_survivor_words_after, 0);
            assert_eq!(fields(&owner, roots[1]), [old_root]);
            spans = committed.retained_fragment_spans;
        }
        owner.close();
    }
}

// Private fixed-geometry attribution, not an ordinary CLI benchmark.
#[test]
#[ignore = "fixed-geometry Minor capacity attribution"]
fn measure_minor_young_capacity() {
    use std::time::{Duration, Instant};

    fn parameter(name: &str, default: usize) -> usize {
        std::env::var(name)
            .map(|value| value.parse().expect("valid numeric workload parameter"))
            .unwrap_or(default)
    }

    fn content_digest(
        owner: &RegionSetOwner,
        roots: &[ExecutionWord],
        old_words: usize,
        live: usize,
    ) -> usize {
        let mut current = roots[0];
        let mut digest = 0usize;
        for index in 0..old_words / 2 {
            let (head, tail) = owner
                .with_owner_term_ref(current, |term| {
                    term.with_cons(|head, tail| (head.as_small(), tail.word))
                        .unwrap()
                        .unwrap()
                })
                .unwrap();
            assert_eq!(head, Some(index as i64));
            digest = digest.wrapping_add(index + 1);
            current = tail;
        }
        assert_eq!(current, ExecutionWord::nil());
        if live != 0 {
            owner
                .with_owner_term_ref(roots[1], |tuple| {
                    assert_eq!(tuple.tuple_arity().unwrap(), Some(live - 1));
                    for index in 0..live - 1 {
                        assert_eq!(
                            tuple
                                .with_tuple_element(index, |field| field.as_small())
                                .unwrap(),
                            Some(Some(7))
                        );
                        digest = digest.wrapping_add(7);
                    }
                })
                .unwrap();
        }
        digest
    }

    let case = std::env::var("DREAMVM_MINOR_CAPACITY_CASE").unwrap_or_else(|_| "empty".into());
    let young_capacity = parameter("DREAMVM_MINOR_YOUNG_CAPACITY", 4096);
    let old_capacity = parameter("DREAMVM_MINOR_OLD_CAPACITY", 4096);
    let old_words = parameter("DREAMVM_MINOR_OLD_WORDS", 2);
    let young_used = parameter(
        "DREAMVM_MINOR_YOUNG_USED",
        if case == "empty" { 0 } else { 256 },
    );
    let young_live = parameter(
        "DREAMVM_MINOR_YOUNG_LIVE",
        if case == "empty" { 0 } else { 128 },
    );
    let rounds = parameter("DREAMVM_MINOR_ROUNDS", 16);
    assert!(matches!(case.as_str(), "empty" | "fresh" | "survivor"));
    assert!(old_words >= 2 && old_words.is_multiple_of(2));
    assert!(young_capacity <= 1_048_576 && old_capacity <= 1_048_576 && rounds <= 1024);
    assert!(young_used <= young_capacity && young_live <= young_used);
    assert!(if case == "empty" {
        young_used == 0 && young_live == 0
    } else {
        young_live >= 2
    });
    let dead = young_used - young_live;
    assert!(dead == 0 || dead >= 2);
    assert!(
        old_words
            .checked_add(young_used)
            .is_some_and(|n| n <= old_capacity)
    );
    let owner_count = if case == "empty" { 1 } else { rounds.max(1) };
    assert!(
        young_capacity
            .checked_add(old_capacity)
            .and_then(|n| n.checked_mul(owner_count))
            .is_some_and(|n| n <= 8_388_608)
    );
    assert!(
        old_words
            .checked_add(young_live)
            .and_then(|n| n.checked_mul(rounds))
            .is_some_and(|n| n <= 8_388_608)
    );

    let domain = Domain::new();
    let setup = Instant::now();
    let mut owners = Vec::with_capacity(owner_count);
    for _ in 0..owner_count {
        let mut young =
            direct_input_with_capacity(young_live, young_capacity, DirectStartShape::Boxed);
        if young_live != 0 {
            let mut words = young.words.into_vec();
            for word in &mut words[1..] {
                *word = ObjectStorageWord::execution(ExecutionWord::small(7).unwrap());
            }
            young.words = words.into_boxed_slice();
        }
        if case == "fresh" && dead != 0 {
            let mut object =
                vec![ObjectStorageWord::header(ObjectKind::Tuple, (dead - 1) as u64).unwrap()];
            object.resize(
                dead,
                ObjectStorageWord::execution(ExecutionWord::small(8).unwrap()),
            );
            append_direct_object(&mut young, object);
        }
        let old = direct_input_with_capacity(old_words, old_capacity, DirectStartShape::Cons);
        let mut owner = RegionSetOwner::build(
            &domain.lease,
            FreshB5Input {
                young,
                old,
                resident_descriptors: Box::new([]),
                descriptor_capacity: 0,
            },
        )
        .unwrap();
        for index in 0..old_words / 2 {
            let tail = if index + 1 == old_words / 2 {
                ExecutionWord::nil()
            } else {
                owner
                    .direct_execution_word_for_test(
                        DirectSpace::Old,
                        (index + 1) * 2,
                        DirectKind::Cons,
                    )
                    .unwrap()
            };
            owner
                .overwrite_direct_execution_for_test(
                    DirectSpace::Old,
                    index * 2,
                    ExecutionWord::small(index as i64).unwrap(),
                )
                .unwrap();
            owner
                .overwrite_direct_execution_for_test(DirectSpace::Old, index * 2 + 1, tail)
                .unwrap();
        }
        let old_root = owner
            .direct_execution_word_for_test(DirectSpace::Old, 0, DirectKind::Cons)
            .unwrap();
        let mut roots = vec![old_root];
        if young_live != 0 {
            roots.push(
                owner
                    .direct_execution_word_for_test(DirectSpace::Young, 0, DirectKind::Boxed)
                    .unwrap(),
            );
        }
        if case == "survivor" {
            owner
                .compact_stopped_roots(&domain.lease, RegionSetCollectionKind::Minor, &mut roots)
                .unwrap();
            if dead != 0 {
                let plan = PreparedTermBuildPlan::build(0, |builder, _| {
                    let value = builder.small(8)?;
                    let tuple = builder.tuple(&vec![value; dead - 1])?;
                    builder.select_result(tuple)
                })
                .unwrap();
                install(
                    &mut owner,
                    &domain,
                    &mut roots,
                    prepare(plan, 0, Box::new([])),
                );
            }
        }
        let source = LiveB5Source::open(&owner).unwrap();
        assert_eq!(
            (
                source.descriptor.young_capacity,
                source.descriptor.young_len
            ),
            (young_capacity, young_used)
        );
        assert_eq!(
            source.descriptor.young_survivor_words,
            if case == "survivor" { young_live } else { 0 }
        );
        assert_eq!(
            (source.descriptor.old_capacity, source.descriptor.old_len),
            (old_capacity, old_words)
        );
        assert_eq!(
            (source.descriptor.cold_len, source.descriptor.cold_capacity),
            (0, 0)
        );
        assert_eq!(roots.len(), if young_live == 0 { 1 } else { 2 });
        let old_address = source.core.old.words.as_ptr().addr();
        let original_digest = content_digest(&owner, &roots, old_words, young_live);
        owners.push((owner, roots, old_address, original_digest));
    }
    let setup_wall = setup.elapsed();
    let mut collection_wall = Duration::ZERO;
    let mut digest = 0usize;
    for round in 0..rounds {
        let index = if case == "empty" { 0 } else { round };
        let (owner, roots, old_address, original_digest) = &mut owners[index];
        let start = Instant::now();
        let commit = owner
            .compact_stopped_roots(&domain.lease, RegionSetCollectionKind::Minor, roots)
            .unwrap();
        collection_wall += start.elapsed();
        assert!(!commit.retirement_incident);
        assert_eq!(commit.report.reachable_young_words, young_live);
        assert_eq!(commit.report.reachable_old_words, old_words);
        assert_eq!(commit.report.roots_rewritten, roots.len());
        let source = LiveB5Source::open(owner).unwrap();
        assert_eq!(source.descriptor.young_capacity, young_capacity);
        assert_eq!(source.descriptor.old_capacity, old_capacity);
        assert_eq!(source.core.old.words.as_ptr().addr(), *old_address);
        let promoted = if case == "survivor" { young_live } else { 0 };
        assert_eq!(source.descriptor.old_len, old_words + promoted);
        assert_eq!(source.descriptor.young_len, young_live - promoted);
        assert_eq!(
            source.descriptor.young_survivor_words,
            young_live - promoted
        );
        assert_eq!(source.descriptor.cold_len, 0);
        assert_eq!(
            roots[0],
            owner
                .direct_execution_word_for_test(DirectSpace::Old, 0, DirectKind::Cons)
                .unwrap()
        );
        if young_live != 0 {
            let DecodedExecutionWord::Direct(reference) = roots[1].decode().unwrap() else {
                panic!("the live tuple remains direct");
            };
            let (space, _, kind) = source
                .direct_coordinate(reference, RelocationWordLocation::Root(1))
                .unwrap();
            assert_eq!(
                space,
                if case == "survivor" {
                    DirectSpace::Old
                } else {
                    DirectSpace::Young
                }
            );
            assert_eq!(kind, DirectKind::Boxed);
        }
        let actual_digest = content_digest(owner, roots, old_words, young_live);
        assert_eq!(actual_digest, *original_digest);
        digest = digest.wrapping_add(actual_digest);
    }
    println!(
        "minor_capacity case={case} rounds={rounds} owners={owner_count} young_capacity={young_capacity} young_used={young_used} young_live={young_live} young_survivors={} old_capacity={old_capacity} old_live={old_words} cold=0 roots={} work_digest={digest}",
        if case == "survivor" { young_live } else { 0 },
        roots_per_case(young_live)
    );
    eprintln!(
        "minor_capacity_wall_ns setup={} collection={} (per-call clock included)",
        setup_wall.as_nanos(),
        collection_wall.as_nanos()
    );
    for (owner, _, _, _) in owners {
        owner.close();
    }
}

fn roots_per_case(young_live: usize) -> usize {
    if young_live == 0 { 1 } else { 2 }
}

#[test]
fn minor_retains_young_backing_clears_odd_tail_and_grows_when_required() {
    let domain = Domain::new();
    let mut young = direct_input_with_capacity(3, 16, DirectStartShape::Boxed);
    append_direct_object(
        &mut young,
        [
            ObjectStorageWord::header(ObjectKind::Tuple, 1).unwrap(),
            ObjectStorageWord::execution(ExecutionWord::small(9).unwrap()),
        ],
    );
    let owner = RegionSetOwner::build(
        &domain.lease,
        FreshB5Input {
            young,
            old: FreshDirectInput::empty(),
            resident_descriptors: Box::new([]),
            descriptor_capacity: 0,
        },
    )
    .unwrap();
    let root = owner
        .direct_execution_word_for_test(DirectSpace::Young, 0, DirectKind::Boxed)
        .unwrap();
    let before = owner_projection_state(&owner);
    let before_identity = owner.root_scan_identity(&domain.lease).unwrap();
    let failed = owner
        .collect_stopped_inner(
            Some(&domain.lease),
            Box::new([root]),
            B5CollectionMode::Minor,
            None,
            RelocationFaultSelector::selected(RelocationFaultPoint::BeforeSwap),
        )
        .err()
        .expect("the selected prepublication fault refuses");
    assert_eq!(failed.roots.as_ref(), &[root]);
    assert_eq!(owner_projection_state(&failed.owner), before);
    let mut owner = failed.owner;
    let mut roots = vec![root];
    let owner_allocations = test_lifecycle().allocation_attempts;
    let commit = owner
        .compact_stopped_roots(&domain.lease, RegionSetCollectionKind::Minor, &mut roots)
        .unwrap();
    assert_eq!(test_lifecycle().allocation_attempts, owner_allocations);
    assert_eq!(commit.report.reachable_young_words, 3);
    assert!(!before_identity.same_publication(&owner.root_scan_identity(&domain.lease).unwrap()));
    let source = LiveB5Source::open(&owner).unwrap();
    assert_eq!(
        source.core.young.words.as_ptr().addr(),
        before.backing_identity.1
    );
    assert_eq!(source.descriptor.young_len, 3);
    assert_eq!(source.descriptor.old_capacity, 0);
    assert_eq!(
        source.start(DirectSpace::Young, 2).unwrap(),
        DirectStartShape::Interior
    );
    for index in 3..5 {
        assert_eq!(
            source.start(DirectSpace::Young, index).unwrap(),
            DirectStartShape::Vacant
        );
        assert_eq!(
            source.word(DirectSpace::Young, index).unwrap(),
            ObjectStorageWord::uninitialized()
        );
    }
    let plan = PreparedTermBuildPlan::build(0, |builder, _| {
        let value = builder.small(13)?;
        let tuple = builder.tuple(&[value])?;
        builder.select_result(tuple)
    })
    .unwrap();
    let appended = install(
        &mut owner,
        &domain,
        &mut roots,
        prepare(plan, 0, Box::new([])),
    );
    roots.push(appended.exported_root);
    let source = LiveB5Source::open(&owner).unwrap();
    assert_eq!(
        source.core.young.words.as_ptr().addr(),
        before.backing_identity.1
    );
    assert_eq!(
        source.start(DirectSpace::Young, 2).unwrap(),
        DirectStartShape::Interior
    );
    assert_eq!(
        source.start(DirectSpace::Young, 3).unwrap(),
        DirectStartShape::Boxed
    );
    assert_eq!(
        source.start(DirectSpace::Young, 4).unwrap(),
        DirectStartShape::Interior
    );
    owner
        .compact_stopped_roots(&domain.lease, RegionSetCollectionKind::Minor, &mut roots)
        .unwrap();
    let source = LiveB5Source::open(&owner).unwrap();
    assert_eq!(
        source.core.young.words.as_ptr().addr(),
        before.backing_identity.1
    );
    assert_eq!(source.descriptor.old_len, 3);
    assert!(source.descriptor.old_capacity >= 3);
    assert_eq!(source.descriptor.young_len, 2);
    assert_eq!(
        owner
            .with_owner_term_ref(roots[1], |tuple| tuple
                .with_tuple_element(0, |field| field.as_small())
                .unwrap())
            .unwrap(),
        Some(Some(13))
    );
    owner
        .compact_stopped_roots_with_admitted_layout(
            &domain.lease,
            RegionSetCollectionKind::Minor,
            &mut roots,
            None,
            |_| true,
            |_| 32,
        )
        .unwrap()
        .unwrap();
    let source = LiveB5Source::open(&owner).unwrap();
    assert_eq!(source.descriptor.young_capacity, 32);
    assert_eq!(source.descriptor.old_len, 5);
    assert!(source.descriptor.old_capacity >= 5);
    assert_ne!(
        source.core.young.words.as_ptr().addr(),
        before.backing_identity.1
    );
    assert_eq!(
        owner
            .with_owner_term_ref(roots[1], |tuple| tuple
                .with_tuple_element(0, |field| field.as_small())
                .unwrap())
            .unwrap(),
        Some(Some(13))
    );
    owner.close();
}

#[test]
fn retained_young_minor_reorders_interleaved_fragment_and_refreshes_receipt() {
    let domain = Domain::new();
    let mut owner = RegionSetOwner::build(
        &domain.lease,
        FreshB5Input {
            young: direct_input_with_capacity(0, 64, DirectStartShape::Boxed),
            old: FreshDirectInput::empty(),
            resident_descriptors: Box::new([]),
            descriptor_capacity: 0,
        },
    )
    .unwrap();
    let make = |value| {
        PreparedTermBuildPlan::build(0, |builder, _| {
            let value = builder.small(value)?;
            let tuple = builder.tuple(&[value])?;
            builder.select_result(tuple)
        })
        .unwrap()
    };
    let mut roots = Vec::new();
    let fragment = install(
        &mut owner,
        &domain,
        &mut roots,
        prepare(make(7), 0, Box::new([])).with_incoming_message_allocation(None),
    );
    roots.push(fragment.exported_root);
    let original_span = fragment.fragment_span.unwrap();
    let ordinary = install(
        &mut owner,
        &domain,
        &mut roots,
        prepare(make(9), 0, Box::new([])),
    );
    roots.push(ordinary.exported_root);
    let before = LiveB5Source::open(&owner).unwrap();
    let original_address = before.core.young.words.as_ptr().addr();
    let coordinate = |source: &LiveB5Source<'_>, word: ExecutionWord| {
        let DecodedExecutionWord::Direct(reference) = word.decode().unwrap() else {
            panic!("tuple is direct")
        };
        source
            .direct_coordinate(reference, RelocationWordLocation::Root(0))
            .unwrap()
            .1
    };
    assert_eq!(
        (coordinate(&before, roots[0]), coordinate(&before, roots[1])),
        (0, 2)
    );
    let spans = vec![original_span].into_boxed_slice();
    let placements = [
        RegionSetHeapRootPlacement::OffHeap,
        RegionSetHeapRootPlacement::Ordinary,
    ];
    let commit = collect(
        &mut owner,
        &domain,
        &mut roots,
        RegionSetCollectionKind::Minor,
        Some(RegionSetCollectionRootSelection::Placements(&placements)),
        &spans,
    );
    let source = LiveB5Source::open(&owner).unwrap();
    assert_eq!(source.core.young.words.as_ptr().addr(), original_address);
    assert_eq!(
        (coordinate(&source, roots[0]), coordinate(&source, roots[1])),
        (2, 0)
    );
    for (root, expected) in roots.iter().copied().zip([7, 9]) {
        assert_eq!(
            owner
                .with_owner_term_ref(root, |tuple| tuple
                    .with_tuple_element(0, |field| field.as_small())
                    .unwrap())
                .unwrap(),
            Some(Some(expected))
        );
    }
    assert!(
        literal_area_scan::visit_fragment_allocations(
            &source,
            &spans[0],
            |error| error,
            |_| Ok(())
        )
        .is_err()
    );
    literal_area_scan::visit_fragment_allocations(
        &source,
        &commit.retained_fragment_spans[0],
        |error| error,
        |_| Ok(()),
    )
    .unwrap();
    owner.close();
}

#[test]
fn retained_young_minor_rewrites_cold_child_through_promotion() {
    let domain = Domain::new();
    let mut owner = RegionSetOwner::build(
        &domain.lease,
        FreshB5Input {
            young: direct_input_with_capacity(3, 16, DirectStartShape::Boxed),
            old: FreshDirectInput::empty(),
            resident_descriptors: Box::new([Some(native_record(2))]),
            descriptor_capacity: 1,
        },
    )
    .unwrap();
    let child = owner
        .direct_execution_word_for_test(DirectSpace::Young, 0, DirectKind::Boxed)
        .unwrap();
    owner
        .overwrite_descriptor_child_for_test(NonZeroU32::new(1).unwrap(), 0, child)
        .unwrap();
    let mut roots = [external_word(1)];
    let address = LiveB5Source::open(&owner)
        .unwrap()
        .core
        .young
        .words
        .as_ptr()
        .addr();
    for expected_space in [DirectSpace::Young, DirectSpace::Old] {
        owner
            .compact_stopped_roots(&domain.lease, RegionSetCollectionKind::Minor, &mut roots)
            .unwrap();
        let source = LiveB5Source::open(&owner).unwrap();
        assert_eq!(source.core.young.words.as_ptr().addr(), address);
        let (_, _, record) = source.record_pointer(0).unwrap();
        let ColdRecord::NativeRecord(record) = record else {
            panic!("the cold owner remains the original family")
        };
        let child = record.children.slots[0];
        let DecodedExecutionWord::Direct(reference) = child.decode().unwrap() else {
            panic!("the cold child remains direct")
        };
        assert_eq!(
            source
                .direct_coordinate(reference, RelocationWordLocation::Root(0))
                .unwrap()
                .0,
            expected_space
        );
        assert_eq!(
            owner
                .with_owner_term_ref(child, |tuple| tuple.tuple_arity().unwrap())
                .unwrap(),
            Some(2)
        );
    }
    owner.close();
}

#[test]
fn retained_young_minor_clears_all_dead_odd_prefix() {
    let domain = Domain::new();
    let mut owner = RegionSetOwner::build(
        &domain.lease,
        FreshB5Input {
            young: direct_input_with_capacity(3, 16, DirectStartShape::Boxed),
            old: FreshDirectInput::empty(),
            resident_descriptors: Box::new([]),
            descriptor_capacity: 0,
        },
    )
    .unwrap();
    let address = LiveB5Source::open(&owner)
        .unwrap()
        .core
        .young
        .words
        .as_ptr()
        .addr();
    let mut roots = [ExecutionWord::nil()];
    owner
        .compact_stopped_roots(&domain.lease, RegionSetCollectionKind::Minor, &mut roots)
        .unwrap();
    let source = LiveB5Source::open(&owner).unwrap();
    assert_eq!(source.core.young.words.as_ptr().addr(), address);
    assert_eq!(source.descriptor.young_len, 0);
    for index in 0..3 {
        assert_eq!(
            source.start(DirectSpace::Young, index).unwrap(),
            DirectStartShape::Vacant
        );
        assert_eq!(
            source.word(DirectSpace::Young, index).unwrap(),
            ObjectStorageWord::uninitialized()
        );
    }
    owner.close();
}

#[test]
fn full_young_minor_replaces_then_retains_after_promotion() {
    let domain = Domain::new();
    let mut owner = RegionSetOwner::build(
        &domain.lease,
        FreshB5Input {
            young: direct_input_with_capacity(3, 3, DirectStartShape::Boxed),
            old: FreshDirectInput::empty(),
            resident_descriptors: Box::new([]),
            descriptor_capacity: 0,
        },
    )
    .unwrap();
    owner
        .overwrite_direct_execution_for_test(
            DirectSpace::Young,
            1,
            ExecutionWord::small(41).unwrap(),
        )
        .unwrap();
    let root = owner
        .direct_execution_word_for_test(DirectSpace::Young, 0, DirectKind::Boxed)
        .unwrap();
    let mut roots = [root, root];
    let source = LiveB5Source::open(&owner).unwrap();
    let initial_address = source.core.young.words.as_ptr().addr();
    let initial_identity = owner.root_scan_identity(&domain.lease).unwrap();
    let initial_layout = source.core.layout_generation;
    owner
        .compact_stopped_roots(&domain.lease, RegionSetCollectionKind::Minor, &mut roots)
        .unwrap();
    let source = LiveB5Source::open(&owner).unwrap();
    let replacement_address = source.core.young.words.as_ptr().addr();
    assert_ne!(replacement_address, initial_address);
    assert_eq!(
        (
            source.descriptor.young_len,
            source.descriptor.young_capacity
        ),
        (3, 3)
    );
    assert_ne!(source.core.layout_generation, initial_layout);
    assert!(!initial_identity.same_publication(&owner.root_scan_identity(&domain.lease).unwrap()));
    assert_eq!(roots[0], roots[1]);
    assert_eq!(
        owner
            .with_owner_term_ref(roots[0], |tuple| tuple
                .with_tuple_element(0, |value| value.as_small())
                .unwrap())
            .unwrap(),
        Some(Some(41))
    );
    let identity = owner.root_scan_identity(&domain.lease).unwrap();
    let layout = source.core.layout_generation;
    owner
        .compact_stopped_roots(&domain.lease, RegionSetCollectionKind::Minor, &mut roots)
        .unwrap();
    let source = LiveB5Source::open(&owner).unwrap();
    assert_eq!(source.core.young.words.as_ptr().addr(), replacement_address);
    assert_eq!(
        (
            source.descriptor.young_len,
            source.descriptor.young_capacity,
            source.descriptor.old_len
        ),
        (0, 3, 3)
    );
    assert_ne!(source.core.layout_generation, layout);
    assert!(!identity.same_publication(&owner.root_scan_identity(&domain.lease).unwrap()));
    assert_eq!(roots[0], roots[1]);
    assert_eq!(
        owner
            .with_owner_term_ref(roots[0], |tuple| tuple
                .with_tuple_element(0, |value| value.as_small())
                .unwrap())
            .unwrap(),
        Some(Some(41))
    );
    owner.close();
}

#[test]
fn first_minor_promotion_sizes_old_from_young_and_preserves_its_address() {
    let domain = Domain::new();
    let mut owner = RegionSetOwner::build(
        &domain.lease,
        FreshB5Input {
            young: direct_input_with_capacity(2, 233, DirectStartShape::Cons),
            old: FreshDirectInput::empty(),
            resident_descriptors: Box::new([]),
            descriptor_capacity: 0,
        },
    )
    .unwrap();
    let mut roots = [owner
        .direct_execution_word_for_test(DirectSpace::Young, 0, DirectKind::Cons)
        .unwrap()];
    for _ in 0..2 {
        owner
            .compact_stopped_roots_with_admitted_layout(
                &domain.lease,
                RegionSetCollectionKind::Minor,
                &mut roots,
                None,
                |_| true,
                |_| 233,
            )
            .unwrap()
            .unwrap();
    }
    let source = LiveB5Source::open(&owner).unwrap();
    assert_eq!(source.descriptor.old_len, 2);
    assert_eq!(source.descriptor.old_capacity, 2 + 233 * 2);
    let old_address = source.core.old.words.as_ptr().addr();
    let old_root = roots[0];
    owner
        .compact_stopped_roots(&domain.lease, RegionSetCollectionKind::Minor, &mut roots)
        .unwrap();
    let source = LiveB5Source::open(&owner).unwrap();
    assert_eq!(source.core.old.words.as_ptr().addr(), old_address);
    assert_eq!(roots[0], old_root);
    owner.close();
}

fn workspace_tuple_owner(
    domain: &Domain,
    arity: usize,
    base: i64,
) -> (RegionSetOwner, ExecutionWord) {
    let mut young = direct_input_with_capacity(arity + 1, arity + 8, DirectStartShape::Boxed);
    for (index, field) in young.words[1..].iter_mut().enumerate() {
        *field = ObjectStorageWord::execution(ExecutionWord::small(base + index as i64).unwrap());
    }
    let owner = RegionSetOwner::build(
        &domain.lease,
        FreshB5Input {
            young,
            old: FreshDirectInput::empty(),
            resident_descriptors: Box::new([]),
            descriptor_capacity: 0,
        },
    )
    .unwrap();
    let root = owner
        .direct_execution_word_for_test(DirectSpace::Young, 0, DirectKind::Boxed)
        .unwrap();
    (owner, root)
}

fn collect_workspace_tuple(
    owner: &mut RegionSetOwner,
    domain: &Domain,
    roots: &mut [ExecutionWord],
    scratch: &mut RegionSetGcScratch,
) {
    owner
        .compact_stopped_roots_with_scratch(
            &domain.lease,
            RegionSetCollectionKind::Minor,
            roots,
            None,
            &literal_area_scan::NoRetainedFragments,
            None,
            |_| true,
            |_| 0,
            scratch,
        )
        .unwrap()
        .unwrap();
}

#[test]
fn minor_workspace_reuses_staging_across_owners_and_rejects_warmed_faults_atomically() {
    let domain = Domain::new();
    let mut scratch = RegionSetGcScratch::default();
    let (mut first, root) = workspace_tuple_owner(&domain, 4, 10);
    let mut roots = [root];
    collect_workspace_tuple(&mut first, &domain, &mut roots, &mut scratch);
    let warmed = scratch.cached_young_identity_for_test().unwrap();
    assert_eq!(
        fields(&first, roots[0]),
        (10..14)
            .map(|n| ExecutionWord::small(n).unwrap())
            .collect::<Vec<_>>()
    );
    first.close();

    for fault in [
        RelocationFaultPoint::BeforeAllocation,
        RelocationFaultPoint::BeforeSwap,
    ] {
        let (owner, root) = workspace_tuple_owner(&domain, 2, 30);
        let before = owner_projection_state(&owner);
        let roots = Box::new([root]) as Box<[ExecutionWord]>;
        let roots_address = roots.as_ptr().addr();
        let failure = owner
            .collect_stopped_inner_with_fragments_in_scratch(
                Some(&domain.lease),
                roots,
                B5CollectionMode::Minor,
                None,
                RelocationFaultSelector::selected(fault),
                &literal_area_scan::NoRetainedFragments,
                |_| true,
                |_| 0,
                &mut scratch,
            )
            .err()
            .expect("the original warmed precommit fault remains active");
        assert!(
            matches!(failure.rejection, B5RelocationRejection::Injected(point) if point == fault)
        );
        assert_eq!(owner_projection_state(&failure.owner), before);
        assert_eq!(failure.roots.as_ref(), &[root]);
        assert_eq!(failure.roots.as_ptr().addr(), roots_address);
        if fault == RelocationFaultPoint::BeforeAllocation {
            assert_eq!(scratch.cached_young_identity_for_test(), Some(warmed));
        } else {
            assert_eq!(scratch.cached_young_identity_for_test(), None);
        }
        let mut owner = failure.owner;
        let mut roots = failure.roots;
        collect_workspace_tuple(&mut owner, &domain, &mut roots, &mut scratch);
        assert_eq!(
            fields(&owner, roots[0]),
            [
                ExecutionWord::small(30).unwrap(),
                ExecutionWord::small(31).unwrap()
            ]
        );
        if fault == RelocationFaultPoint::BeforeAllocation {
            assert_eq!(scratch.cached_young_identity_for_test(), Some(warmed));
        }
        owner.close();
    }
    scratch.clear();
    assert_eq!(scratch.cached_young_identity_for_test(), None);
}

#[test]
fn minor_workspace_drops_oversized_staging_after_real_collection() {
    let domain = Domain::new();
    let mut scratch = RegionSetGcScratch::default();
    let (mut small, root) = workspace_tuple_owner(&domain, 2, 7);
    let mut roots = [root];
    collect_workspace_tuple(&mut small, &domain, &mut roots, &mut scratch);
    assert!(scratch.cached_young_identity_for_test().is_some());
    small.close();

    let arity = 33000;
    let (mut large, root) = workspace_tuple_owner(&domain, arity, 9);
    let mut roots = [root];
    collect_workspace_tuple(&mut large, &domain, &mut roots, &mut scratch);
    assert_eq!(scratch.cached_young_identity_for_test(), None);
    scratch.assert_cached_budget_for_test();
    large
        .with_owner_term_ref(roots[0], |tuple| {
            assert_eq!(tuple.tuple_arity().unwrap(), Some(arity));
            assert_eq!(
                tuple
                    .with_tuple_element(arity - 1, |field| field.as_small())
                    .unwrap(),
                Some(Some(9 + arity as i64 - 1))
            );
        })
        .unwrap();
    large.close();
}

#[test]
fn minor_workspace_reuses_marks_forwarding_and_promotion_without_retaining_source_data() {
    let domain = Domain::new();
    let mut scratch = RegionSetGcScratch::default();
    let mut warmed = None;
    for base in [10, 30, 50] {
        let (mut owner, root) = workspace_tuple_owner(&domain, 4, base);
        let mut roots = [root];
        // First age the fresh tuple, then promote it to exercise both direct
        // plans and the separate promotion image through the actual commit.
        for _ in 0..2 {
            collect_workspace_tuple(&mut owner, &domain, &mut roots, &mut scratch);
            assert_eq!(
                fields(&owner, roots[0]),
                (base..base + 4)
                    .map(|n| ExecutionWord::small(n).unwrap())
                    .collect::<Vec<_>>()
            );
            scratch.assert_cached_budget_for_test();
        }
        let current = scratch.cached_work_identity_for_test();
        if let Some(previous) = warmed {
            assert_eq!(current, previous);
        } else {
            warmed = Some(current);
        }
        owner.close();
    }
    scratch.clear();
    scratch.assert_cached_budget_for_test();
}

#[test]
fn minor_workspace_accounts_for_spilled_cold_and_retained_fragment_buffers() {
    let domain = Domain::new();
    let mut owner = RegionSetOwner::build_empty(&domain.lease).unwrap();
    let plan = PreparedTermBuildPlan::build(0, |builder, _| {
        let mut values = Vec::new();
        for index in 0..6 {
            values.push(builder.binary(crate::OwnedBinaryBytes::from_vec(vec![
                index as u8;
                128 + index
            ]))?);
        }
        let root = builder.tuple(&values)?;
        builder.select_result(root)
    })
    .unwrap();
    let built = install(
        &mut owner,
        &domain,
        &mut Vec::new(),
        prepare(plan, 0, Box::new([])).with_incoming_message_allocation(None),
    );
    assert!(
        LiveB5Source::open(&owner)
            .unwrap()
            .core
            .young_cold_slots
            .len()
            > 4
    );
    let mut roots = [built.exported_root];
    let mut spans = vec![built.fragment_span.unwrap()].into_boxed_slice();
    let placements = [RegionSetHeapRootPlacement::OffHeap];
    let mut scratch = RegionSetGcScratch::default();
    for kind in [
        RegionSetCollectionKind::Minor,
        RegionSetCollectionKind::Full,
        RegionSetCollectionKind::Minor,
    ] {
        let commit = owner
            .compact_stopped_roots_with_scratch(
                &domain.lease,
                kind,
                &mut roots,
                Some(RegionSetCollectionRootSelection::Placements(&placements)),
                &spans,
                None,
                |_| true,
                |_| 128,
                &mut scratch,
            )
            .unwrap()
            .unwrap();
        spans = commit.retained_fragment_spans;
        scratch.assert_cached_budget_for_test();
        let children = fields(&owner, roots[0]);
        assert_eq!(children.len(), 6);
        for (index, child) in children.into_iter().enumerate() {
            assert_eq!(
                owner
                    .with_owner_term_ref(child, |term| term.binary_len().unwrap())
                    .unwrap(),
                Some(128 + index)
            );
        }
    }
    owner.close();
    scratch.clear();
    scratch.assert_cached_budget_for_test();
}
