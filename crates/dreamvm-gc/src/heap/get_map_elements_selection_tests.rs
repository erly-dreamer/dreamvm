use core::{convert::Infallible, num::NonZeroU64};

use dreamvm_term::{
    ModuleLiteralActivationIdentity, ModuleLiteralInput, PreparedLexicalSemanticOperandRef,
    PreparedLexicalSemanticPurpose, PreparedLexicalSemanticResult,
    PreparedLexicalSemanticWorkspace, PreparedLexicalSemanticWorkspaceProgress, VmIdentityDomain,
    VmIdentityRuntimeOwner, atom_registry,
};
use erly_etf::Term as EtfTerm;

use super::*;

#[test]
fn retained_map_query_survives_unrelated_complete_inventory_install() {
    let runtime = VmIdentityRuntimeOwner::new(VmIdentityDomain::new());
    let (_owner, lease) = runtime.claim_term_domain_owner().unwrap();
    let literals = lease
        .activate_module_literal_image(
            &[ModuleLiteralInput::etf(&EtfTerm::Nil)],
            ModuleLiteralActivationIdentity::new(
                NonZeroU64::new(1).unwrap(),
                NonZeroU64::new(1).unwrap(),
            ),
            |atom| Ok::<_, Infallible>(atom_registry::intern_atom(&atom)),
        )
        .unwrap();
    let capability = literals.lexical_semantic_capability();
    let mut heap = ProcessHeap::new_in_term_domain(&lease).unwrap();
    let key_atom = erly_symbols::Atom::known("retained_map_query_key");
    let plan = PreparedTermBuildPlan::build(0, |builder, _| {
        let value = builder.small(20)?;
        let map = builder.ordered_atom_map(&[(key_atom.clone(), value)])?;
        builder.select_result(map)
    })
    .unwrap();
    let mut map = heap.with_term_scope(|scope| scope.nil());
    heap.with_term_scope(|mut scope| {
        scope
            .prepare_term_build(
                &lease,
                plan,
                TermBuildRootMap::from_complete_inventory_ordinals(0, Box::new([])).unwrap(),
                |atom| Ok::<_, Infallible>(atom_registry::intern_atom(&atom)),
                |_| Ok::<_, Infallible>(Rootset::with_capacity(0)),
            )
            .unwrap()
            .build()
            .unwrap()
            .into_parts()
            .0
            .publish_into(&mut map);
    });
    let key =
        heap.with_term_scope(|scope| scope.atom(&atom_registry::intern_atom(&key_atom)).unwrap());
    let mut roots = [map, key, heap.with_term_scope(|scope| scope.nil())];
    let mut workspace = PreparedMapUpdateCandidateSemanticWorkspace::new();
    let advance = |heap: &mut ProcessHeap,
                   workspace: &mut PreparedMapUpdateCandidateSemanticWorkspace,
                   roots: &[ExecutionWord]| {
        heap.with_term_scope(|mut scope| {
            scope.start_or_resume_map_update_semantic_pair(
                &lease,
                9,
                workspace,
                dreamvm_term::PreparedMapUpdateResidentRootSet::new(&roots[..2], &[]),
                &capability,
                PreparedLexicalSemanticPurpose::GetMapElements,
                PreparedLexicalSemanticOperandRef::Resident(roots[0]),
                Some(0),
                None,
                PreparedLexicalSemanticOperandRef::Resident(roots[1]),
                Some(1),
                None,
                1,
            )
        })
    };
    assert!(matches!(
        advance(&mut heap, &mut workspace, &roots).unwrap(),
        dreamvm_term::PreparedMapUpdateCandidateSemanticProgress::NeedResidentIdentityCapacity { .. }
    ));

    let plan = PreparedTermBuildPlan::build(0, |builder, _| {
        let value = builder.small(99)?;
        let tuple = builder.tuple(&[value])?;
        builder.select_result(tuple)
    })
    .unwrap();
    heap.with_term_scope(|mut scope| {
        scope
            .prepare_term_build(
                &lease,
                plan,
                TermBuildRootMap::from_complete_inventory_ordinals(3, Box::new([])).unwrap(),
                |atom| Ok::<_, Infallible>(atom_registry::intern_atom(&atom)),
                |admission| {
                    let mut inventory = Rootset::with_capacity(3);
                    for word in &mut roots {
                        admission.admit(*word).unwrap();
                        inventory.push(word);
                    }
                    inventory.retain_post_rewrite(
                        ProcessRegionPostCollection::none().with_map_query(
                            9,
                            0,
                            3,
                            2,
                            0,
                            &mut workspace,
                        ),
                    );
                    Ok::<_, Infallible>(inventory)
                },
            )
            .unwrap()
            .build()
            .unwrap();
    });

    workspace
        .try_reserve_pending_resident_identity_capacity()
        .unwrap();
    loop {
        use dreamvm_term::PreparedMapUpdateCandidateSemanticProgress as Progress;
        match advance(&mut heap, &mut workspace, &roots).unwrap() {
            Progress::NeedPairCapacity { .. } => {
                workspace.try_reserve_pending_pair_capacity().unwrap()
            }
            Progress::NeedResidentIdentityCapacity { .. } => workspace
                .try_reserve_pending_resident_identity_capacity()
                .unwrap(),
            Progress::Pending { .. } => {}
            Progress::ReadyMembership {
                selected: Some(0), ..
            } => break,
            other => panic!("retained query returned {other:?}"),
        }
    }
}

#[test]
fn imported_selection_commits_one_opaque_cohort_after_complete_inventory() {
    let vm = VmIdentityDomain::new();
    let runtime = VmIdentityRuntimeOwner::new(vm);
    let (_owner, lease) = runtime.claim_term_domain_owner().unwrap();
    let literals = lease
        .activate_module_literal_image(
            &[ModuleLiteralInput::etf(&EtfTerm::Map(vec![(
                EtfTerm::SmallInteger(2),
                EtfTerm::Tuple(vec![EtfTerm::SmallInteger(20), EtfTerm::SmallInteger(21)]),
            )]))],
            ModuleLiteralActivationIdentity::new(
                NonZeroU64::new(1).unwrap(),
                NonZeroU64::new(1).unwrap(),
            ),
            |atom| Ok::<_, Infallible>(atom_registry::intern_atom(&atom)),
        )
        .unwrap();
    let mut heap = ProcessHeap::new_in_term_domain(&lease).unwrap();
    let mut workspace = PreparedLexicalSemanticWorkspace::new();
    workspace.try_reserve_pair_capacity(8, 4).unwrap();
    workspace
        .begin_instruction_barrier(7, PreparedLexicalSemanticPurpose::GetMapElements)
        .unwrap();
    workspace.begin_get_map_elements_selection(1).unwrap();
    workspace.begin_operand_sequence(1).unwrap();

    loop {
        let progress = heap.with_term_scope(|mut scope| {
            let key = scope.small(2).unwrap();
            let role = literals.roles().first().unwrap();
            let selected = literals.select_role(role).unwrap();
            let capability = literals.lexical_semantic_capability();
            selected
                .with_term_ref(|map| {
                    scope.start_or_resume_lexical_semantic_pair(
                        &mut workspace,
                        &capability,
                        PreparedLexicalSemanticPurpose::GetMapElements,
                        PreparedLexicalSemanticOperandRef::Activated(&map),
                        PreparedLexicalSemanticOperandRef::Resident(key),
                        2,
                    )
                })
                .unwrap()
        });
        match progress.unwrap() {
            PreparedLexicalSemanticWorkspaceProgress::Pending { .. } => {}
            PreparedLexicalSemanticWorkspaceProgress::NeedCapacity { .. } => {
                workspace.try_reserve_pending_pair_capacity().unwrap();
            }
            PreparedLexicalSemanticWorkspaceProgress::Ready {
                result: PreparedLexicalSemanticResult::Membership(Some(0)),
                ..
            } => break,
            other => panic!("GetMapElements selection returned {other:?}"),
        }
    }
    assert!(workspace.advance_operand_sequence().unwrap());
    let capability = literals.lexical_semantic_capability();
    let selected = heap
        .with_term_scope(|mut scope| {
            let role = literals.roles().first().unwrap();
            literals
                .select_role(role)
                .unwrap()
                .with_term_ref(|map| {
                    scope.finish_get_map_elements_selection(
                        &mut workspace,
                        &capability,
                        PreparedLexicalSemanticOperandRef::Activated(&map),
                    )
                })
                .unwrap()
        })
        .unwrap();
    workspace.finish_instruction_barrier();

    let cohort = heap
        .with_term_scope(|mut scope| {
            scope.install_get_map_elements_selection(
                &lease,
                selected,
                &capability,
                |atom| Ok::<_, Infallible>(atom_registry::intern_atom(&atom)),
                |_admission| Ok::<_, Infallible>(Rootset::with_capacity(0)),
            )
        })
        .unwrap();
    assert_eq!(cohort.len(), 1);
    let mut output = heap.with_term_scope(|scope| scope.nil());
    cohort
        .into_values()
        .next()
        .unwrap()
        .publish_into(&mut output);
    assert_eq!(
        heap.with_term_scope(|mut scope| {
            scope
                .with_term_ref(output, |term| term.tuple_arity())
                .unwrap()
                .unwrap()
        }),
        Some(2)
    );
}
