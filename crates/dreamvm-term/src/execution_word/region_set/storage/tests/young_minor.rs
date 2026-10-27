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
        (lease.policy_credited_words, lease.policy_charge_words())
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
