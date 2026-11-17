use std::num::NonZeroU64;
use std::sync::{Arc, Mutex};

use dreamvm_atom_table::AtomTable;
use dreamvm_ir::{BifResolver, DreamModule};
use dreamvm_loader::LoadedModuleInfo;
use dreamvm_term::{
    BifRef, SchedulerTermLease, TermDomainOwner, VmIdentityDomain, VmIdentityRuntimeOwner,
};
use erly_symbols::{Atom, Mfa};

use super::*;

struct NoBifs;

impl BifResolver for NoBifs {
    fn resolve_bif(&self, _module: &Atom, _function: &Atom, _arity: u32) -> Option<BifRef> {
        None
    }
}

struct FixtureNifs(dreamvm_bif_erlang::BifTable);

impl BifResolver for FixtureNifs {
    fn resolve_bif(&self, module: &Atom, function: &Atom, arity: u32) -> Option<BifRef> {
        self.resolve_nif_intercept(module, function, arity)
            .or_else(|| self.0.resolve_bif(module, function, arity))
    }

    fn resolve_nif_intercept(&self, module: &Atom, function: &Atom, arity: u32) -> Option<BifRef> {
        if module.as_str() != "dreamvm_rustler_timeslice_test" || arity != 1 {
            return None;
        }
        match function.as_str() {
            "rustler_consume_timeslice" => Some(BifRef::new(1)),
            "rustler_fallible_consume_timeslice" => Some(BifRef::new(2)),
            _ => None,
        }
    }
}

struct ActivationHarness {
    server: CodeServer,
    atoms: Arc<AtomTable>,
    lease: SchedulerTermLease,
    _term_owner: TermDomainOwner,
    _runtime_owner: VmIdentityRuntimeOwner,
}
impl ActivationHarness {
    fn new() -> Self {
        let vm = VmIdentityDomain::new();
        let runtime_owner = VmIdentityRuntimeOwner::new(vm.clone());
        let (term_owner, lease) = runtime_owner
            .claim_term_domain_owner()
            .expect("one test VM claims one term domain");
        let atoms = Arc::new(AtomTable::default());
        let server = CodeServer::new(vm, Arc::clone(&atoms));
        Self {
            server,
            atoms,
            lease,
            _term_owner: term_owner,
            _runtime_owner: runtime_owner,
        }
    }
}

fn atom(name: &str) -> Atom {
    Atom::from_utf8(name.as_bytes()).expect("test atom is valid")
}

fn portable_module(module: &str, function: &str) -> (Arc<DreamModule>, LoadedModuleInfo) {
    let module = atom(module);
    let function = atom(function);
    let module = Arc::new(
        DreamModule::native_entry_module(&module, vec![Mfa::new(module.clone(), function, 0)])
            .expect("test native-entry module is valid portable IR"),
    );
    let info = module.loaded_info();
    (module, info)
}

fn activate_and_commit(
    harness: &mut ActivationHarness,
    module: &str,
    function: &str,
) -> LoadResult {
    let (module, info) = portable_module(module, function);
    let mut claim = harness
        .server
        .reserve_module_activation(module, info, None)
        .expect("module activation reserves");
    claim
        .prepare_activation(&harness.lease)
        .expect("module activates in its destination VM");
    let prepared = claim
        .into_prepared()
        .expect("activated claim becomes allocation-complete");
    let token = harness
        .server
        .stage_activated(prepared)
        .expect("exact prepared candidate stages");
    commit_fixture_module(&mut harness.server, token).expect("staged candidate commits")
}

fn activate_portable_and_commit(
    harness: &mut ActivationHarness,
    module: Arc<DreamModule>,
    info: LoadedModuleInfo,
) -> Arc<ActivatedExecutionModule> {
    let name = info.name.clone();
    let mut claim = harness
        .server
        .reserve_module_activation(module, info, None)
        .expect("module activation reserves");
    claim
        .prepare_activation(&harness.lease)
        .expect("module activates in its destination VM");
    let token = harness
        .server
        .stage_activated(claim.into_prepared().expect("candidate is prepared"))
        .expect("candidate stages");
    commit_fixture_module(&mut harness.server, token).expect("candidate commits");
    harness
        .server
        .acquire_current_for_dispatch(&name)
        .expect("committed generation is current")
}

#[test]
fn publication_permission_refusal_preserves_the_exact_staged_candidate() {
    let mut harness = ActivationHarness::new();
    let (module, info) = portable_module("permission_publication", "run");
    let name = info.name.clone();
    let mut claim = harness
        .server
        .reserve_module_activation(module, info, None)
        .expect("reserve the actual candidate");
    claim
        .prepare_activation(&harness.lease)
        .expect("activate the candidate in its VM");
    let token = harness
        .server
        .stage_activated(claim.into_prepared().expect("candidate is prepared"))
        .expect("stage the exact owner");
    let generation = token.generation;
    let candidate = harness
        .server
        .acquire_pending_for_on_load(&token)
        .expect("the staged token names the exact candidate");
    let mut tokens = vec![token];
    let crate::CodePermissionAdmission::Acquired(tracer_permission) = harness
        .server
        .try_code_permission(crate::CodePermissionPurpose::TracerAdmission)
    else {
        panic!("the isolated candidate has no concurrent code transaction");
    };
    assert!(matches!(
        harness
            .server
            .prepare_staged_modules_for_publication(&tracer_permission, &mut tokens),
        Err(GenerationCommitError::Permission(
            crate::CodePermissionRejection::WrongPurpose
        ))
    ));
    assert_eq!(tokens.len(), 1);
    assert_eq!(tokens[0].generation, generation);
    assert!(std::ptr::eq(
        candidate.as_ref(),
        harness.server.pending_module(&name).unwrap().module()
    ));
    assert!(harness.server.current_module(&name).is_none());
    tracer_permission
        .release()
        .expect("release rejected admission");

    let crate::CodePermissionAdmission::Acquired(mutation) = harness
        .server
        .try_code_permission(crate::CodePermissionPurpose::Mutation)
    else {
        panic!("the rejected admission releases exclusion");
    };
    harness
        .server
        .prepare_staged_modules_for_publication(&mutation, &mut tokens)
        .expect("the same token is admitted for mutation")
        .commit_and_seal();
    assert!(tokens.is_empty());
    assert!(Arc::ptr_eq(
        &candidate,
        &harness.server.acquire_current_for_dispatch(&name).unwrap()
    ));
    mutation.release().expect("release committed publication");
}

#[test]
fn activated_nif_snapshot_is_ordered_empty_and_generation_bound() {
    static NIF_FIXTURE: &[u8] =
        include_bytes!("../../dreamvm-interp/tests/fixtures/dreamvm_rustler_timeslice_test.beam");

    let bifs = FixtureNifs(dreamvm_bif_erlang::BifTable::new());
    let repr = dreamvm_loader::parse_beam(NIF_FIXTURE).expect("real NIF fixture parses");
    let first_module = Arc::new(dreamvm_ir::lower(&repr, &bifs).expect("real NIF fixture lowers"));
    let first_info = repr.loaded_info();
    let name = first_info.name.clone();
    let mut harness = ActivationHarness::new();
    let first = activate_portable_and_commit(&mut harness, first_module, first_info);
    let first_descriptors: Vec<_> = first
        .nif_descriptors()
        .iter()
        .map(|descriptor| (descriptor.name().atom().as_str(), descriptor.arity()))
        .collect();
    assert_eq!(
        first_descriptors,
        [
            ("rustler_consume_timeslice", 1),
            ("rustler_fallible_consume_timeslice", 1),
        ],
    );

    let empty_repr = dreamvm_loader::parse_beam(dreamvm_test_fixtures::fixture_bytes("factorial"))
        .expect("ordinary real fixture parses");
    let empty_module =
        Arc::new(dreamvm_ir::lower(&empty_repr, &bifs).expect("ordinary real fixture lowers"));
    let empty = activate_portable_and_commit(&mut harness, empty_module, empty_repr.loaded_info());
    assert!(empty.nif_descriptors().is_empty());

    let mut replacement = dreamvm_ir::lower(&repr, &bifs).expect("replacement lowers");
    let second_nif = replacement
        .functions
        .iter()
        .enumerate()
        .filter_map(|(function_index, function)| {
            let start = replacement.label_offsets.get(&function.entry).copied()?;
            let end = replacement
                .functions
                .get(function_index + 1)
                .and_then(|next| replacement.label_offsets.get(&next.entry).copied())
                .unwrap_or(replacement.instructions.len());
            (start..end)
                .find(|index| {
                    matches!(
                        replacement.instructions[*index],
                        dreamvm_ir::Instruction::NifStartBifIntercept { .. }
                    )
                })
                .map(|index| (function.name, index))
        })
        .nth(1)
        .expect("real fixture declares a second NIF");
    replacement.instructions[second_nif.1] = dreamvm_ir::Instruction::OnLoad;
    let replacement =
        activate_portable_and_commit(&mut harness, Arc::new(replacement), repr.loaded_info());
    assert_eq!(replacement.nif_descriptors().len(), 1);
    assert_eq!(
        replacement.nif_descriptors()[0].name().atom().as_str(),
        "rustler_consume_timeslice",
    );
    assert_eq!(first.nif_descriptors().len(), 2);
    let old = harness
        .server
        .entry(&name)
        .and_then(|entry| entry.old_module())
        .expect("the predecessor remains old");
    assert!(core::ptr::eq(old, first.as_ref()));
}

/// A metadata locus from another portable image cannot be observed as a
/// version. Activation and publication remain deterministic, and deleting
/// then purging the generation releases the exact portable module owner.
#[test]
fn malformed_portable_metadata_is_silent_and_retires_its_owner() {
    static FIXTURE: &[u8] = include_bytes!("../tests/fixtures/nif_interception_drift_zstd.beam");

    let bifs = NoBifs;
    let repr = dreamvm_loader::parse_beam(FIXTURE).expect("fixture parses");
    let mut module = dreamvm_ir::lower(&repr, &bifs).expect("fixture lowers to portable IR");
    assert_eq!(
        crate::nif_interception::vsn_from_module(&module).as_deref(),
        Some("0.0.1"),
        "the exact Attr locus is observable before corruption",
    );

    let foreign = dreamvm_ir::lower(&repr, &bifs).expect("the second portable image lowers");
    module.metadata.attributes = foreign.metadata.attributes;
    assert_eq!(
        crate::nif_interception::vsn_from_module(&module),
        None,
        "an image-qualified locus cannot resolve against another image",
    );

    let mut harness = ActivationHarness::new();
    let info = repr.loaded_info();
    let name = info.name.clone();
    let module = Arc::new(module);
    let owner = Arc::downgrade(&module);
    let mut claim = harness
        .server
        .reserve_module_activation(module, info, None)
        .expect("the malformed portable candidate reserves");
    claim
        .prepare_activation(&harness.lease)
        .expect("metadata is not part of executable literal selection");
    let token = harness
        .server
        .stage_activated(
            claim
                .into_prepared()
                .expect("the malformed candidate becomes allocation-complete"),
        )
        .expect("the exact activated candidate stages");
    assert_eq!(
        commit_fixture_module(&mut harness.server, token)
            .expect("missing optional version metadata does not reject publication"),
        LoadResult::Loaded,
    );
    assert!(harness.server.observed_nif_interceptions().contains("zstd"));
    assert_eq!(
        {
            let permission = match harness
                .server
                .try_code_permission(crate::CodePermissionPurpose::Mutation)
            {
                crate::CodePermissionAdmission::Acquired(permission) => permission,
                crate::CodePermissionAdmission::Busy(_) => {
                    panic!("isolated delete fixture has no concurrent code permission")
                }
                crate::CodePermissionAdmission::Closed => {
                    panic!("delete fixture code server remains open")
                }
            };
            harness
                .server
                .delete_current(&permission, &name)
                .expect("the exact mutation permit admits fixture deletion")
        },
        DeleteResult::Deleted
    );
    harness.server.complete_old_callable_purge_for_test(&name);
    assert!(owner.upgrade().is_none());
}

#[tokio::test(flavor = "current_thread")]
async fn single_claim_is_invisible_exclusive_burned_and_terminally_wakeable() {
    let mut harness = ActivationHarness::new();
    let module_name = atom("activation_claim_lifecycle");

    let (dropped_module, dropped_info) =
        portable_module(module_name.as_str(), "dropped_generation");
    let dropped = harness
        .server
        .reserve_module_activation(dropped_module, dropped_info, None)
        .expect("first-load reservation succeeds");
    assert_eq!(dropped.generation, NonZeroU64::MIN);
    assert!(!harness.server.is_registered(&module_name));
    assert!(harness.server.current_module(&module_name).is_none());
    assert!(harness.server.pending_module(&module_name).is_none());
    assert_eq!(
        {
            let permission = match harness
                .server
                .try_code_permission(crate::CodePermissionPurpose::Mutation)
            {
                crate::CodePermissionAdmission::Acquired(permission) => permission,
                crate::CodePermissionAdmission::Busy(_) => {
                    panic!("isolated delete fixture has no concurrent code permission")
                }
                crate::CodePermissionAdmission::Closed => {
                    panic!("delete fixture code server remains open")
                }
            };
            harness
                .server
                .delete_current(&permission, &module_name)
                .expect("the exact mutation permit admits fixture deletion")
        },
        DeleteResult::ActivationReserved,
    );
    let dropped_retry = harness
        .server
        .module_activation_retry(&module_name)
        .expect("the rejected mutator can wait on the exact reservation");
    drop(dropped);
    assert_eq!(
        dropped_retry.wait().await,
        ModuleActivationResolution::Aborted,
        "waiting after Drop observes the already-published terminal",
    );
    assert_eq!(
        harness.server.candidate_generation,
        CandidateGenerationCursor::Next(NonZeroU64::new(2).unwrap()),
        "abandonment burns the reserved generation",
    );

    let (aborted_module, aborted_info) =
        portable_module(module_name.as_str(), "explicitly_aborted_generation");
    let mut aborted = harness
        .server
        .reserve_module_activation(aborted_module, aborted_info, None)
        .expect("the aborted name can retry");
    assert_eq!(aborted.generation, NonZeroU64::new(2).unwrap());
    let aborted_retry = harness
        .server
        .module_activation_retry(&module_name)
        .expect("explicit abort has an exact waiter");
    harness
        .server
        .abort_module_activation(&mut aborted)
        .expect("the exact claim aborts");
    assert_eq!(
        aborted_retry.wait().await,
        ModuleActivationResolution::Aborted,
    );
    drop(aborted);

    let (current_module, current_info) = portable_module(module_name.as_str(), "current");
    let admitted_atoms = current_module.atom_image.len() as u32;
    let admitted_names: Vec<_> = current_module.atom_image.iter().cloned().collect();
    let mut current_claim = harness
        .server
        .reserve_module_activation(current_module, current_info, None)
        .expect("retry reserves the next burned generation");
    assert_eq!(current_claim.generation, NonZeroU64::new(3).unwrap());
    let before_admission = harness.atoms.len();
    current_claim
        .prepare_activation(&harness.lease)
        .expect("the portable image activates once");
    assert_eq!(
        harness.atoms.len(),
        before_admission + admitted_atoms,
        "one activation admits exactly the complete unique atom image",
    );
    assert!(
        admitted_names
            .iter()
            .all(|name| harness.atoms.by_name(name.as_str()).is_some()),
    );
    let current_retry = harness
        .server
        .module_activation_retry(&module_name)
        .expect("the live activation has one completion waiter");
    let current_token = harness
        .server
        .stage_activated(
            current_claim
                .into_prepared()
                .expect("the activated claim is allocation-complete"),
        )
        .expect("the exact activated candidate stages");
    assert_eq!(
        current_retry.wait().await,
        ModuleActivationResolution::Completed,
    );
    assert_eq!(
        commit_fixture_module(&mut harness.server, current_token)
            .expect("the current candidate commits"),
        LoadResult::Loaded,
    );
    let prior_current = harness
        .server
        .acquire_current_for_dispatch(&module_name)
        .expect("first generation is current");

    let (upgrade_module, upgrade_info) = portable_module(module_name.as_str(), "upgrade");
    let mut upgrade = harness
        .server
        .reserve_module_activation(upgrade_module, upgrade_info, None)
        .expect("upgrade reserves while one current generation exists");
    assert!(Arc::ptr_eq(
        &prior_current,
        &harness
            .server
            .acquire_current_for_dispatch(&module_name)
            .expect("reservation leaves the prior current readable"),
    ));
    assert_eq!(
        {
            let permission = match harness
                .server
                .try_code_permission(crate::CodePermissionPurpose::Mutation)
            {
                crate::CodePermissionAdmission::Acquired(permission) => permission,
                crate::CodePermissionAdmission::Busy(_) => {
                    panic!("isolated delete fixture has no concurrent code permission")
                }
                crate::CodePermissionAdmission::Closed => {
                    panic!("delete fixture code server remains open")
                }
            };
            harness
                .server
                .delete_current(&permission, &module_name)
                .expect("the exact mutation permit admits fixture deletion")
        },
        DeleteResult::ActivationReserved,
    );
    upgrade
        .prepare_activation(&harness.lease)
        .expect("upgrade prepares before shutdown");
    let upgrade_retry = harness
        .server
        .module_activation_retry(&module_name)
        .expect("prepared upgrade retains its reservation waiter");
    let prepared_upgrade = upgrade
        .into_prepared()
        .expect("prepared upgrade owns all stage storage");

    let close_name = atom("activation_claim_close_prepare");
    let (close_module, close_info) = portable_module(close_name.as_str(), "unprepared");
    let mut close_claim = harness
        .server
        .reserve_module_activation(close_module, close_info, None)
        .expect("second name reserves before close");
    let close_retry = harness
        .server
        .module_activation_retry(&close_name)
        .expect("shutdown claim retains its waiter");
    harness.server.close();
    assert_eq!(
        upgrade_retry.wait().await,
        ModuleActivationResolution::Aborted,
    );
    assert_eq!(
        close_retry.wait().await,
        ModuleActivationResolution::Aborted,
    );
    assert!(matches!(
        close_claim.prepare_activation(&harness.lease),
        Err(ModuleActivationFailure::TerminalReservation {
            resolution: ModuleActivationResolution::Aborted,
        }),
    ));
    let stage_rejection = match harness.server.stage_activated(prepared_upgrade) {
        Ok(_) => panic!("shutdown must reject a prepared stage"),
        Err(rejection) => rejection,
    };
    assert_eq!(
        stage_rejection.error(),
        &StageModuleInvariantError::TerminalReservation,
    );
    drop(stage_rejection);
    let (post_close_module, post_close_info) = portable_module("post_close", "rejected");
    assert_eq!(
        harness
            .server
            .reserve_module_activation(post_close_module, post_close_info, None)
            .err(),
        Some(StageModuleError::CodeServerClosed),
    );
    assert!(Arc::ptr_eq(
        &prior_current,
        &harness
            .server
            .acquire_current_for_dispatch(&module_name)
            .expect("shutdown does not replace the prior committed current"),
    ));
}

#[test]
fn batch_reservation_preallocates_terminal_storage_and_rejects_foreign_vm_leases() {
    let mut owner = ActivationHarness::new();
    let foreign = ActivationHarness::new();
    let names = [
        atom("activation_capacity_first"),
        atom("activation_capacity_second"),
    ];
    let batch = owner
        .server
        .reserve_module_activation_batch(
            names
                .iter()
                .map(|name| portable_module(name.as_str(), "run"))
                .map(|(module, info)| (module, info, None))
                .collect(),
        )
        .expect("the complete batch reserves all terminal storage");
    assert!(batch.claims.capacity() >= names.len());
    assert!(batch.prepared.capacity() >= names.len());
    assert!(batch.tokens.capacity() >= names.len());
    let activated = batch
        .prepare_all(&owner.lease)
        .expect("the complete batch activates without growing its terminal containers");
    assert!(activated.candidates.capacity() >= names.len());
    assert!(activated.tokens.capacity() >= names.len());
    let prepared = activated.into_prepared();
    assert!(prepared.candidates.capacity() >= names.len());
    assert!(prepared.tokens.capacity() >= names.len());
    drop(prepared);
    assert!(names.iter().all(|name| {
        owner.server.module_activation_retry(name).is_none()
            && owner.server.pending_module(name).is_none()
    }));

    let (module, info) = portable_module("activation_foreign_lease", "run");
    let mut claim = owner
        .server
        .reserve_module_activation(module, info, None)
        .expect("the owner VM reserves its candidate");
    assert!(matches!(
        claim.prepare_activation(&foreign.lease),
        Err(ModuleActivationFailure::ForeignVmLease),
    ));
    owner
        .server
        .abort_module_activation(&mut claim)
        .expect("foreign-lease rejection leaves the exact claim abortable");
}

#[tokio::test(flavor = "current_thread")]
async fn final_candidate_generation_is_burned_and_never_reused() {
    let mut harness = ActivationHarness::new();
    harness.server.candidate_generation =
        CandidateGenerationCursor::starting_at(NonZeroU64::new(u64::MAX).unwrap());

    let name = atom("activation_final_generation");
    let (module, info) = portable_module(name.as_str(), "last");
    let claim = harness
        .server
        .reserve_module_activation(module, info, None)
        .expect("the final candidate generation issues once");
    assert_eq!(claim.generation, NonZeroU64::new(u64::MAX).unwrap());
    let retry = harness
        .server
        .module_activation_retry(&name)
        .expect("the final reservation remains observable");
    drop(claim);
    assert_eq!(retry.wait().await, ModuleActivationResolution::Aborted);
    assert_eq!(
        harness.server.candidate_generation,
        CandidateGenerationCursor::Exhausted,
    );

    let (rejected, rejected_info) = portable_module(name.as_str(), "never_reused");
    assert_eq!(
        harness
            .server
            .reserve_module_activation(rejected, rejected_info, None)
            .err(),
        Some(StageModuleError::GenerationExhausted { module: name }),
    );
}

#[test]
fn one_portable_module_gets_distinct_vm_and_generation_owners() {
    let mut first_vm = ActivationHarness::new();
    let mut second_vm = ActivationHarness::new();
    let (portable, info) = portable_module("activation_owner_identity", "run");
    let name = info.name.clone();

    let mut first_claim = first_vm
        .server
        .reserve_module_activation(Arc::clone(&portable), info.clone(), None)
        .expect("the first generation reserves");
    first_claim
        .prepare_activation(&first_vm.lease)
        .expect("the first generation activates");
    let first_token = first_vm
        .server
        .stage_activated(first_claim.into_prepared().unwrap())
        .expect("the first generation stages");
    assert_eq!(
        commit_fixture_module(&mut first_vm.server, first_token).unwrap(),
        LoadResult::Loaded,
    );
    let first = first_vm
        .server
        .acquire_current_for_dispatch(&name)
        .expect("the first generation is current");

    let mut second_claim = first_vm
        .server
        .reserve_module_activation(Arc::clone(&portable), info.clone(), None)
        .expect("the identical portable owner reserves a new generation");
    second_claim
        .prepare_activation(&first_vm.lease)
        .expect("the second generation activates independently");
    let second_token = first_vm
        .server
        .stage_activated(second_claim.into_prepared().unwrap())
        .expect("the second generation stages");
    assert_eq!(
        commit_fixture_module(&mut first_vm.server, second_token).unwrap(),
        LoadResult::Upgraded,
    );
    let second = first_vm
        .server
        .acquire_current_for_dispatch(&name)
        .expect("the second generation is current");

    let mut foreign_claim = second_vm
        .server
        .reserve_module_activation(Arc::clone(&portable), info, None)
        .expect("another VM reserves the same portable owner");
    foreign_claim
        .prepare_activation(&second_vm.lease)
        .expect("the other VM activates independently");
    let foreign_token = second_vm
        .server
        .stage_activated(foreign_claim.into_prepared().unwrap())
        .expect("the other VM generation stages");
    assert_eq!(
        commit_fixture_module(&mut second_vm.server, foreign_token).unwrap(),
        LoadResult::Loaded,
    );
    let foreign = second_vm
        .server
        .acquire_current_for_dispatch(&name)
        .expect("the other VM generation is current");

    assert!(!Arc::ptr_eq(&first, &second));
    assert!(!Arc::ptr_eq(&second, &foreign));
    assert!(std::ptr::eq(first.module(), portable.as_ref()));
    assert!(std::ptr::eq(second.module(), portable.as_ref()));
    assert!(std::ptr::eq(foreign.module(), portable.as_ref()));
    assert!(first.belongs_to_vm(first_vm.server.vm_identity_domain()));
    assert!(second.belongs_to_vm(first_vm.server.vm_identity_domain()));
    assert!(!foreign.belongs_to_vm(first_vm.server.vm_identity_domain()));
    assert!(foreign.belongs_to_vm(second_vm.server.vm_identity_domain()));
}

#[test]
fn batch_abort_and_stage_failure_are_all_or_none_and_retryable() {
    let mut owner = ActivationHarness::new();
    let mut foreign = ActivationHarness::new();
    let names = [
        atom("activation_batch_first"),
        atom("activation_batch_second"),
    ];

    let mut batch = owner
        .server
        .reserve_module_activation_batch(
            names
                .iter()
                .map(|name| portable_module(name.as_str(), "first"))
                .map(|(module, info)| (module, info, None))
                .collect(),
        )
        .expect("owner reserves the complete batch");
    let retries: Vec<_> = names
        .iter()
        .map(|name| owner.server.module_activation_retry(name).unwrap())
        .collect();
    assert_eq!(
        foreign.server.abort_module_activation_batch(&mut batch),
        Err(StageModuleInvariantError::ForeignCodeServer),
    );
    assert!(
        retries
            .iter()
            .all(|retry| retry.current_resolution().is_none()),
        "foreign prevalidation resolves no member",
    );
    owner
        .server
        .abort_module_activation_batch(&mut batch)
        .expect("the exact owner aborts the whole batch");
    assert!(
        retries.iter().all(|retry| {
            retry.current_resolution() == Some(ModuleActivationResolution::Aborted)
        })
    );
    drop(batch);

    let modules: Vec<_> = names
        .iter()
        .map(|name| portable_module(name.as_str(), "prepared"))
        .collect();
    let weak_modules: Vec<_> = modules
        .iter()
        .map(|(module, _)| Arc::downgrade(module))
        .collect();
    let prepared_batch = owner
        .server
        .reserve_module_activation_batch(
            modules
                .into_iter()
                .map(|(module, info)| (module, info, None))
                .collect(),
        )
        .expect("every explicitly aborted name retries");
    let stage_retries: Vec<_> = names
        .iter()
        .map(|name| owner.server.module_activation_retry(name).unwrap())
        .collect();
    let prepared_batch = prepared_batch
        .prepare_all(&owner.lease)
        .expect("the complete batch activates")
        .into_prepared();

    let target = Mutex::new(foreign.server);
    let rejection = {
        let mut guard = target.lock().unwrap();
        match guard.stage_activated_batch(prepared_batch) {
            Ok(_) => panic!("a foreign CodeServer must reject the complete batch"),
            Err(rejection) => rejection,
        }
    };
    assert_eq!(
        rejection.error(),
        &StageModuleInvariantError::ForeignCodeServer,
    );
    assert!(
        stage_retries
            .iter()
            .all(|retry| retry.current_resolution().is_none()),
        "the returned rejection retains every still-live owner",
    );
    assert!(weak_modules.iter().all(|module| module.upgrade().is_some()));
    assert!(
        names
            .iter()
            .all(|name| target.lock().unwrap().pending_module(name).is_none()),
        "batch validation publishes no partial target state",
    );
    drop(rejection);
    assert!(weak_modules.iter().all(|module| module.upgrade().is_none()));
    assert!(
        stage_retries.iter().all(|retry| {
            retry.current_resolution() == Some(ModuleActivationResolution::Aborted)
        })
    );

    let mut retry = owner
        .server
        .reserve_module_activation_batch(
            names
                .iter()
                .map(|name| portable_module(name.as_str(), "retry"))
                .map(|(module, info)| (module, info, None))
                .collect(),
        )
        .expect("dropping the returned owners makes the whole batch retryable");
    owner
        .server
        .abort_module_activation_batch(&mut retry)
        .expect("retry batch remains explicitly abortable");
}

#[test]
fn hidden_direct_completion_is_invisible_and_preserves_prior_current() {
    let mut harness = ActivationHarness::new();
    let hidden_name = atom("activation_hidden_direct");
    let (hidden_module, hidden_info) = portable_module(hidden_name.as_str(), "boot");
    let mut hidden_claim = harness
        .server
        .reserve_module_activation(hidden_module, hidden_info, None)
        .expect("a fresh hidden record reserves");
    let hidden_retry = harness
        .server
        .module_activation_retry(&hidden_name)
        .expect("the hidden reservation has one terminal observer");
    hidden_claim
        .prepare_activation(&harness.lease)
        .expect("the hidden record activates in its VM");
    let hidden = harness
        .server
        .complete_activated_direct(
            hidden_claim
                .into_prepared()
                .expect("the hidden activation is allocation-complete"),
        )
        .expect("the exact hidden candidate completes");
    assert_eq!(
        hidden_retry.current_resolution(),
        Some(ModuleActivationResolution::Completed),
    );
    assert_eq!(hidden.module().module_name(), &hidden_name);
    assert!(harness.server.entry(&hidden_name).is_none());
    assert!(!harness.server.is_loaded(&hidden_name));
    assert!(harness.server.current_module(&hidden_name).is_none());
    assert!(harness.server.pending_module(&hidden_name).is_none());

    let loaded_name = atom("activation_hidden_over_current");
    assert_eq!(
        activate_and_commit(&mut harness, loaded_name.as_str(), "current"),
        LoadResult::Loaded,
    );
    let prior = harness
        .server
        .acquire_current_for_dispatch(&loaded_name)
        .expect("the ordinary generation is current");
    let (direct_module, direct_info) = portable_module(loaded_name.as_str(), "hidden");
    let mut direct_claim = harness
        .server
        .reserve_module_activation(direct_module, direct_info, None)
        .expect("one current generation leaves room for a hidden reservation");
    direct_claim
        .prepare_activation(&harness.lease)
        .expect("the second hidden record activates");
    let direct = harness
        .server
        .complete_activated_direct(
            direct_claim
                .into_prepared()
                .expect("the second hidden activation is allocation-complete"),
        )
        .expect("the exact second hidden candidate completes");
    assert!(!Arc::ptr_eq(&prior, &direct));
    assert!(Arc::ptr_eq(
        &prior,
        &harness
            .server
            .acquire_current_for_dispatch(&loaded_name)
            .expect("hidden completion preserves the prior current"),
    ));
    assert!(harness.server.pending_module(&loaded_name).is_none());
    assert!(
        harness
            .server
            .entry(&loaded_name)
            .unwrap()
            .old_module()
            .is_none()
    );
}

#[test]
fn abandoned_pending_purge_normalizes_before_the_next_attempt() {
    let mut harness = ActivationHarness::new();
    let module = "activation_abandoned_purge";
    assert_eq!(
        activate_and_commit(&mut harness, module, "old"),
        LoadResult::Loaded,
    );
    assert_eq!(
        activate_and_commit(&mut harness, module, "current"),
        LoadResult::Upgraded,
    );
    let name = atom(module);
    let abandoned = match prepare_fixture_purge(&mut harness.server, &name) {
        PrepareCallablePurge::Prepared(token) => token,
        other => panic!("old generation must enter pending purge: {other:?}"),
    };
    drop(abandoned);

    let retry = match prepare_fixture_purge(&mut harness.server, &name) {
        PrepareCallablePurge::Prepared(token) => token,
        other => panic!("abandoned pending purge must normalize to Old: {other:?}"),
    };
    drop(retry);
}

#[tokio::test(flavor = "current_thread")]
async fn mutation_rejections_carry_the_exact_reservation_observation() {
    let mut harness = ActivationHarness::new();

    let (load_binary_module, load_binary_info) = portable_module("reserved_load_binary", "run");
    let load_binary_name = load_binary_module.module_name().clone();
    let load_binary_claim = harness
        .server
        .reserve_module_activation(load_binary_module, load_binary_info, None)
        .expect("load-binary test reserves its module");
    let load_binary_retry = match harness.server.load_binary_stage_state(&load_binary_name) {
        LoadBinaryStageState::ActivationReserved(retry) => retry,
        other => panic!("load-binary must return its reservation retry: {other:?}"),
    };
    assert_eq!(load_binary_retry.current_resolution(), None);
    drop(load_binary_claim);
    assert_eq!(
        load_binary_retry.wait().await,
        ModuleActivationResolution::Aborted,
    );

    let (ordinary_module, ordinary_info) = portable_module("reserved_ordinary_purge", "run");
    let ordinary_name = ordinary_module.module_name().clone();
    let ordinary_claim = harness
        .server
        .reserve_module_activation(ordinary_module, ordinary_info, None)
        .expect("ordinary purge test reserves its module");
    let ordinary_retry = match prepare_fixture_purge(&mut harness.server, &ordinary_name) {
        PrepareCallablePurge::ActivationReserved(retry) => retry,
        other => panic!("ordinary purge must return its reservation retry: {other:?}"),
    };
    assert_eq!(ordinary_retry.current_resolution(), None);
    drop(ordinary_claim);
    assert_eq!(
        ordinary_retry.wait().await,
        ModuleActivationResolution::Aborted,
    );

    let (failed_module, failed_info) = portable_module("reserved_failed_on_load", "run");
    let failed_name = failed_module.module_name().clone();
    let failed_claim = harness
        .server
        .reserve_module_activation(failed_module, failed_info, None)
        .expect("failed-on-load purge test reserves its module");
    let failed_retry = match prepare_fixture_failed_purge(&mut harness.server, &failed_name) {
        Err(PrepareFailedOnLoadPurgeError::ActivationReserved { module, retry }) => {
            assert_eq!(module, failed_name);
            retry
        }
        other => panic!("failed-on-load purge must return its reservation retry: {other:?}"),
    };
    assert_eq!(failed_retry.current_resolution(), None);
    drop(failed_claim);
    assert_eq!(
        failed_retry.wait().await,
        ModuleActivationResolution::Aborted,
    );

    assert_eq!(
        activate_and_commit(&mut harness, "reserved_module_nif", "current"),
        LoadResult::Loaded,
    );
    let nif_name = atom("reserved_module_nif");
    let nif_caller = harness
        .server
        .acquire_current_for_dispatch(&nif_name)
        .expect("the module NIF test has one activated caller");
    let (nif_module, nif_info) = portable_module(nif_name.as_str(), "upgrade");
    let nif_claim = harness
        .server
        .reserve_module_activation(nif_module, nif_info, None)
        .expect("module NIF test reserves the caller's module name");
    let nif_retry = match begin_fixture_nif_load(&mut harness.server, &nif_caller) {
        ModuleNifLoadResult::ActivationReserved(retry) => retry,
        other => panic!("module NIF load must return its reservation retry: {other:?}"),
    };
    assert_eq!(nif_retry.current_resolution(), None);
    drop(nif_claim);
    assert_eq!(nif_retry.wait().await, ModuleActivationResolution::Aborted,);
}

#[tokio::test(flavor = "current_thread")]
async fn resolution_between_classification_and_carriage_wakes_every_mutation_retry() {
    let mut harness = ActivationHarness::new();

    let (load_binary_module, load_binary_info) =
        portable_module("resolved_load_binary_probe", "run");
    let load_binary_name = load_binary_module.module_name().clone();
    let load_binary_claim = harness
        .server
        .reserve_module_activation(load_binary_module, load_binary_info, None)
        .expect("load-binary probe reserves its module");
    resolve_module_activation_during_retry_probe(ModuleActivationResolution::Aborted);
    let load_binary_retry = match harness.server.load_binary_stage_state(&load_binary_name) {
        LoadBinaryStageState::ActivationReserved(retry) => retry,
        other => panic!("load-binary probe must carry its classified retry: {other:?}"),
    };
    assert_eq!(
        load_binary_retry.current_resolution(),
        Some(ModuleActivationResolution::Aborted),
    );
    assert_eq!(
        load_binary_retry.wait().await,
        ModuleActivationResolution::Aborted,
    );
    drop(load_binary_claim);

    let (ordinary_module, ordinary_info) = portable_module("resolved_ordinary_purge_probe", "run");
    let ordinary_name = ordinary_module.module_name().clone();
    let ordinary_claim = harness
        .server
        .reserve_module_activation(ordinary_module, ordinary_info, None)
        .expect("ordinary purge probe reserves its module");
    resolve_module_activation_during_retry_probe(ModuleActivationResolution::Aborted);
    let ordinary_retry = match prepare_fixture_purge(&mut harness.server, &ordinary_name) {
        PrepareCallablePurge::ActivationReserved(retry) => retry,
        other => panic!("ordinary purge probe must carry its classified retry: {other:?}"),
    };
    assert_eq!(
        ordinary_retry.current_resolution(),
        Some(ModuleActivationResolution::Aborted),
    );
    assert_eq!(
        ordinary_retry.wait().await,
        ModuleActivationResolution::Aborted,
    );
    drop(ordinary_claim);

    let (failed_module, failed_info) = portable_module("resolved_failed_on_load_probe", "run");
    let failed_name = failed_module.module_name().clone();
    let failed_claim = harness
        .server
        .reserve_module_activation(failed_module, failed_info, None)
        .expect("failed-on-load probe reserves its module");
    resolve_module_activation_during_retry_probe(ModuleActivationResolution::Aborted);
    let failed_retry = match prepare_fixture_failed_purge(&mut harness.server, &failed_name) {
        Err(PrepareFailedOnLoadPurgeError::ActivationReserved { module, retry }) => {
            assert_eq!(module, failed_name);
            retry
        }
        other => panic!("failed-on-load probe must carry its classified retry: {other:?}"),
    };
    assert_eq!(
        failed_retry.current_resolution(),
        Some(ModuleActivationResolution::Aborted),
    );
    assert_eq!(
        failed_retry.wait().await,
        ModuleActivationResolution::Aborted,
    );
    drop(failed_claim);

    assert_eq!(
        activate_and_commit(&mut harness, "resolved_module_nif_probe", "current"),
        LoadResult::Loaded,
    );
    let nif_name = atom("resolved_module_nif_probe");
    let nif_caller = harness
        .server
        .acquire_current_for_dispatch(&nif_name)
        .expect("module NIF probe has one activated caller");
    let (nif_module, nif_info) = portable_module(nif_name.as_str(), "upgrade");
    let nif_claim = harness
        .server
        .reserve_module_activation(nif_module, nif_info, None)
        .expect("module NIF probe reserves the caller's module name");
    resolve_module_activation_during_retry_probe(ModuleActivationResolution::Aborted);
    let nif_retry = match begin_fixture_nif_load(&mut harness.server, &nif_caller) {
        ModuleNifLoadResult::ActivationReserved(retry) => retry,
        other => panic!("module NIF probe must carry its classified retry: {other:?}"),
    };
    assert_eq!(
        nif_retry.current_resolution(),
        Some(ModuleActivationResolution::Aborted),
    );
    assert_eq!(nif_retry.wait().await, ModuleActivationResolution::Aborted,);
    drop(nif_claim);
}

#[test]
fn boot_loaded_claim_cancels_and_commits_only_its_retained_prefix() {
    fn publish(harness: &mut ActivationHarness, name: &str) {
        let (module, mut info) = portable_module(name, "entry");
        if name == "boot_on_load" {
            info.on_load = Some(Mfa::new(atom(name), atom("entry"), 0));
        }
        let mut claim = harness
            .server
            .reserve_module_activation(
                module,
                info,
                Some(LoadedFilename::Path(format!("/boot/{name}.beam").into())),
            )
            .unwrap();
        claim.prepare_activation(&harness.lease).unwrap();
        let token = harness
            .server
            .stage_activated(claim.into_prepared().unwrap())
            .unwrap();
        let position = harness
            .server
            .admit_boot_load_position(token.module())
            .unwrap();
        let notice = harness
            .server
            .prepare_boot_loaded_notification(&token, &position)
            .unwrap()
            .unwrap();
        commit_fixture_module(&mut harness.server, token).unwrap();
        harness
            .server
            .commit_boot_loaded_notification(notice)
            .unwrap();
    }
    let mut harness = ActivationHarness::new();
    harness
        .server
        .prepare_boot_load_plan(&crate::BootScript {
            name: "claim-test".into(),
            version: "1".into(),
            instructions: vec![
                crate::BootInstruction::PrimLoad(vec![
                    atom("boot_first"),
                    atom("boot_first"),
                    atom("boot_on_load"),
                    atom("boot_second"),
                ]),
                crate::BootInstruction::PrimLoad(vec![atom("boot_newer")]),
                crate::BootInstruction::PrimLoad(vec![atom("boot_after_claim")]),
            ],
        })
        .unwrap();
    publish(&mut harness, "boot_first");
    // The real driver issues ensure_loaded even for already-loaded members.
    harness
        .server
        .admit_boot_load_position(&atom("boot_first"))
        .unwrap();
    publish(&mut harness, "boot_on_load");
    publish(&mut harness, "boot_second");
    publish(&mut harness, "boot_newer");
    let retained = harness.server.claim_boot_loaded().unwrap();
    assert!(matches!(
        harness.server.claim_boot_loaded(),
        Err(BootLoadedRejection::Busy)
    ));
    assert_eq!(
        retained
            .entries()
            .map(|entry| entry.module.as_str())
            .collect::<Vec<_>>(),
        [
            "boot_newer",
            "boot_on_load",
            "boot_first",
            "boot_on_load",
            "boot_second"
        ]
    );
    harness.server.cancel_boot_loaded_claim(retained).unwrap();
    let retained = harness.server.claim_boot_loaded().unwrap();
    publish(&mut harness, "boot_after_claim");
    harness.server.commit_boot_loaded_claim(retained).unwrap();
    let suffix = harness.server.claim_boot_loaded().unwrap();
    assert_eq!(
        suffix
            .entries()
            .map(|entry| (entry.module.as_str(), entry.filename.as_path()))
            .collect::<Vec<_>>(),
        [(
            "boot_after_claim",
            std::path::Path::new("/boot/boot_after_claim.beam")
        )]
    );
    harness.server.commit_boot_loaded_claim(suffix).unwrap();
    let empty = harness.server.claim_boot_loaded().unwrap();
    assert_eq!(empty.entries().count(), 0);
    harness.server.cancel_boot_loaded_claim(empty).unwrap();
}

fn begin_fixture_nif_load(
    server: &mut crate::CodeServer,
    module: &ActivatedExecutionModule,
) -> crate::ModuleNifLoadResult {
    let permission = match server.try_code_permission(crate::CodePermissionPurpose::Mutation) {
        crate::CodePermissionAdmission::Acquired(permission) => permission,
        crate::CodePermissionAdmission::Busy(_) => {
            panic!("isolated NIF fixture has no concurrent code permission")
        }
        crate::CodePermissionAdmission::Closed => panic!("NIF fixture code server remains open"),
    };
    server
        .begin_module_nif_load(&mut Some(permission), module)
        .expect("exact fixture mutation permission admits NIF load")
}

fn commit_fixture_module(
    server: &mut crate::CodeServer,
    token: crate::StagedModuleToken,
) -> Result<crate::LoadResult, crate::PendingModuleError> {
    let permission = match server.try_code_permission(crate::CodePermissionPurpose::Mutation) {
        crate::CodePermissionAdmission::Acquired(permission) => permission,
        crate::CodePermissionAdmission::Busy(_) => {
            panic!("isolated fixture mutation is uncontended")
        }
        crate::CodePermissionAdmission::Closed => panic!("fixture code server remains open"),
    };
    let result = server.commit_staged_module(&permission, &mut Some(token));
    permission
        .release()
        .unwrap_or_else(|_| panic!("fixture code permission cleanup must not panic"));
    match result {
        Ok(result) => Ok(result),
        Err(crate::GenerationCommitError::Pending(error)) => Err(error),
        Err(error) => panic!("exact fixture publication permission failed: {error}"),
    }
}

fn prepare_fixture_purge(
    server: &mut crate::CodeServer,
    name: &Atom,
) -> crate::PrepareCallablePurge {
    let permission = match server.try_code_permission(crate::CodePermissionPurpose::Mutation) {
        crate::CodePermissionAdmission::Acquired(permission) => permission,
        crate::CodePermissionAdmission::Busy(_) => panic!("isolated fixture purge is uncontended"),
        crate::CodePermissionAdmission::Closed => panic!("fixture code server remains open"),
    };
    let result = server
        .prepare_old_callable_purge(&permission, name)
        .expect("exact fixture permission admits purge preparation");
    permission
        .release()
        .unwrap_or_else(|_| panic!("fixture purge permission cleanup must not panic"));
    result
}

fn prepare_fixture_failed_purge(
    server: &mut crate::CodeServer,
    name: &Atom,
) -> Result<crate::CallablePurgeToken, crate::PrepareFailedOnLoadPurgeError> {
    let permission = match server.try_code_permission(crate::CodePermissionPurpose::Mutation) {
        crate::CodePermissionAdmission::Acquired(permission) => permission,
        crate::CodePermissionAdmission::Busy(_) => panic!("isolated fixture purge is uncontended"),
        crate::CodePermissionAdmission::Closed => panic!("fixture code server remains open"),
    };
    let result = server.prepare_failed_on_load_purge(&permission, name);
    permission
        .release()
        .unwrap_or_else(|_| panic!("fixture purge permission cleanup must not panic"));
    result
}

struct BindingFixtureBackend(Arc<Mutex<Option<dreamvm_native_code::NativeCodeBackendWitness>>>);
struct BindingFixtureLifecycle;
impl dreamvm_native_code::NativeCodeServiceLifecycle for BindingFixtureLifecycle {
    fn begin_close(&self) {}
}
impl dreamvm_native_code::NativeCodeServiceBackendFactory for BindingFixtureBackend {
    fn build(
        &self,
        _plan: Arc<dreamvm_native_code::VmNativeTextPlan>,
        witness: dreamvm_native_code::NativeCodeBackendWitness,
    ) -> Box<dyn dreamvm_native_code::NativeCodeServiceLifecycle> {
        *self.0.lock().unwrap() = Some(witness);
        Box::new(BindingFixtureLifecycle)
    }
}
fn native_binding_harness() -> (
    ActivationHarness,
    dreamvm_native_code::NativeCodeBackendWitness,
    dreamvm_native_code::NativeCodeServiceOwner,
) {
    use dreamvm_native_code::{
        Fingerprint, NativeCodeServiceFactory, RuntimeIdentity, VmNativeTextPlanExpectation,
    };
    use std::collections::{BTreeMap, BTreeSet};
    // Construction-only fixture ABI inventories. No native product is built.
    let runtime = RuntimeIdentity {
        otp_release: "28".into(),
        runtime_profile: "binding-construction-unit".into(),
        runtime_archives: BTreeMap::new(),
        features: BTreeSet::new(),
        capabilities: BTreeSet::new(),
        helper_abi: Fingerprint::new([1; 32]),
        bif_abi: Fingerprint::new([2; 32]),
    };
    let plan = VmNativeTextPlanExpectation::new(runtime.clone(), BTreeSet::new())
        .bind_runtime("28", "binding-construction-unit", BTreeMap::new())
        .finalize(BTreeSet::new(), runtime.helper_abi, runtime.bif_abi)
        .expect("exact construction plan");
    let witness = Arc::new(Mutex::new(None));
    let mut service =
        NativeCodeServiceFactory::new(BindingFixtureBackend(Arc::clone(&witness))).build(plan);
    let mut harness = ActivationHarness::new();
    harness.server = CodeServer::new_with_native_code(
        harness.server.domain.identity.clone(),
        Arc::clone(&harness.atoms),
        service.take_code_server_grant().expect("one service grant"),
    );
    let backend = witness
        .lock()
        .unwrap()
        .take()
        .expect("actual factory issued backend half");
    (harness, backend, service)
}
fn publish_native_binding_fixture(harness: &mut ActivationHarness, name: &str, function: &str) {
    let (module, info) = portable_module(name, function);
    let mut claim = harness
        .server
        .reserve_module_activation(module, info, None)
        .expect("reserve real generation transaction");
    claim
        .prepare_activation(&harness.lease)
        .expect("activate exact module");
    let token = harness
        .server
        .stage_activated(claim.into_prepared().expect("prepared owner"))
        .expect("stage owner");
    let crate::CodePermissionAdmission::Acquired(permission) = harness
        .server
        .try_code_permission(crate::CodePermissionPurpose::Mutation)
    else {
        panic!("isolated mutation")
    };
    let mut tokens = vec![token];
    let (_, completion) = harness
        .server
        .prepare_staged_modules_for_publication(&permission, &mut tokens)
        .expect("complete publication prevalidation")
        .commit_and_seal();
    assert!(matches!(
        completion,
        GenerationSealCompletion::Sealed { .. }
    ));
    permission
        .release()
        .expect("release publication permission");
}

#[test]
fn native_generation_binding_one_shot_and_exact_module_survive_server_close() {
    let (mut harness, backend, _service) = native_binding_harness();
    let name = atom("native_binding_once");
    publish_native_binding_fixture(&mut harness, name.as_str(), "first");
    let callable = harness
        .server
        .admit_current_module(&name)
        .expect("exact callable lease");
    let claim = harness
        .server
        .prepare_native_generation_binding(&callable, backend.prepare_generation_join())
        .expect("exact claim");
    assert_eq!(
        harness
            .server
            .prepare_native_generation_binding(&callable, backend.prepare_generation_join())
            .unwrap_err()
            .reason,
        NativeGenerationBindingRejection::AlreadyIssued
    );
    let admission = harness
        .server
        .finish_native_generation_binding(claim)
        .expect("late exact join");
    assert!(std::ptr::eq(admission.module(), callable.module()));
    assert!(admission.matches_callable_activation(&callable));
    publish_native_binding_fixture(&mut harness, name.as_str(), "replacement");
    let replacement = harness.server.admit_current_module(&name).unwrap();
    assert!(!admission.matches_callable_activation(&replacement));
    let (mut foreign, _foreign_backend, _foreign_service) = native_binding_harness();
    publish_native_binding_fixture(&mut foreign, name.as_str(), "first");
    let foreign_callable = foreign.server.admit_current_module(&name).unwrap();
    assert!(!admission.matches_callable_activation(&foreign_callable));
    harness.server.close();
    assert!(std::ptr::eq(admission.module(), callable.module()));
    assert!(admission.matches_callable_activation(&callable));
    assert_eq!(
        harness
            .server
            .prepare_native_generation_binding(&callable, backend.prepare_generation_join())
            .unwrap_err()
            .reason,
        NativeGenerationBindingRejection::Closed
    );
}

#[test]
fn native_generation_admission_revalidation_tracks_exact_live_route() {
    let (mut harness, backend, _service) = native_binding_harness();
    let name = atom("native_binding_revalidate");
    publish_native_binding_fixture(&mut harness, name.as_str(), "first");
    let old_callable = harness.server.admit_current_module(&name).unwrap();
    let claim = harness
        .server
        .prepare_native_generation_binding(&old_callable, backend.prepare_generation_join())
        .expect("first exact generation grant");
    let admission = harness
        .server
        .finish_native_generation_binding(claim)
        .expect("first exact generation admission");

    harness
        .server
        .revalidate_native_generation_admission(
            &old_callable,
            &admission,
            backend.prepare_generation_join(),
        )
        .expect("current route admits a later artifact view");
    assert_eq!(
        harness
            .server
            .prepare_native_generation_binding(&old_callable, backend.prepare_generation_join())
            .unwrap_err()
            .reason,
        NativeGenerationBindingRejection::AlreadyIssued,
        "revalidation consumes no second generation grant"
    );

    publish_native_binding_fixture(&mut harness, name.as_str(), "replacement");
    harness
        .server
        .revalidate_native_generation_admission(
            &old_callable,
            &admission,
            backend.prepare_generation_join(),
        )
        .expect("the exact still-open old route remains callable");

    let PrepareCallablePurge::Prepared(token) = prepare_fixture_purge(&mut harness.server, &name)
    else {
        panic!("exact old purge prepares")
    };
    assert_eq!(
        harness
            .server
            .revalidate_native_generation_admission(
                &old_callable,
                &admission,
                backend.prepare_generation_join(),
            )
            .unwrap_err()
            .reason,
        NativeGenerationBindingRejection::PurgeClosed
    );
    let crate::CodePermissionAdmission::Acquired(permission) = harness
        .server
        .try_code_permission(crate::CodePermissionPurpose::Mutation)
    else {
        panic!("isolated purge abort")
    };
    harness
        .server
        .abort_old_callable_purge(&permission, &mut Some(token))
        .expect("abort restores the open old route");
    permission.release().expect("release purge permission");
    harness
        .server
        .revalidate_native_generation_admission(
            &old_callable,
            &admission,
            backend.prepare_generation_join(),
        )
        .expect("revalidation observes the reopened route revision");

    let (mut foreign, _foreign_backend, _foreign_service) = native_binding_harness();
    publish_native_binding_fixture(&mut foreign, name.as_str(), "first");
    let foreign_callable = foreign.server.admit_current_module(&name).unwrap();
    assert_eq!(
        harness
            .server
            .revalidate_native_generation_admission(
                &foreign_callable,
                &admission,
                backend.prepare_generation_join(),
            )
            .unwrap_err()
            .reason,
        NativeGenerationBindingRejection::ForeignGeneration
    );
    let refusal = foreign
        .server
        .revalidate_native_generation_admission(
            &old_callable,
            &admission,
            backend.prepare_generation_join(),
        )
        .unwrap_err();
    assert_eq!(
        refusal.reason,
        NativeGenerationBindingRejection::ForeignService
    );
    harness
        .server
        .revalidate_native_generation_admission(&old_callable, &admission, refusal.request)
        .expect("foreign-service refusal preserves the fresh request");
}

#[test]
fn native_generation_binding_foreign_service_refusal_preserves_request() {
    let (mut first, backend, _first_service) = native_binding_harness();
    let (mut second, _other_backend, _second_service) = native_binding_harness();
    let name = atom("native_binding_foreign");
    publish_native_binding_fixture(&mut first, name.as_str(), "first");
    publish_native_binding_fixture(&mut second, name.as_str(), "second");
    let callable = second.server.admit_current_module(&name).unwrap();
    let refusal = second
        .server
        .prepare_native_generation_binding(&callable, backend.prepare_generation_join())
        .unwrap_err();
    assert_eq!(
        refusal.reason,
        NativeGenerationBindingRejection::ForeignService
    );
    let own_callable = first.server.admit_current_module(&name).unwrap();
    let claim = first
        .server
        .prepare_native_generation_binding(&own_callable, refusal.request)
        .expect("original request still joins original service");
    drop(
        first
            .server
            .finish_native_generation_binding(claim)
            .expect("foreign refusal consumed no grant"),
    );
}

#[test]
fn native_generation_binding_late_route_change_and_purge_close_refuse() {
    let (mut harness, backend, _service) = native_binding_harness();
    let name = atom("native_binding_late");
    publish_native_binding_fixture(&mut harness, name.as_str(), "first");
    let old_callable = harness.server.admit_current_module(&name).unwrap();
    let claim = harness
        .server
        .prepare_native_generation_binding(&old_callable, backend.prepare_generation_join())
        .unwrap();
    publish_native_binding_fixture(&mut harness, name.as_str(), "second");
    assert_eq!(
        harness
            .server
            .finish_native_generation_binding(claim)
            .unwrap_err()
            .reason,
        NativeGenerationBindingRejection::Stale
    );
    let current = harness.server.admit_current_module(&name).unwrap();
    drop(
        harness
            .server
            .prepare_native_generation_binding(&current, backend.prepare_generation_join())
            .expect("new current has independent grant"),
    );
    let PrepareCallablePurge::Prepared(_purge) = prepare_fixture_purge(&mut harness.server, &name)
    else {
        panic!("exact old purge prepares")
    };
    assert_eq!(
        harness
            .server
            .prepare_native_generation_binding(&old_callable, backend.prepare_generation_join())
            .unwrap_err()
            .reason,
        NativeGenerationBindingRejection::PurgeClosed
    );
}

#[test]
fn native_generation_binding_old_open_revalidates_pending_purge() {
    let (mut harness, backend, _service) = native_binding_harness();
    let name = atom("native_binding_old");
    publish_native_binding_fixture(&mut harness, name.as_str(), "first");
    let callable = harness.server.admit_current_module(&name).unwrap();
    publish_native_binding_fixture(&mut harness, name.as_str(), "second");
    let claim = harness
        .server
        .prepare_native_generation_binding(&callable, backend.prepare_generation_join())
        .expect("exact open old route");
    let PrepareCallablePurge::Prepared(_purge) = prepare_fixture_purge(&mut harness.server, &name)
    else {
        panic!("exact old purge prepares")
    };
    assert_eq!(
        harness
            .server
            .finish_native_generation_binding(claim)
            .unwrap_err()
            .reason,
        NativeGenerationBindingRejection::PurgeClosed
    );
}

#[test]
fn native_generation_binding_idle_claim_and_admission_do_not_pin_activations() {
    let (mut harness, backend, _service) = native_binding_harness();
    let name = atom("native_binding_idle");
    publish_native_binding_fixture(&mut harness, name.as_str(), "first");
    let callable = harness.server.admit_current_module(&name).unwrap();
    let claim = harness
        .server
        .prepare_native_generation_binding(&callable, backend.prepare_generation_join())
        .unwrap();
    assert_eq!(
        harness
            .server
            .callable_generation_snapshot(&name, ModuleGeneration::Current)
            .unwrap()
            .live_leases,
        1
    );
    drop(callable);
    assert_eq!(
        harness
            .server
            .callable_generation_snapshot(&name, ModuleGeneration::Current)
            .unwrap()
            .live_leases,
        0
    );
    let admission = harness
        .server
        .finish_native_generation_binding(claim)
        .expect("weak claim resolves exact retained callable allocation");
    publish_native_binding_fixture(&mut harness, name.as_str(), "second");
    let old = harness
        .server
        .modules
        .get(&name)
        .unwrap()
        .old_callable()
        .unwrap();
    assert!(
        !old.has_live_leases(),
        "idle service binding does not enter actual activation predicate"
    );
    let activation = CallableGenerationLease {
        record: Arc::clone(old.record()),
    };
    assert!(
        harness
            .server
            .modules
            .get(&name)
            .unwrap()
            .old_callable()
            .unwrap()
            .has_live_leases(),
        "actual invocation remains an active holder"
    );
    drop(activation);
    assert!(
        !harness
            .server
            .modules
            .get(&name)
            .unwrap()
            .old_callable()
            .unwrap()
            .has_live_leases()
    );
    let PrepareCallablePurge::Prepared(token) = prepare_fixture_purge(&mut harness.server, &name)
    else {
        panic!("idle binding permits old purge admission")
    };
    let crate::CodePermissionAdmission::Acquired(permission) = harness
        .server
        .try_code_permission(crate::CodePermissionPurpose::Mutation)
    else {
        panic!("isolated purge mutation")
    };
    harness
        .server
        .complete_old_callable_purge(&permission, &mut Some(token))
        .expect("old purge completes while idle binding owns only exact module");
    permission.release().expect("release purge permission");
    assert!(!harness.server.has_old_code(&name));
    assert_eq!(admission.module().module().module_name(), &name);
}

#[test]
fn native_generation_binding_purge_abort_invalidates_prior_claim() {
    let (mut harness, backend, _service) = native_binding_harness();
    let name = atom("native_binding_purge_aba");
    publish_native_binding_fixture(&mut harness, name.as_str(), "first");
    let callable = harness.server.admit_current_module(&name).unwrap();
    publish_native_binding_fixture(&mut harness, name.as_str(), "second");
    let claim = harness
        .server
        .prepare_native_generation_binding(&callable, backend.prepare_generation_join())
        .unwrap();
    let before = harness
        .server
        .committed_generation_snapshot(&name, ModuleGeneration::Old)
        .unwrap();
    let PrepareCallablePurge::Prepared(token) = prepare_fixture_purge(&mut harness.server, &name)
    else {
        panic!("exact old cutoff")
    };
    let crate::CodePermissionAdmission::Acquired(permission) = harness
        .server
        .try_code_permission(crate::CodePermissionPurpose::Mutation)
    else {
        panic!("isolated abort mutation")
    };
    harness
        .server
        .abort_old_callable_purge(&permission, &mut Some(token))
        .expect("actual old route reopens");
    permission.release().expect("release abort permission");
    let after = harness
        .server
        .committed_generation_snapshot(&name, ModuleGeneration::Old)
        .unwrap();
    assert_eq!(after.state, Some(CommittedGenerationLifecycle::Old));
    assert!(after.revision > before.revision);
    assert_eq!(
        harness
            .server
            .finish_native_generation_binding(claim)
            .unwrap_err()
            .reason,
        NativeGenerationBindingRejection::Stale
    );
}

#[test]
fn native_generation_binding_cutoff_revision_exhaustion_fails_closed() {
    let (mut harness, backend, _service) = native_binding_harness();
    let name = atom("native_binding_revision_limit");
    publish_native_binding_fixture(&mut harness, name.as_str(), "first");
    let callable = harness.server.admit_current_module(&name).unwrap();
    publish_native_binding_fixture(&mut harness, name.as_str(), "second");
    let record = &harness
        .server
        .modules
        .get(&name)
        .unwrap()
        .old
        .as_ref()
        .unwrap()
        .native_generation
        .as_ref()
        .unwrap()
        .record;
    record.lifecycle.lock().unwrap().revision = u64::MAX;
    let PrepareCallablePurge::Prepared(_token) = prepare_fixture_purge(&mut harness.server, &name)
    else {
        panic!("actual cutoff remains callable purge authority")
    };
    let after = harness
        .server
        .committed_generation_snapshot(&name, ModuleGeneration::Old)
        .unwrap();
    assert!(after.revision_exhausted);
    assert_eq!(after.state, Some(CommittedGenerationLifecycle::Retired));
    assert!(
        harness
            .server
            .prepare_native_generation_binding(&callable, backend.prepare_generation_join())
            .is_err()
    );
}

#[test]
fn callable_generation_observer_does_not_pin_old_generation() {
    let (mut harness, _backend, _service) = native_binding_harness();
    let name = atom("callable_observer");
    publish_native_binding_fixture(&mut harness, name.as_str(), "first");
    let callable = harness.server.admit_current_module(&name).unwrap();
    let observer = callable.observe();
    assert!(observer.matches(&callable));
    assert!(observer.is_alive());
    publish_native_binding_fixture(&mut harness, name.as_str(), "second");
    let replacement = harness.server.admit_current_module(&name).unwrap();
    assert!(!observer.matches(&replacement));
    drop(callable);
    assert_eq!(
        harness
            .server
            .callable_generation_snapshot(&name, ModuleGeneration::Old)
            .unwrap()
            .live_leases,
        0
    );
    let PrepareCallablePurge::Prepared(token) = prepare_fixture_purge(&mut harness.server, &name)
    else {
        panic!("passive observer permits old purge admission")
    };
    let crate::CodePermissionAdmission::Acquired(permission) = harness
        .server
        .try_code_permission(crate::CodePermissionPurpose::Mutation)
    else {
        panic!("isolated observer law acquires purge permission")
    };
    harness
        .server
        .complete_old_callable_purge(&permission, &mut Some(token))
        .expect("passive observer permits exact old purge completion");
    permission.release().expect("release purge permission");
    assert!(!harness.server.has_old_code(&name));
    assert!(!observer.is_alive());
}

fn current_native_record(server: &CodeServer, name: &Atom) -> Arc<GenerationRecord> {
    Arc::clone(
        &server
            .modules
            .get(name)
            .and_then(|entry| entry.native_generation.as_ref())
            .expect("the current generation holds a native seal")
            .record,
    )
}

fn state_of(record: &GenerationRecord) -> Option<CommittedGenerationLifecycle> {
    record.snapshot().state
}

#[test]
fn delete_rollback_and_purge_drive_distinct_native_lifecycles() {
    let (mut harness, _backend, _service) = native_binding_harness();
    let permission = |server: &mut CodeServer| {
        let crate::CodePermissionAdmission::Acquired(permission) =
            server.try_code_permission(crate::CodePermissionPurpose::Mutation)
        else {
            panic!("isolated lifecycle mutation")
        };
        permission
    };

    let deleted = atom("native_lifecycle_delete");
    publish_native_binding_fixture(&mut harness, deleted.as_str(), "only");
    let server = &mut harness.server;
    let deleted_record = current_native_record(server, &deleted);
    let held = permission(server);
    assert_eq!(
        server.delete_current(&held, &deleted),
        Ok(DeleteResult::Deleted)
    );
    held.release().expect("release delete permission");
    assert_eq!(
        state_of(&deleted_record),
        Some(CommittedGenerationLifecycle::Old)
    );
    server.complete_old_callable_purge_for_test(&deleted);
    assert_eq!(
        state_of(&deleted_record),
        Some(CommittedGenerationLifecycle::Retired)
    );

    let name = atom("native_lifecycle_rollback");
    publish_native_binding_fixture(&mut harness, name.as_str(), "first");
    let server = &mut harness.server;
    let restored_record = current_native_record(server, &name);
    publish_native_binding_fixture(&mut harness, name.as_str(), "second");
    let server = &mut harness.server;
    let replaced_record = current_native_record(server, &name);
    assert_eq!(
        state_of(&restored_record),
        Some(CommittedGenerationLifecycle::Old)
    );
    let held = permission(server);
    assert_eq!(
        server.rollback_to_old(&held, &name),
        Ok(RollbackResult::RolledBack)
    );
    held.release().expect("release rollback permission");
    assert_eq!(
        state_of(&replaced_record),
        Some(CommittedGenerationLifecycle::Retired)
    );
    assert_eq!(
        state_of(&restored_record),
        Some(CommittedGenerationLifecycle::Current)
    );
}

/// Every change to what a module name resolves to advances the callable epoch,
/// and reads do not. A cache of resolved remote calls trusts nothing else.
#[test]
fn callable_epoch_advances_on_every_callable_write_and_only_then() {
    let mut harness = ActivationHarness::new();
    let epoch = |harness: &ActivationHarness| {
        harness
            .server
            .callable_epoch()
            .load(std::sync::atomic::Ordering::Acquire)
    };
    let permission = |server: &mut CodeServer| {
        let crate::CodePermissionAdmission::Acquired(permission) =
            server.try_code_permission(crate::CodePermissionPurpose::Mutation)
        else {
            panic!("isolated epoch mutation")
        };
        permission
    };
    let name = atom("epoch_probe");

    let start = epoch(&harness);
    assert_eq!(
        activate_and_commit(&mut harness, "epoch_probe", "first"),
        LoadResult::Loaded
    );
    let after_first_load = epoch(&harness);
    assert!(after_first_load > start, "first load installs a callable");

    // Reads leave the epoch alone, or the cache never hits.
    let _ = harness.server.admit_current_module(&name);
    let _ = harness.server.is_loaded(&name);
    assert_eq!(epoch(&harness), after_first_load);

    assert_eq!(
        activate_and_commit(&mut harness, "epoch_probe", "second"),
        LoadResult::Upgraded
    );
    let after_upgrade = epoch(&harness);
    assert!(
        after_upgrade > after_first_load,
        "upgrade replaces the callable"
    );

    let server = &mut harness.server;
    let held = permission(server);
    assert_eq!(
        server.rollback_to_old(&held, &name),
        Ok(RollbackResult::RolledBack)
    );
    held.release().expect("release rollback permission");
    let after_rollback = epoch(&harness);
    assert!(
        after_rollback > after_upgrade,
        "rollback restores the old callable"
    );

    let server = &mut harness.server;
    let held = permission(server);
    assert_eq!(
        server.delete_current(&held, &name),
        Ok(DeleteResult::Deleted)
    );
    held.release().expect("release delete permission");
    let after_delete = epoch(&harness);
    assert!(after_delete > after_rollback, "delete removes the callable");
    assert!(harness.server.admit_current_module(&name).is_none());

    harness.server.complete_old_callable_purge_for_test(&name);
    assert_eq!(
        activate_and_commit(&mut harness, "epoch_probe", "third"),
        LoadResult::Loaded
    );
    assert!(
        epoch(&harness) > after_delete,
        "a load after a delete installs a callable"
    );
}

/// Permanent links observe only current code and never retain idle leases.
#[test]
fn export_links_follow_current_without_unrelated_load_invalidation() {
    let mut harness = ActivationHarness::new();
    let target = atom("link_target");
    let links = Arc::clone(&harness.server.links);
    let link = links.intern_export(&target, &atom("first"), 0);
    assert!(link.admit().is_none());
    activate_and_commit(&mut harness, "link_target", "first");
    let (first, entry_ip) = link.admit().expect("published exported target");
    assert_eq!(
        first
            .module()
            .module()
            .resolve_exported_function(&atom("first"), 0),
        Some(entry_ip)
    );
    assert_eq!(
        harness
            .server
            .callable_generation_snapshot(&target, ModuleGeneration::Current)
            .unwrap()
            .live_leases,
        1
    );
    assert!(first.module().module_link().matches(&first));
    drop(first);
    assert_eq!(
        harness
            .server
            .callable_generation_snapshot(&target, ModuleGeneration::Current)
            .unwrap()
            .live_leases,
        0
    );
    activate_and_commit(&mut harness, "unrelated_link_target", "run");
    let (first, _) = link
        .cached_admit()
        .expect("unrelated publication leaves link warm");
    activate_and_commit(&mut harness, "link_target", "second");
    assert!(first.observe().is_alive(), "old remains physically owned");
    assert!(
        link.cached_admit().is_none(),
        "a warm old resolution is unavailable"
    );
    assert!(link.admit().is_none(), "current does not export first/0");
    assert!(link.entry_for_current(&first).is_none());
    assert!(
        !first.module().module_link().matches(&first),
        "a retained old owner cannot reuse the current self link"
    );
    drop(first);
    let PrepareCallablePurge::Prepared(token) = prepare_fixture_purge(&mut harness.server, &target)
    else {
        panic!("prepare old purge")
    };
    let crate::CodePermissionAdmission::Acquired(permission) = harness
        .server
        .try_code_permission(crate::CodePermissionPurpose::Mutation)
    else {
        panic!("purge permission")
    };
    harness
        .server
        .complete_old_callable_purge(&permission, &mut Some(token))
        .unwrap();
    permission.release().unwrap();
    assert!(!harness.server.has_old_code(&target));
    let current = links
        .with_module_cell(&target, |cell| cell.admit())
        .flatten()
        .unwrap();
    assert!(current.module().module_link().matches(&current));
    drop(harness.server);
    assert!(!current.module().module_link().matches(&current));
    assert!(
        current.observe().is_alive(),
        "active owner survives registry retirement"
    );
    assert!(
        links
            .with_module_cell(&target, |cell| cell.admit())
            .flatten()
            .is_none(),
        "retired registry cannot mint new leases"
    );
    assert!(link.admit().is_none());
}

#[test]
fn call_import_routes_keep_distinct_explicit_provider_hints() {
    use dreamvm_ir::{ExtFunc, Instruction, LabelOffsets, PortableModuleAtomImage};
    let mut harness = ActivationHarness::new();
    activate_and_commit(&mut harness, "hint_target", "run");
    let atoms =
        PortableModuleAtomImage::new(vec![atom("hint_caller"), atom("hint_target"), atom("run")])
            .unwrap();
    let name = atoms.locus_of(&atom("hint_caller")).unwrap();
    let target = atoms.locus_of(&atom("hint_target")).unwrap();
    let function = atoms.locus_of(&atom("run")).unwrap();
    let unhinted = ExtFunc::new(target, function, 0);
    let mut hinted = unhinted.clone();
    hinted.set_bif_ref(BifRef::new(7));
    let mut process = unhinted.clone();
    process.set_process_bif(3);
    let module = Arc::new(DreamModule::with_defaults(
        atoms,
        name,
        vec![],
        [unhinted.clone(), hinted, process, unhinted]
            .into_iter()
            .map(|dest| Instruction::CallExt { arity: 0, dest })
            .collect(),
        LabelOffsets::new(),
    ));
    let info = module.loaded_info();
    activate_portable_and_commit(&mut harness, module, info);
    let lease = harness
        .server
        .admit_current_module(&atom("hint_caller"))
        .unwrap();
    let module = lease.module();
    let target = |offset: usize| match &module.module().instructions[offset] {
        Instruction::CallExt { dest, .. } => dest,
        _ => unreachable!(),
    };
    let first = module.call_import(target(0)).unwrap();
    first.record_route(1);
    assert_eq!(
        module.call_import(target(3)).unwrap().route(),
        1,
        "identical provider authority shares its fact"
    );
    assert_eq!(
        module.call_import(target(1)).unwrap().route(),
        0,
        "static hint cannot inherit unhinted PureUser"
    );
    assert_eq!(
        module.call_import(target(2)).unwrap().route(),
        0,
        "process hint cannot inherit unhinted PureUser"
    );
    assert!(
        std::ptr::eq(
            first.export(),
            module.call_import(target(1)).unwrap().export()
        ),
        "MFA export authority remains shared"
    );
    let mut stale = target(1).clone();
    stale.import_index = target(0).import_index;
    assert!(
        module.call_import(&stale).is_none(),
        "lookup rejects an explicit hint paired with another route slot"
    );
    assert!(
        !first.native_resolution_is_warm(0),
        "zero is not an implicit positive observation"
    );
    assert!(first.export().admit().is_some());
    let epoch = harness.server.callable_epoch().load(Ordering::Acquire);
    first.record_native_resolution(epoch);
    assert!(first.native_resolution_is_warm(epoch));
    assert!(
        !module
            .call_import(target(1))
            .unwrap()
            .native_resolution_is_warm(epoch),
        "shared export warmth cannot qualify another import"
    );
    activate_and_commit(&mut harness, "native_epoch_unrelated", "run");
    let next = harness.server.callable_epoch().load(Ordering::Acquire);
    assert!(next > epoch);
    assert!(
        first.export().cached_admit().is_some(),
        "ordinary resolution stays warm"
    );
    assert!(
        !first.native_resolution_is_warm(next),
        "native warmth expires independently"
    );
    first.record_native_resolution(next);
    assert!(first.native_resolution_is_warm(next));
}

#[test]
fn call_links_decline_partial_atomic_publication() {
    for joined in [false, true] {
        check_partial_atomic_publication(joined);
    }
}

fn check_partial_atomic_publication(joined: bool) {
    let mut harness = ActivationHarness::new();
    let names = [atom("batch_link_a"), atom("batch_link_b")];
    let links = Arc::clone(&harness.server.links);
    let exports = names
        .each_ref()
        .map(|name| links.intern_export(name, &atom("run"), 0));
    for name in &names {
        activate_and_commit(&mut harness, name.as_str(), "run");
    }
    let old = exports.each_ref().map(|link| link.admit().unwrap().0);
    let mut tokens = Vec::new();
    for name in &names {
        let (module, info) = portable_module(name.as_str(), "run");
        let mut claim = harness
            .server
            .reserve_module_activation(module, info, None)
            .unwrap();
        claim.prepare_activation(&harness.lease).unwrap();
        tokens.push(
            harness
                .server
                .stage_activated(claim.into_prepared().unwrap())
                .unwrap(),
        );
    }
    let crate::CodePermissionAdmission::Acquired(permission) = harness
        .server
        .try_code_permission(crate::CodePermissionPurpose::Mutation)
    else {
        panic!("isolated batch acquires publication permission")
    };
    let joined_publication = joined.then(|| harness.server.suspend_call_link_admission());
    let mut observed_partial = false;
    let (_, receipt) = harness
        .server
        .prepare_staged_modules_for_publication(&permission, &mut tokens)
        .unwrap()
        .commit_observing(|index| {
            if index != 0 {
                return;
            }
            observed_partial = true;
            for (offset, link) in exports.iter().enumerate() {
                // This executes between actual member commits while the writer
                // retains the registry. A direct link must defer to that lock.
                assert!(link.admit().is_none(), "partial batch export {offset}");
                assert!(
                    link.cached_admit().is_none(),
                    "partial cached export {offset}"
                );
                assert!(link.entry_for_current(&old[offset]).is_none());
                assert!(!old[offset].module().module_link().matches(&old[offset]));
                assert!(
                    links
                        .with_module_cell(&names[offset], |cell| cell.admit())
                        .flatten()
                        .is_none()
                );
            }
        });
    assert!(
        observed_partial,
        "observe the actual member-commit boundary"
    );
    harness
        .server
        .finish_generation_publication(receipt)
        .unwrap();
    if joined {
        assert!(
            exports.iter().all(|link| link.admit().is_none()),
            "the scheduler join remains closed after the nested code-server scope"
        );
    }
    drop(joined_publication);
    for (offset, link) in exports.iter().enumerate() {
        let (current, _) = link.admit().expect("the complete cohort admits");
        assert!(!old[offset].observe().matches(&current));
        assert!(current.module().module_link().matches(&current));
    }
    permission.release().unwrap();
}

#[test]
fn parallel_batch_preparation_preserves_first_failure_and_aborts_mixed_claims() {
    let mut owner = ActivationHarness::new();
    let foreign = ActivationHarness::new();
    let names = [
        atom("parallel_first"),
        atom("parallel_second"),
        atom("parallel_third"),
    ];
    let reserve = |owner: &mut ActivationHarness| {
        owner
            .server
            .reserve_module_activation_batch(
                names
                    .iter()
                    .map(|name| portable_module(name.as_str(), "run"))
                    .map(|(module, info)| (module, info, None))
                    .collect(),
            )
            .unwrap()
    };
    let mut batch = reserve(&mut owner);
    // Distinct failures distinguish authored order from worker completion order.
    batch.claims[0].domain = CodeServerVmDomain {
        identity: foreign.server.vm_identity_domain().clone(),
        atoms: Arc::clone(&foreign.atoms),
    };
    batch.claims[1]
        .control
        .resolve(ModuleActivationResolution::Aborted);
    let rejected = match batch.prepare_all(&owner.lease) {
        Ok(_) => panic!("the first authored failure rejects the batch"),
        Err(rejected) => rejected,
    };
    assert!(matches!(
        rejected.failure(),
        ModuleActivationBatchPreparationFailure::Activation(
            ModuleActivationFailure::ForeignVmLease
        )
    ));
    let (_, mut batch) = rejected.into_failure_and_batch();
    owner
        .server
        .abort_module_activation_batch(&mut batch)
        .unwrap();
    drop(batch);
    assert!(
        names
            .iter()
            .all(|name| owner.server.module_activation_retry(name).is_none())
    );

    // A later image failure must retain the fully bound successful prefix
    // until the same all-or-none abort retires every original claim.
    let batch = reserve(&mut owner);
    batch.claims[1]
        .control
        .resolve(ModuleActivationResolution::Aborted);
    let rejected = match batch.prepare_all(&owner.lease) {
        Ok(_) => panic!("the later image failure rejects the whole batch"),
        Err(rejected) => rejected,
    };
    assert!(matches!(
        rejected.failure(),
        ModuleActivationBatchPreparationFailure::Activation(
            ModuleActivationFailure::TerminalReservation { .. }
        )
    ));
    let (_, mut batch) = rejected.into_failure_and_batch();
    assert!(matches!(
        batch.claims[0].preparation,
        activation::ModuleActivationPreparation::Activated(_)
    ));
    owner
        .server
        .abort_module_activation_batch(&mut batch)
        .unwrap();
    drop(batch);

    let mut batch = reserve(&mut owner);
    let retries: Vec<_> = names
        .iter()
        .map(|name| owner.server.module_activation_retry(name).unwrap())
        .collect();
    let lease = owner.lease.scoped_module_activation_lease();
    let (first, later) = batch.claims.split_at_mut(1);
    // Force the later success to exist before the earlier failure, without
    // depending on OS scheduling or the host's available worker count.
    std::thread::scope(|scope| {
        scope
            .spawn(|| later[0].prepare_activation_scoped(lease).unwrap())
            .join()
            .unwrap();
        first[0]
            .control
            .resolve(ModuleActivationResolution::Aborted);
        assert!(matches!(
            first[0].prepare_activation_scoped(lease),
            Err(ModuleActivationFailure::TerminalReservation { .. })
        ));
    });
    assert!(matches!(
        batch.claims[1].preparation,
        activation::ModuleActivationPreparation::Activated(_)
    ));
    owner
        .server
        .abort_module_activation_batch(&mut batch)
        .unwrap();
    assert!(
        retries
            .iter()
            .all(|retry| retry.current_resolution() == Some(ModuleActivationResolution::Aborted))
    );
    drop(batch);
    let activated = reserve(&mut owner).prepare_all(&owner.lease).unwrap();
    assert_eq!(activated.candidates.len(), names.len());
    assert!(
        activated
            .candidates
            .iter()
            .zip(&names)
            .all(|(candidate, name)| &candidate.module_name == name)
    );
}
