//! VM-local, exact-generation lifecycle for module-keyed Rustler registrations.
//!
//! These are DREAM-owned registry invariants, so constructed modules are the
//! right evidence. The BEAM-visible direct-call and apply behavior is covered
//! by the ported-NIF differential fixture.

use std::sync::Arc;

use dreamvm_bif_traits::BifDeclaration;
use dreamvm_code_server::nif_interception::{
    ModuleNifInterception, SelectedModuleNifLoadInterception, VerifiedAgainst,
};
use dreamvm_code_server::{
    ActivatedExecutionModule, CallableGenerationLease, CodeServer, DeleteResult, LoadResult,
    ModuleNifLoadResult, PrepareCallablePurge, RollbackResult, StagedModuleToken,
};
use dreamvm_ir::DreamModule;
use dreamvm_loader::LoadedModuleInfo;
use dreamvm_resources::{
    NativeLoadTimeslice, NativeResourceDeclaration, NativeResourceRegistration,
};
use erly_symbols::Atom;

mod support;

const MODULE: &str = "Elixir.DreamvmNifLifecycle.Native";
const UNOWNED_MODULE: &str = "Elixir.DreamvmNifLifecycle.Unowned";
const RESOURCE_ONLY_MODULE: &str = "Elixir.DreamvmNifLifecycle.ResourceOnly";
const CALLBACK_ONLY_MODULE: &str = "Elixir.DreamvmNifLifecycle.CallbackOnly";

fn complete_old(server: &mut CodeServer, module: &Atom) {
    let PrepareCallablePurge::Prepared(token) = server.prepare_old_callable_purge(module) else {
        panic!("the test module must have one old generation to purge");
    };
    server
        .complete_old_callable_purge(token)
        .expect("the exact prepared purge completes");
}

struct RegisteredOnly;

fn callback_only(
    _transaction: &mut dreamvm_resources::NativeResourceTransaction,
    _resource_domain: &Arc<dreamvm_resources::NativeResourceDomain>,
    _timeslice: &mut dyn NativeLoadTimeslice,
    _process: &mut dyn dreamvm_bif_traits::NifLoadProcessEnv,
    _load_info: dreamvm_bif_traits::NifLoadTermDocument,
) -> bool {
    true
}

dreamvm_code_server::inventory::submit! {
    ModuleNifInterception {
        module: MODULE,
        native_impl: "module-nif-lifecycle-test",
        verified_against: VerifiedAgainst {
            provenance: "module NIF lifecycle test",
            min: "0.1.0",
            max: "0.1.0",
        },
    }
}

dreamvm_code_server::inventory::submit! {
    ModuleNifInterception {
        module: RESOURCE_ONLY_MODULE,
        native_impl: "module-nif-lifecycle-test",
        verified_against: VerifiedAgainst {
            provenance: "resource-only lifecycle test",
            min: "0.1.0",
            max: "0.1.0",
        },
    }
}

dreamvm_code_server::inventory::submit! {
    NativeResourceDeclaration {
        module: RESOURCE_ONLY_MODULE,
        native_impl: "module-nif-lifecycle-test",
        registration: NativeResourceRegistration::new::<RegisteredOnly>()
            .with_name("registered-only"),
    }
}

dreamvm_code_server::inventory::submit! {
    ModuleNifInterception {
        module: CALLBACK_ONLY_MODULE,
        native_impl: "module-nif-lifecycle-test",
        verified_against: VerifiedAgainst {
            provenance: "callback-only lifecycle test",
            min: "0.1.0",
            max: "0.1.0",
        },
    }
}

dreamvm_code_server::inventory::submit! {
    SelectedModuleNifLoadInterception {
        module: CALLBACK_ONLY_MODULE,
        native_impl: "module-nif-lifecycle-test",
        load: callback_only,
    }
}

dreamvm_code_server::inventory::submit! {
    BifDeclaration {
        module: MODULE,
        function: "echo",
        arity: 1,
        native_impl: "module-nif-lifecycle-test",
    }
}

dreamvm_code_server::inventory::submit! {
    ModuleNifInterception {
        module: UNOWNED_MODULE,
        native_impl: "missing-owner",
        verified_against: VerifiedAgainst {
            provenance: "module NIF lifecycle owner test",
            min: "0.1.0",
            max: "0.1.0",
        },
    }
}

dreamvm_code_server::inventory::submit! {
    BifDeclaration {
        module: UNOWNED_MODULE,
        function: "spoofed",
        arity: 0,
        native_impl: "different-owner",
    }
}

fn atom(name: &str) -> Atom {
    support::atom(name)
}

fn module(name: &str, md5_byte: u8) -> (Arc<DreamModule>, LoadedModuleInfo) {
    let (module, mut info) = support::synthetic_module(name, 0);
    let mut module = match Arc::try_unwrap(module) {
        Ok(module) => module,
        Err(_) => panic!("a fresh synthetic module has one owner"),
    };
    module.metadata.md5 = [md5_byte; 16];
    info.md5 = [md5_byte; 16];
    (Arc::new(module), info)
}

fn pending_owner(server: &CodeServer, token: &StagedModuleToken) -> Arc<ActivatedExecutionModule> {
    server
        .acquire_pending_for_on_load(token)
        .expect("the exact staged token retains its activated owner")
}

fn current_lease(server: &CodeServer, module: &Atom) -> CallableGenerationLease {
    server
        .admit_current_module(module)
        .expect("the test module has one callable current generation")
}

fn load_successfully(server: &mut CodeServer, module: &ActivatedExecutionModule) {
    let ModuleNifLoadResult::Started(attempt) = begin_fixture_nif_load(server, module) else {
        panic!("expected a fresh module NIF load attempt");
    };
    finalize_fixture_nif_load(server, attempt, Some(Default::default()))
        .expect("fresh attempt finalizes");
}

fn load_registered_resources(server: &mut CodeServer, module: &ActivatedExecutionModule) {
    let ModuleNifLoadResult::Started(attempt) = begin_fixture_nif_load(server, module) else {
        panic!("expected a fresh resource-bearing NIF load attempt");
    };
    let mut transaction =
        dreamvm_resources::NativeResourceTransaction::new(attempt.module(), attempt.native_impl());
    transaction.register_collected().unwrap();
    finalize_fixture_nif_load(server, attempt, Some(transaction.finish()))
        .expect("fresh resource registration finalizes");
}

#[test]
fn pending_binding_commits_and_aborts_with_its_exact_generation() {
    let mut server = support::code_server();
    let name = atom(MODULE);
    assert_eq!(server.module_nif_interception_ready(&name), Some(false));
    assert_eq!(
        server.module_nif_interception_ready(&atom("prim_tty")),
        None,
        "legacy/static NIF interceptions do not require a module-keyed binding"
    );
    let (candidate, info) = module(MODULE, 1);
    let token = server
        .stage_module(Arc::clone(&candidate), info, None)
        .expect("first candidate stages");
    let candidate_owner = pending_owner(&server, &token);

    load_successfully(&mut server, &candidate_owner);
    assert_eq!(server.module_nif_interception_ready(&name), Some(false));
    assert_eq!(
        begin_fixture_nif_load(&mut server, &candidate_owner),
        ModuleNifLoadResult::Reload
    );
    server
        .abort_staged_module(token)
        .expect("candidate binding aborts with candidate");
    assert!(!server.is_registered(&name));

    let (retry, retry_info) = module(MODULE, 2);
    let retry_token = server
        .stage_module(Arc::clone(&retry), retry_info, None)
        .expect("aborted first load can retry");
    let retry_owner = pending_owner(&server, &retry_token);
    load_successfully(&mut server, &retry_owner);
    assert_eq!(
        support::commit_fixture_module(&mut server, retry_token),
        Ok(LoadResult::Loaded)
    );
    assert_eq!(server.module_nif_interception_ready(&name), Some(true));
    assert_eq!(
        begin_fixture_nif_load(&mut server, &retry_owner),
        ModuleNifLoadResult::Reload
    );
}

#[test]
fn loaded_predecessor_rejects_candidate_upgrade_without_mutation() {
    let mut server = support::code_server();
    let name = atom(MODULE);
    let (current, current_info) = module(MODULE, 1);
    assert_eq!(
        support::publish_module(&mut server, current, current_info),
        LoadResult::Loaded
    );
    let current_owner = current_lease(&server, &name);
    load_successfully(&mut server, current_owner.module());

    let (candidate, candidate_info) = module(MODULE, 2);
    let token = server
        .stage_module(Arc::clone(&candidate), candidate_info, None)
        .expect("upgrade candidate stages");
    let candidate_owner = pending_owner(&server, &token);
    assert_eq!(
        begin_fixture_nif_load(&mut server, &candidate_owner),
        ModuleNifLoadResult::Upgrade
    );
    assert_eq!(
        begin_fixture_nif_load(&mut server, current_owner.module()),
        ModuleNifLoadResult::Upgrade,
        "OTP targets the on_load candidate while one exists, even from current code"
    );
    server
        .abort_staged_module(token)
        .expect("rejected candidate can be aborted");
    assert!(std::ptr::eq(
        support::current_module(&server, &name),
        current_owner.module()
    ));
    assert_eq!(
        begin_fixture_nif_load(&mut server, current_owner.module()),
        ModuleNifLoadResult::Reload
    );

    // A hook may deliberately handle the upgrade error and still return `ok`.
    // That publishes an unbound candidate while retaining v1 as old; a later
    // direct load from v2 still observes the predecessor and rejects upgrade.
    let (handled, handled_info) = module(MODULE, 3);
    let handled_token = server
        .stage_module(Arc::clone(&handled), handled_info, None)
        .expect("second candidate stages");
    let handled_owner = pending_owner(&server, &handled_token);
    assert_eq!(
        support::commit_fixture_module(&mut server, handled_token),
        Ok(LoadResult::Upgraded)
    );
    assert_eq!(
        begin_fixture_nif_load(&mut server, &handled_owner),
        ModuleNifLoadResult::Upgrade
    );
    assert_eq!(
        support::rollback_fixture_module(&mut server, &name),
        RollbackResult::RolledBack
    );
    assert_eq!(
        begin_fixture_nif_load(&mut server, current_owner.module()),
        ModuleNifLoadResult::Reload
    );
}

#[test]
fn delete_and_purge_move_and_drop_the_generation_binding() {
    let mut server = support::code_server();
    let name = atom(MODULE);
    let (current, current_info) = module(MODULE, 1);
    support::publish_module(&mut server, current, current_info);
    let current_owner = current_lease(&server, &name);
    load_successfully(&mut server, current_owner.module());

    assert_eq!(
        {
            let permission = match server
                .try_code_permission(dreamvm_code_server::CodePermissionPurpose::Mutation)
            {
                dreamvm_code_server::CodePermissionAdmission::Acquired(permission) => permission,
                dreamvm_code_server::CodePermissionAdmission::Busy(_) => {
                    panic!("isolated delete fixture has no concurrent code permission")
                }
                dreamvm_code_server::CodePermissionAdmission::Closed => {
                    panic!("delete fixture code server remains open")
                }
            };
            server
                .delete_current(&permission, &name)
                .expect("the exact mutation permit admits fixture deletion")
        },
        DeleteResult::Deleted
    );
    assert_eq!(
        begin_fixture_nif_load(&mut server, current_owner.module()),
        ModuleNifLoadResult::OldCode
    );

    let (before_purge, before_purge_info) = module(MODULE, 2);
    let token = server
        .stage_module(Arc::clone(&before_purge), before_purge_info, None)
        .expect("deleted module leaves current slot available");
    let before_purge_owner = pending_owner(&server, &token);
    assert_eq!(
        begin_fixture_nif_load(&mut server, &before_purge_owner),
        ModuleNifLoadResult::Upgrade
    );
    server
        .abort_staged_module(token)
        .expect("candidate aborts without touching deleted old code");

    complete_old(&mut server, &name);
    let (after_purge, after_purge_info) = module(MODULE, 3);
    let token = server
        .stage_module(Arc::clone(&after_purge), after_purge_info, None)
        .expect("purge frees the predecessor");
    let after_purge_owner = pending_owner(&server, &token);
    load_successfully(&mut server, &after_purge_owner);
    support::commit_fixture_module(&mut server, token)
        .expect("loaded post-purge candidate commits");
    assert_eq!(
        begin_fixture_nif_load(&mut server, &after_purge_owner),
        ModuleNifLoadResult::Reload
    );
}

#[test]
fn explicit_rollback_unlinks_the_discarded_resource_generation() {
    let mut server = support::code_server();
    let name = atom(RESOURCE_ONLY_MODULE);
    let (previous, previous_info) = module(RESOURCE_ONLY_MODULE, 1);
    assert_eq!(
        support::publish_module(&mut server, previous, previous_info),
        LoadResult::Loaded
    );
    let previous_owner = current_lease(&server, &name);

    let (discarded, discarded_info) = module(RESOURCE_ONLY_MODULE, 2);
    assert_eq!(
        support::publish_module(&mut server, discarded, discarded_info),
        LoadResult::Upgraded
    );
    let discarded_owner = current_lease(&server, &name);
    load_registered_resources(&mut server, discarded_owner.module());
    let discarded_resources = server
        .module_nif_resources(discarded_owner.module())
        .unwrap();
    assert!(discarded_resources.is_resource_type_searchable("registered-only"));

    assert_eq!(
        support::rollback_fixture_module(&mut server, &name),
        RollbackResult::RolledBack
    );
    assert!(std::ptr::eq(
        support::current_module(&server, &name),
        previous_owner.module()
    ));
    assert!(
        !discarded_resources.is_resource_type_searchable("registered-only"),
        "rollback must unlink the exact discarded generation"
    );

    let (retry, retry_info) = module(RESOURCE_ONLY_MODULE, 3);
    assert_eq!(
        support::publish_module(&mut server, retry, retry_info),
        LoadResult::Upgraded
    );
    let retry_owner = current_lease(&server, &name);
    load_registered_resources(&mut server, retry_owner.module());
    assert!(
        server
            .module_nif_resources(retry_owner.module())
            .unwrap()
            .is_resource_type_searchable("registered-only"),
        "rollback must leave the CREATE key reusable"
    );
}

#[test]
fn module_object_identity_and_native_owner_are_both_required() {
    let mut server = support::code_server();
    let (current, current_info) = module(MODULE, 1);
    support::publish_module(&mut server, current, current_info);

    let (same_name_other_object, _) = module(MODULE, 2);
    let same_name_other_owner = server
        .activate_direct(same_name_other_object)
        .expect("foreign same-name module activates outside the registry");
    assert_eq!(
        begin_fixture_nif_load(&mut server, &same_name_other_owner),
        ModuleNifLoadResult::UnknownGeneration
    );

    let (unowned, unowned_info) = module(UNOWNED_MODULE, 1);
    support::publish_module(&mut server, unowned, unowned_info);
    let unowned_owner = current_lease(&server, &atom(UNOWNED_MODULE));
    assert_eq!(
        begin_fixture_nif_load(&mut server, unowned_owner.module()),
        ModuleNifLoadResult::UnsupportedEmptyRegistration
    );
}

#[test]
fn separate_code_servers_load_the_same_module_independently() {
    let (shared, info) = module(MODULE, 1);
    let mut first = support::code_server();
    let mut second = support::code_server();
    support::publish_module(&mut first, Arc::clone(&shared), info.clone());
    support::publish_module(&mut second, shared, info);
    let first_owner = current_lease(&first, &atom(MODULE));
    let second_owner = current_lease(&second, &atom(MODULE));

    load_successfully(&mut first, first_owner.module());
    assert_eq!(
        begin_fixture_nif_load(&mut first, first_owner.module()),
        ModuleNifLoadResult::Reload
    );
    load_successfully(&mut second, second_owner.module());
    assert_eq!(
        begin_fixture_nif_load(&mut second, second_owner.module()),
        ModuleNifLoadResult::Reload
    );

    let first_resources = first
        .module_nif_resources(first_owner.module())
        .expect("first VM owns a committed set");
    let second_resources = second
        .module_nif_resources(second_owner.module())
        .expect("second VM owns a committed set");
    assert!(first_resources.is_bound());
    assert!(second_resources.is_bound());
    assert!(
        !first_resources.same_domain(&second_resources),
        "same linked module in two VMs must not share resource identity"
    );
}

#[test]
fn resource_only_and_callback_only_declarations_begin_without_owned_bifs() {
    let mut server = support::code_server();

    let (resource_only, info) = module(RESOURCE_ONLY_MODULE, 1);
    support::publish_module(&mut server, resource_only, info);
    let resource_only_owner = current_lease(&server, &atom(RESOURCE_ONLY_MODULE));
    load_registered_resources(&mut server, resource_only_owner.module());
    assert_eq!(
        server.module_nif_resource_count(resource_only_owner.module()),
        Some(1)
    );
    let committed = server
        .module_nif_resources(resource_only_owner.module())
        .expect("successful finalization publishes the exact generation set");
    let lease = committed
        .lease_for::<RegisteredOnly>()
        .expect("the committed type can mint an allocation lease");
    assert_eq!(lease.name(), "registered-only");
    drop(committed);

    let same_name_foreign_object = server
        .activate_direct(module(RESOURCE_ONLY_MODULE, 9).0)
        .expect("foreign resource owner activates");
    assert!(
        server
            .module_nif_resources(&same_name_foreign_object)
            .is_none(),
        "module name equality cannot borrow another generation's resources"
    );

    let resource_only_name = atom(RESOURCE_ONLY_MODULE);
    assert_eq!(
        {
            let permission = match server
                .try_code_permission(dreamvm_code_server::CodePermissionPurpose::Mutation)
            {
                dreamvm_code_server::CodePermissionAdmission::Acquired(permission) => permission,
                dreamvm_code_server::CodePermissionAdmission::Busy(_) => {
                    panic!("isolated delete fixture has no concurrent code permission")
                }
                dreamvm_code_server::CodePermissionAdmission::Closed => {
                    panic!("delete fixture code server remains open")
                }
            };
            server
                .delete_current(&permission, &resource_only_name)
                .expect("the exact mutation permit admits fixture deletion")
        },
        DeleteResult::Deleted
    );
    assert!(
        server
            .module_nif_resources(resource_only_owner.module())
            .is_some(),
        "delete moves the complete generation binding to old"
    );

    let (before_purge, before_purge_info) = module(RESOURCE_ONLY_MODULE, 2);
    let before_purge_token = server
        .stage_module(Arc::clone(&before_purge), before_purge_info, None)
        .expect("deleted module leaves a current slot");
    let before_purge_owner = pending_owner(&server, &before_purge_token);
    assert_eq!(
        begin_fixture_nif_load(&mut server, &before_purge_owner),
        ModuleNifLoadResult::Upgrade,
        "the deleted-but-unpurged type remains searchable with old code"
    );
    server.abort_staged_module(before_purge_token).unwrap();

    complete_old(&mut server, &resource_only_name);
    assert!(
        server
            .module_nif_resources(resource_only_owner.module())
            .is_none()
    );
    assert_eq!(
        lease.name(),
        "registered-only",
        "a native allocation lease outlives the purged code-server binding"
    );

    let (after_purge, after_purge_info) = module(RESOURCE_ONLY_MODULE, 3);
    let after_purge_token = server
        .stage_module(Arc::clone(&after_purge), after_purge_info, None)
        .expect("purge frees the current slot");
    let after_purge_owner = pending_owner(&server, &after_purge_token);
    load_registered_resources(&mut server, &after_purge_owner);
    support::commit_fixture_module(&mut server, after_purge_token).unwrap();
    let replacement = server
        .module_nif_resources(&after_purge_owner)
        .unwrap()
        .lease_for::<RegisteredOnly>()
        .unwrap();
    assert!(!lease.same_type(&replacement));
    assert!(lease.same_domain(&replacement));

    let (callback_only_module, info) = module(CALLBACK_ONLY_MODULE, 1);
    support::publish_module(&mut server, callback_only_module, info);
    let callback_owner = current_lease(&server, &atom(CALLBACK_ONLY_MODULE));
    let ModuleNifLoadResult::Started(callback_attempt) =
        begin_fixture_nif_load(&mut server, callback_owner.module())
    else {
        panic!("callback-only declaration must start");
    };
    assert!(callback_attempt.selected_load_callback().is_some());
    finalize_fixture_nif_load(&mut server, callback_attempt, Some(Default::default())).unwrap();
}

#[test]
fn aborted_resource_registration_does_not_leak_a_searchable_type() {
    let mut server = support::code_server();
    let (aborted, aborted_info) = module(RESOURCE_ONLY_MODULE, 1);
    let aborted_token = server
        .stage_module(Arc::clone(&aborted), aborted_info, None)
        .unwrap();
    let aborted_owner = pending_owner(&server, &aborted_token);
    load_registered_resources(&mut server, &aborted_owner);
    let staged_resources = server.module_nif_resources(&aborted_owner).unwrap();
    assert!(
        !staged_resources.is_resource_type_searchable("registered-only"),
        "successful callback finalization does not publish a pending generation"
    );
    drop(staged_resources);
    server.abort_staged_module(aborted_token).unwrap();

    let (retry, retry_info) = module(RESOURCE_ONLY_MODULE, 2);
    let retry_token = server
        .stage_module(Arc::clone(&retry), retry_info, None)
        .expect("aborted registration leaves no module candidate");
    let retry_owner = pending_owner(&server, &retry_token);
    load_registered_resources(&mut server, &retry_owner);
    support::commit_fixture_module(&mut server, retry_token).unwrap();
    assert_eq!(server.module_nif_resource_count(&retry_owner), Some(1));
    assert!(
        server
            .module_nif_resources(&retry_owner)
            .unwrap()
            .is_resource_type_searchable("registered-only")
    );
}

#[test]
fn resource_type_create_tables_are_isolated_per_code_server() {
    let (shared, info) = module(RESOURCE_ONLY_MODULE, 1);
    let mut first = support::code_server();
    let mut second = support::code_server();
    support::publish_module(&mut first, Arc::clone(&shared), info.clone());
    support::publish_module(&mut second, shared, info);
    let first_owner = current_lease(&first, &atom(RESOURCE_ONLY_MODULE));
    let second_owner = current_lease(&second, &atom(RESOURCE_ONLY_MODULE));

    load_registered_resources(&mut first, first_owner.module());
    load_registered_resources(&mut second, second_owner.module());
    let first_lease = first
        .module_nif_resources(first_owner.module())
        .unwrap()
        .lease_for::<RegisteredOnly>()
        .unwrap();
    let second_lease = second
        .module_nif_resources(second_owner.module())
        .unwrap()
        .lease_for::<RegisteredOnly>()
        .unwrap();
    assert!(!first_lease.same_domain(&second_lease));
}

#[test]
fn failed_finalize_rolls_back_and_a_stale_attempt_cannot_publish() {
    let mut server = support::code_server();
    let (candidate, info) = module(MODULE, 1);
    let token = server
        .stage_module(Arc::clone(&candidate), info, None)
        .unwrap();
    let candidate_owner = pending_owner(&server, &token);
    let ModuleNifLoadResult::Started(failed) =
        begin_fixture_nif_load(&mut server, &candidate_owner)
    else {
        panic!("first attempt starts");
    };
    finalize_fixture_nif_load(&mut server, failed, None).unwrap();
    let ModuleNifLoadResult::Started(stale) = begin_fixture_nif_load(&mut server, &candidate_owner)
    else {
        panic!("vetoed attempt is retryable");
    };
    server.abort_staged_module(token).unwrap();
    assert!(finalize_fixture_nif_load(&mut server, stale, Some(Default::default())).is_err());
}

fn begin_fixture_nif_load(
    server: &mut dreamvm_code_server::CodeServer,
    module: &ActivatedExecutionModule,
) -> dreamvm_code_server::ModuleNifLoadResult {
    let permission =
        match server.try_code_permission(dreamvm_code_server::CodePermissionPurpose::Mutation) {
            dreamvm_code_server::CodePermissionAdmission::Acquired(permission) => permission,
            dreamvm_code_server::CodePermissionAdmission::Busy(_) => {
                panic!("isolated NIF fixture has no concurrent code permission")
            }
            dreamvm_code_server::CodePermissionAdmission::Closed => {
                panic!("NIF fixture code server remains open")
            }
        };
    server
        .begin_module_nif_load(&mut Some(permission), module)
        .expect("exact fixture mutation permission admits NIF load")
}

fn finalize_fixture_nif_load(
    server: &mut dreamvm_code_server::CodeServer,
    attempt: dreamvm_code_server::ModuleNifLoadAttempt,
    resources: Option<dreamvm_resources::NativeResourceSet>,
) -> Result<(), dreamvm_code_server::ModuleNifFinalizeError> {
    let (result, owner) = server
        .finalize_module_nif_load(attempt, resources)
        .into_parts();
    owner
        .retire()
        .unwrap_or_else(|_| panic!("fixture NIF cleanup must not panic"));
    result
}
