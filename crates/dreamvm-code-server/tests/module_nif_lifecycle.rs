//! VM-local, exact-generation lifecycle for module-keyed Rustler registrations.
//!
//! These are DREAM-owned registry invariants, so constructed modules are the
//! right evidence. The BEAM-visible direct-call and apply behavior is covered
//! by the ported-NIF differential fixture.

use std::sync::Arc;

use dreamvm_atom_table::AtomTable;
use dreamvm_code_server::nif_interception::{ModuleNifInterception, VerifiedAgainst};
use dreamvm_code_server::{
    CodeServer, DeleteResult, LoadResult, ModuleNifLoadResult, OnLoadResult, PrepareCallablePurge,
    PurgerState, RollbackResult,
};
use dreamvm_error::BifDeclaration;
use dreamvm_ir::{DreamModule, FunctionIr, Label, LabelOffsets};
use dreamvm_loader::LoadedModuleInfo;
use dreamvm_resources::{
    NativeLoadTimeslice, NativeResourceDeclaration, NativeResourceRegistration,
};
use dreamvm_term::Term;
use erly_symbols::Atom;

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
    _load_info: Term,
) -> bool {
    true
}

dreamvm_code_server::inventory::submit! {
    ModuleNifInterception {
        module: MODULE,
        native_impl: "module-nif-lifecycle-test",
        load: None,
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
        load: None,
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
        load: Some(callback_only),
        verified_against: VerifiedAgainst {
            provenance: "callback-only lifecycle test",
            min: "0.1.0",
            max: "0.1.0",
        },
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
        load: None,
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
    Atom::from_utf8(name.as_bytes()).expect("test module atom")
}

fn module(name: &str, md5_byte: u8) -> (Arc<DreamModule>, LoadedModuleInfo) {
    let atoms = AtomTable::default();
    let name_index = atoms.intern(name).expect("test atom table capacity");
    let module = Arc::new(DreamModule::with_defaults(
        name_index.clone(),
        vec![FunctionIr {
            name: name_index,
            arity: 0,
            entry: Label(1),
        }],
        Vec::new(),
        LabelOffsets::new(),
    ));
    let info = LoadedModuleInfo {
        name: atom(name),
        md5: [md5_byte; 16],
        on_load: None,
    };
    (module, info)
}

fn load_successfully(server: &mut CodeServer, module: &DreamModule) {
    let ModuleNifLoadResult::Started(attempt) = server.begin_module_nif_load(module) else {
        panic!("expected a fresh module NIF load attempt");
    };
    server
        .finalize_module_nif_load(attempt, Some(Default::default()))
        .expect("fresh attempt finalizes");
}

fn load_registered_resources(server: &mut CodeServer, module: &DreamModule) {
    let ModuleNifLoadResult::Started(attempt) = server.begin_module_nif_load(module) else {
        panic!("expected a fresh resource-bearing NIF load attempt");
    };
    let mut transaction =
        dreamvm_resources::NativeResourceTransaction::new(attempt.module(), attempt.native_impl());
    transaction.register_collected().unwrap();
    server
        .finalize_module_nif_load(attempt, Some(transaction.finish()))
        .expect("fresh resource registration finalizes");
}

#[test]
fn pending_binding_commits_and_aborts_with_its_exact_generation() {
    let mut server = CodeServer::new();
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

    load_successfully(&mut server, &candidate);
    assert_eq!(server.module_nif_interception_ready(&name), Some(false));
    assert_eq!(
        server.begin_module_nif_load(&candidate),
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
    load_successfully(&mut server, &retry);
    assert_eq!(
        server.commit_staged_module(retry_token),
        Ok(LoadResult::Loaded)
    );
    assert_eq!(server.module_nif_interception_ready(&name), Some(true));
    assert_eq!(
        server.begin_module_nif_load(&retry),
        ModuleNifLoadResult::Reload
    );
}

#[test]
fn loaded_predecessor_rejects_candidate_upgrade_without_mutation() {
    let mut server = CodeServer::new();
    let name = atom(MODULE);
    let (current, current_info) = module(MODULE, 1);
    assert_eq!(
        server.load_module(Arc::clone(&current), current_info),
        LoadResult::Loaded
    );
    load_successfully(&mut server, &current);

    let (candidate, candidate_info) = module(MODULE, 2);
    let token = server
        .stage_module(Arc::clone(&candidate), candidate_info, None)
        .expect("upgrade candidate stages");
    assert_eq!(
        server.begin_module_nif_load(&candidate),
        ModuleNifLoadResult::Upgrade
    );
    assert_eq!(
        server.begin_module_nif_load(&current),
        ModuleNifLoadResult::Upgrade,
        "OTP targets the on_load candidate while one exists, even from current code"
    );
    server
        .abort_staged_module(token)
        .expect("rejected candidate can be aborted");
    assert!(Arc::ptr_eq(
        &server.lookup_current(&name).expect("v1 remains current"),
        &current
    ));
    assert_eq!(
        server.begin_module_nif_load(&current),
        ModuleNifLoadResult::Reload
    );

    // A hook may deliberately handle the upgrade error and still return `ok`.
    // That publishes an unbound candidate while retaining v1 as old; a later
    // direct load from v2 still observes the predecessor and rejects upgrade.
    let (handled, handled_info) = module(MODULE, 3);
    let handled_token = server
        .stage_module(Arc::clone(&handled), handled_info, None)
        .expect("second candidate stages");
    assert_eq!(
        server.commit_staged_module(handled_token),
        Ok(LoadResult::Upgraded)
    );
    assert_eq!(
        server.begin_module_nif_load(&handled),
        ModuleNifLoadResult::Upgrade
    );
    assert_eq!(server.rollback_to_old(&name), RollbackResult::RolledBack);
    assert_eq!(
        server.begin_module_nif_load(&current),
        ModuleNifLoadResult::Reload
    );
}

#[test]
fn delete_and_purge_move_and_drop_the_generation_binding() {
    let mut server = CodeServer::new();
    let name = atom(MODULE);
    let (current, current_info) = module(MODULE, 1);
    server.load_module(Arc::clone(&current), current_info);
    load_successfully(&mut server, &current);

    assert_eq!(server.delete_current(&name), DeleteResult::Deleted);
    assert_eq!(
        server.begin_module_nif_load(&current),
        ModuleNifLoadResult::OldCode
    );

    let (before_purge, before_purge_info) = module(MODULE, 2);
    let token = server
        .stage_module(Arc::clone(&before_purge), before_purge_info, None)
        .expect("deleted module leaves current slot available");
    assert_eq!(
        server.begin_module_nif_load(&before_purge),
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
    load_successfully(&mut server, &after_purge);
    server
        .commit_staged_module(token)
        .expect("loaded post-purge candidate commits");
    assert_eq!(
        server.begin_module_nif_load(&after_purge),
        ModuleNifLoadResult::Reload
    );
}

#[test]
fn failed_legacy_on_load_restores_the_predecessor_binding() {
    let mut server = CodeServer::new();
    let (previous, previous_info) = module(MODULE, 1);
    server.load_module(Arc::clone(&previous), previous_info);
    load_successfully(&mut server, &previous);

    let (rejected, rejected_info) = module(MODULE, 2);
    assert_eq!(
        server.load_module(Arc::clone(&rejected), rejected_info),
        LoadResult::Upgraded
    );
    assert_eq!(
        server.begin_module_nif_load(&rejected),
        ModuleNifLoadResult::Upgrade
    );

    PurgerState::new().finish_after_on_load(
        &atom(MODULE),
        OnLoadResult::Fail("rejected".to_owned()),
        &mut server,
    );
    assert_eq!(
        server.begin_module_nif_load(&previous),
        ModuleNifLoadResult::Reload
    );
}

#[test]
fn explicit_rollback_unlinks_the_discarded_resource_generation() {
    let mut server = CodeServer::new();
    let name = atom(RESOURCE_ONLY_MODULE);
    let (previous, previous_info) = module(RESOURCE_ONLY_MODULE, 1);
    assert_eq!(
        server.load_module(Arc::clone(&previous), previous_info),
        LoadResult::Loaded
    );

    let (discarded, discarded_info) = module(RESOURCE_ONLY_MODULE, 2);
    assert_eq!(
        server.load_module(Arc::clone(&discarded), discarded_info),
        LoadResult::Upgraded
    );
    load_registered_resources(&mut server, &discarded);
    let discarded_resources = server.module_nif_resources(&discarded).unwrap();
    assert!(discarded_resources.is_resource_type_searchable("registered-only"));

    assert_eq!(server.rollback_to_old(&name), RollbackResult::RolledBack);
    assert!(Arc::ptr_eq(
        &server.lookup_current(&name).expect("predecessor restored"),
        &previous
    ));
    assert!(
        !discarded_resources.is_resource_type_searchable("registered-only"),
        "rollback must unlink the exact discarded generation"
    );

    let (retry, retry_info) = module(RESOURCE_ONLY_MODULE, 3);
    assert_eq!(
        server.load_module(Arc::clone(&retry), retry_info),
        LoadResult::Upgraded
    );
    load_registered_resources(&mut server, &retry);
    assert!(
        server
            .module_nif_resources(&retry)
            .unwrap()
            .is_resource_type_searchable("registered-only"),
        "rollback must leave the CREATE key reusable"
    );
}

#[test]
fn failed_legacy_on_load_unlinks_the_rejected_resource_generation() {
    let mut server = CodeServer::new();
    let name = atom(RESOURCE_ONLY_MODULE);
    let (previous, previous_info) = module(RESOURCE_ONLY_MODULE, 1);
    assert_eq!(
        server.load_module(Arc::clone(&previous), previous_info),
        LoadResult::Loaded
    );

    let (rejected, rejected_info) = module(RESOURCE_ONLY_MODULE, 2);
    assert_eq!(
        server.load_module(Arc::clone(&rejected), rejected_info),
        LoadResult::Upgraded
    );
    load_registered_resources(&mut server, &rejected);
    let rejected_resources = server.module_nif_resources(&rejected).unwrap();
    assert!(rejected_resources.is_resource_type_searchable("registered-only"));

    PurgerState::new().finish_after_on_load(
        &name,
        OnLoadResult::Fail("rejected".to_owned()),
        &mut server,
    );
    assert!(Arc::ptr_eq(
        &server.lookup_current(&name).expect("predecessor restored"),
        &previous
    ));
    assert!(
        !rejected_resources.is_resource_type_searchable("registered-only"),
        "failed outer load must unlink the exact rejected generation"
    );

    let (retry, retry_info) = module(RESOURCE_ONLY_MODULE, 3);
    assert_eq!(
        server.load_module(Arc::clone(&retry), retry_info),
        LoadResult::Upgraded
    );
    load_registered_resources(&mut server, &retry);
    assert!(
        server
            .module_nif_resources(&retry)
            .unwrap()
            .is_resource_type_searchable("registered-only"),
        "failed outer load must leave the CREATE key reusable"
    );
}

#[test]
fn module_object_identity_and_native_owner_are_both_required() {
    let mut server = CodeServer::new();
    let (current, current_info) = module(MODULE, 1);
    server.load_module(Arc::clone(&current), current_info);

    let (same_name_other_object, _) = module(MODULE, 2);
    assert_eq!(
        server.begin_module_nif_load(&same_name_other_object),
        ModuleNifLoadResult::UnknownGeneration
    );

    let (unowned, unowned_info) = module(UNOWNED_MODULE, 1);
    server.load_module(Arc::clone(&unowned), unowned_info);
    assert_eq!(
        server.begin_module_nif_load(&unowned),
        ModuleNifLoadResult::UnsupportedEmptyRegistration
    );
}

#[test]
fn separate_code_servers_load_the_same_module_independently() {
    let (shared, info) = module(MODULE, 1);
    let mut first = CodeServer::new();
    let mut second = CodeServer::new();
    first.load_module(Arc::clone(&shared), info.clone());
    second.load_module(Arc::clone(&shared), info);

    load_successfully(&mut first, &shared);
    assert_eq!(
        first.begin_module_nif_load(&shared),
        ModuleNifLoadResult::Reload
    );
    load_successfully(&mut second, &shared);
    assert_eq!(
        second.begin_module_nif_load(&shared),
        ModuleNifLoadResult::Reload
    );

    let first_resources = first
        .module_nif_resources(&shared)
        .expect("first VM owns a committed set");
    let second_resources = second
        .module_nif_resources(&shared)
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
    let mut server = CodeServer::new();

    let (resource_only, info) = module(RESOURCE_ONLY_MODULE, 1);
    server.load_module(Arc::clone(&resource_only), info);
    load_registered_resources(&mut server, &resource_only);
    assert_eq!(server.module_nif_resource_count(&resource_only), Some(1));
    let committed = server
        .module_nif_resources(&resource_only)
        .expect("successful finalization publishes the exact generation set");
    let lease = committed
        .lease_for::<RegisteredOnly>()
        .expect("the committed type can mint an allocation lease");
    assert_eq!(lease.name(), "registered-only");
    drop(committed);

    let same_name_foreign_object = module(RESOURCE_ONLY_MODULE, 9).0;
    assert!(
        server
            .module_nif_resources(&same_name_foreign_object)
            .is_none(),
        "module name equality cannot borrow another generation's resources"
    );

    let resource_only_name = atom(RESOURCE_ONLY_MODULE);
    assert_eq!(
        server.delete_current(&resource_only_name),
        DeleteResult::Deleted
    );
    assert!(
        server.module_nif_resources(&resource_only).is_some(),
        "delete moves the complete generation binding to old"
    );

    let (before_purge, before_purge_info) = module(RESOURCE_ONLY_MODULE, 2);
    let before_purge_token = server
        .stage_module(Arc::clone(&before_purge), before_purge_info, None)
        .expect("deleted module leaves a current slot");
    assert_eq!(
        server.begin_module_nif_load(&before_purge),
        ModuleNifLoadResult::Upgrade,
        "the deleted-but-unpurged type remains searchable with old code"
    );
    server.abort_staged_module(before_purge_token).unwrap();

    complete_old(&mut server, &resource_only_name);
    assert!(server.module_nif_resources(&resource_only).is_none());
    assert_eq!(
        lease.name(),
        "registered-only",
        "a native allocation lease outlives the purged code-server binding"
    );

    let (after_purge, after_purge_info) = module(RESOURCE_ONLY_MODULE, 3);
    let after_purge_token = server
        .stage_module(Arc::clone(&after_purge), after_purge_info, None)
        .expect("purge frees the current slot");
    load_registered_resources(&mut server, &after_purge);
    server.commit_staged_module(after_purge_token).unwrap();
    let replacement = server
        .module_nif_resources(&after_purge)
        .unwrap()
        .lease_for::<RegisteredOnly>()
        .unwrap();
    assert!(!lease.same_type(&replacement));
    assert!(lease.same_domain(&replacement));

    let (callback_only_module, info) = module(CALLBACK_ONLY_MODULE, 1);
    server.load_module(Arc::clone(&callback_only_module), info);
    let ModuleNifLoadResult::Started(callback_attempt) =
        server.begin_module_nif_load(&callback_only_module)
    else {
        panic!("callback-only declaration must start");
    };
    assert!(callback_attempt.load_callback().is_some());
    server
        .finalize_module_nif_load(callback_attempt, Some(Default::default()))
        .unwrap();
}

#[test]
fn aborted_resource_registration_does_not_leak_a_searchable_type() {
    let mut server = CodeServer::new();
    let (aborted, aborted_info) = module(RESOURCE_ONLY_MODULE, 1);
    let aborted_token = server
        .stage_module(Arc::clone(&aborted), aborted_info, None)
        .unwrap();
    load_registered_resources(&mut server, &aborted);
    let staged_resources = server.module_nif_resources(&aborted).unwrap();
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
    load_registered_resources(&mut server, &retry);
    server.commit_staged_module(retry_token).unwrap();
    assert_eq!(server.module_nif_resource_count(&retry), Some(1));
    assert!(
        server
            .module_nif_resources(&retry)
            .unwrap()
            .is_resource_type_searchable("registered-only")
    );
}

#[test]
fn resource_type_create_tables_are_isolated_per_code_server() {
    let (shared, info) = module(RESOURCE_ONLY_MODULE, 1);
    let mut first = CodeServer::new();
    let mut second = CodeServer::new();
    first.load_module(Arc::clone(&shared), info.clone());
    second.load_module(Arc::clone(&shared), info);

    load_registered_resources(&mut first, &shared);
    load_registered_resources(&mut second, &shared);
    let first_lease = first
        .module_nif_resources(&shared)
        .unwrap()
        .lease_for::<RegisteredOnly>()
        .unwrap();
    let second_lease = second
        .module_nif_resources(&shared)
        .unwrap()
        .lease_for::<RegisteredOnly>()
        .unwrap();
    assert!(!first_lease.same_domain(&second_lease));
}

#[test]
fn failed_finalize_rolls_back_and_a_stale_attempt_cannot_publish() {
    let mut server = CodeServer::new();
    let (candidate, info) = module(MODULE, 1);
    let token = server
        .stage_module(Arc::clone(&candidate), info, None)
        .unwrap();
    let ModuleNifLoadResult::Started(failed) = server.begin_module_nif_load(&candidate) else {
        panic!("first attempt starts");
    };
    server.finalize_module_nif_load(failed, None).unwrap();
    let ModuleNifLoadResult::Started(stale) = server.begin_module_nif_load(&candidate) else {
        panic!("vetoed attempt is retryable");
    };
    server.abort_staged_module(token).unwrap();
    assert!(
        server
            .finalize_module_nif_load(stale, Some(Default::default()))
            .is_err()
    );
}
