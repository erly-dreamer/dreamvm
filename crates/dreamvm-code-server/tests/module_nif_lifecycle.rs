//! VM-local, exact-generation lifecycle for module-keyed Rustler registrations.
//!
//! These are DREAM-owned registry invariants, so constructed modules are the
//! right evidence. The BEAM-visible direct-call and apply behavior is covered
//! by the ported-NIF differential fixture.

use std::sync::Arc;

use dreamvm_atom_table::AtomTable;
use dreamvm_code_server::nif_interception::{ModuleNifInterception, VerifiedAgainst};
use dreamvm_code_server::{
    CodeServer, DeleteResult, LoadResult, ModuleNifLoadResult, OnLoadResult, PurgerState,
    RollbackResult,
};
use dreamvm_error::BifDeclaration;
use dreamvm_ir::{DreamModule, FunctionIr, Label, LabelOffsets};
use dreamvm_loader::LoadedModuleInfo;
use erly_symbols::Atom;

const MODULE: &str = "Elixir.DreamvmNifLifecycle.Native";
const UNOWNED_MODULE: &str = "Elixir.DreamvmNifLifecycle.Unowned";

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

#[test]
fn pending_binding_commits_and_aborts_with_its_exact_generation() {
    let mut server = CodeServer::new();
    let name = atom(MODULE);
    let (candidate, info) = module(MODULE, 1);
    let token = server
        .stage_module(Arc::clone(&candidate), info, None)
        .expect("first candidate stages");

    assert_eq!(
        server.load_module_nif(&candidate),
        ModuleNifLoadResult::Loaded
    );
    assert_eq!(
        server.load_module_nif(&candidate),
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
    assert_eq!(server.load_module_nif(&retry), ModuleNifLoadResult::Loaded);
    assert_eq!(
        server.commit_staged_module(retry_token),
        Ok(LoadResult::Loaded)
    );
    assert_eq!(server.load_module_nif(&retry), ModuleNifLoadResult::Reload);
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
    assert_eq!(
        server.load_module_nif(&current),
        ModuleNifLoadResult::Loaded
    );

    let (candidate, candidate_info) = module(MODULE, 2);
    let token = server
        .stage_module(Arc::clone(&candidate), candidate_info, None)
        .expect("upgrade candidate stages");
    assert_eq!(
        server.load_module_nif(&candidate),
        ModuleNifLoadResult::Upgrade
    );
    assert_eq!(
        server.load_module_nif(&current),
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
        server.load_module_nif(&current),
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
        server.load_module_nif(&handled),
        ModuleNifLoadResult::Upgrade
    );
    assert_eq!(server.rollback_to_old(&name), RollbackResult::RolledBack);
    assert_eq!(
        server.load_module_nif(&current),
        ModuleNifLoadResult::Reload
    );
}

#[test]
fn delete_and_purge_move_and_drop_the_generation_binding() {
    let mut server = CodeServer::new();
    let name = atom(MODULE);
    let (current, current_info) = module(MODULE, 1);
    server.load_module(Arc::clone(&current), current_info);
    assert_eq!(
        server.load_module_nif(&current),
        ModuleNifLoadResult::Loaded
    );

    assert_eq!(server.delete_current(&name), DeleteResult::Deleted);
    assert_eq!(
        server.load_module_nif(&current),
        ModuleNifLoadResult::OldCode
    );

    let (before_purge, before_purge_info) = module(MODULE, 2);
    let token = server
        .stage_module(Arc::clone(&before_purge), before_purge_info, None)
        .expect("deleted module leaves current slot available");
    assert_eq!(
        server.load_module_nif(&before_purge),
        ModuleNifLoadResult::Upgrade
    );
    server
        .abort_staged_module(token)
        .expect("candidate aborts without touching deleted old code");

    server.remove_old(&name);
    let (after_purge, after_purge_info) = module(MODULE, 3);
    let token = server
        .stage_module(Arc::clone(&after_purge), after_purge_info, None)
        .expect("purge frees the predecessor");
    assert_eq!(
        server.load_module_nif(&after_purge),
        ModuleNifLoadResult::Loaded
    );
    server
        .commit_staged_module(token)
        .expect("loaded post-purge candidate commits");
    assert_eq!(
        server.load_module_nif(&after_purge),
        ModuleNifLoadResult::Reload
    );
}

#[test]
fn failed_legacy_on_load_restores_the_predecessor_binding() {
    let mut server = CodeServer::new();
    let (previous, previous_info) = module(MODULE, 1);
    server.load_module(Arc::clone(&previous), previous_info);
    assert_eq!(
        server.load_module_nif(&previous),
        ModuleNifLoadResult::Loaded
    );

    let (rejected, rejected_info) = module(MODULE, 2);
    assert_eq!(
        server.load_module(Arc::clone(&rejected), rejected_info),
        LoadResult::Upgraded
    );
    assert_eq!(
        server.load_module_nif(&rejected),
        ModuleNifLoadResult::Upgrade
    );

    PurgerState::new().finish_after_on_load(
        &atom(MODULE),
        OnLoadResult::Fail("rejected".to_owned()),
        &mut server,
    );
    assert_eq!(
        server.load_module_nif(&previous),
        ModuleNifLoadResult::Reload
    );
}

#[test]
fn module_object_identity_and_native_owner_are_both_required() {
    let mut server = CodeServer::new();
    let (current, current_info) = module(MODULE, 1);
    server.load_module(Arc::clone(&current), current_info);

    let (same_name_other_object, _) = module(MODULE, 2);
    assert_eq!(
        server.load_module_nif(&same_name_other_object),
        ModuleNifLoadResult::UnknownGeneration
    );

    let (unowned, unowned_info) = module(UNOWNED_MODULE, 1);
    server.load_module(Arc::clone(&unowned), unowned_info);
    assert_eq!(
        server.load_module_nif(&unowned),
        ModuleNifLoadResult::UnsupportedNoOwnedFunctions
    );
}

#[test]
fn separate_code_servers_load_the_same_module_independently() {
    let (shared, info) = module(MODULE, 1);
    let mut first = CodeServer::new();
    let mut second = CodeServer::new();
    first.load_module(Arc::clone(&shared), info.clone());
    second.load_module(Arc::clone(&shared), info);

    assert_eq!(first.load_module_nif(&shared), ModuleNifLoadResult::Loaded);
    assert_eq!(first.load_module_nif(&shared), ModuleNifLoadResult::Reload);
    assert_eq!(second.load_module_nif(&shared), ModuleNifLoadResult::Loaded);
    assert_eq!(second.load_module_nif(&shared), ModuleNifLoadResult::Reload);
}
