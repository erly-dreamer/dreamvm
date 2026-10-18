//! The `erts_internal:purge_module/2` two-phase contract over the real
//! two-version code-server state, driven by genuine OTP-compiled `.beam`
//! bytes (ADR 0008 -- no hand-built module mock).
//!
//! `erts_internal:purge_module(Mod, Op)`'s dispatch arm
//! (`dreamvm-interp::dispatch::runtime_erts_internal`) keys every op off the
//! code server's exact generation state, following
//! `beam_bif_load.c::erts_internal_purge_module_2`:
//!
//! - `prepare` probes the ordinary old generation.
//! - `prepare_on_load` moves an exact rejected pending candidate into hard
//!   purge. A logically absent module reports `false`; a registered module
//!   without that candidate is an invalid protocol state.
//! - `complete` -> `CodeServer::remove_old` (free it), then report whether
//!   there was one. After this, `check_old_code/1` (`has_old_code`) is false.
//! - `abort` -> leave the old generation in place; report `false`.
//!
//! This test exercises those primitives end-to-end against a real loaded
//! module so the two-version flow is proven against actual bytecode:
//!
//!   load v1 -> load v2 (v1 demoted to old) -> old generation exists ->
//!   prepare-equivalent reports `true` -> complete-equivalent removes it ->
//!   check_old_code reports `false`.
//!
//! The BIF arm's Op->action mapping (and its badarg boundary) is unit-tested
//! beside the arm in `runtime_erts_internal.rs`; here we prove the load-bearing
//! half -- that the code-server primitives the arm calls implement the real
//! two-version transition over a genuine `.beam`.

use std::sync::Arc;

use dreamvm_bif_erlang::BifTable;
use dreamvm_code_server::{
    CodeServer, LoadResult, PrepareCallablePurge, PrepareFailedOnLoadPurgeError,
};
use dreamvm_ir::{DreamModule, lower};
use dreamvm_loader::LoadedModuleInfo;
use erly_symbols::Atom;

mod support;

fn complete_old(server: &mut CodeServer, module: &Atom) {
    let PrepareCallablePurge::Prepared(token) = support::prepare_fixture_purge(server, module)
    else {
        panic!("the test module must have one old generation to purge");
    };
    support::complete_fixture_purge(server, token).expect("the exact prepared purge completes");
}

/// Parse + lower a committed real-`.beam` fixture into an executable and its
/// durable loaded metadata. `factorial` is the v0.1
/// success-criterion fixture: real OTP-compiled bytes that lower cleanly.
fn load_factorial(bif_table: &BifTable) -> (Arc<DreamModule>, LoadedModuleInfo) {
    let bytes = dreamvm_test_fixtures::fixture_bytes("factorial");
    let repr = dreamvm_loader::parse_beam(bytes).expect("factorial fixture parses");
    let dm = lower(&repr, bif_table).expect("factorial lowers");
    let info = repr.loaded_info();
    (Arc::new(dm), info)
}

#[test]
fn purge_module_prepare_complete_removes_old_generation_of_real_beam() {
    let bif_table = BifTable::new();

    let mut cs = support::code_server();

    // Load v1 of a real module: becomes the current generation.
    let (dm1, repr1) = load_factorial(&bif_table);
    let module = repr1.name.clone();
    assert_eq!(
        support::publish_module(&mut cs, dm1, repr1),
        LoadResult::Loaded
    );

    // No old generation yet: `prepare` would report `false` ("nothing to
    // purge"). This is C BEAM's `modp->old.code_hdr == NULL` branch.
    assert!(
        !cs.has_old_code(&module),
        "a freshly-loaded module has no old generation; prepare must report false"
    );

    // Load v2 (real bytes again): v1 is demoted to the old generation.
    let (dm2, repr2) = load_factorial(&bif_table);
    assert_eq!(
        support::publish_module(&mut cs, dm2, repr2),
        LoadResult::Upgraded
    );

    // Now there IS an old generation: `prepare`/`prepare_on_load` must report
    // `true` -- the value the BIF arm returns from `has_old_code`.
    assert!(
        cs.has_old_code(&module),
        "after an upgrade the old generation exists; prepare must report true"
    );

    // `complete`: free the old generation. The arm reports `true` because
    // there WAS an old generation to remove.
    let had_old = cs.has_old_code(&module);
    assert!(
        had_old,
        "complete is only called after prepare returned true"
    );
    complete_old(&mut cs, &module);

    // Post-condition: `check_old_code/1` (`has_old_code`) reports `false` --
    // the old generation is gone, the current generation is untouched.
    assert!(
        !cs.has_old_code(&module),
        "complete must remove the old generation; check_old_code is now false"
    );
    assert!(
        cs.is_loaded(&module),
        "complete must not touch the current generation"
    );
}

#[test]
fn purge_module_complete_on_clean_module_reports_no_old_generation() {
    // The C BIF returns `am_false` from `complete` when `modp->old.code_hdr`
    // is NULL. DREAM's arm reports `false` because `has_old_code` is false and
    // `remove_old` is a no-op.
    let bif_table = BifTable::new();
    let mut cs = support::code_server();

    let (dm1, repr1) = load_factorial(&bif_table);
    let module = repr1.name.clone();
    support::publish_module(&mut cs, dm1, repr1);

    assert!(matches!(
        support::prepare_fixture_purge(&mut cs, &module),
        PrepareCallablePurge::NoOldGeneration,
    ));
    assert!(cs.is_loaded(&module), "the current generation survives");
}

#[test]
fn purge_module_abort_leaves_old_generation_in_place() {
    // The C `abort` arm returns `am_false` and does NOT drop the old code.
    // DREAM's arm mirrors this: `abort` is a no-op against the code server, so
    // the old generation remains until a later `complete` (or the interpreter
    // orchestrator's hard purge) removes it.
    let bif_table = BifTable::new();
    let mut cs = support::code_server();

    let (dm1, repr1) = load_factorial(&bif_table);
    let module = repr1.name.clone();
    support::publish_module(&mut cs, dm1, repr1);
    let (dm2, repr2) = load_factorial(&bif_table);
    support::publish_module(&mut cs, dm2, repr2);
    assert!(
        cs.has_old_code(&module),
        "upgrade created an old generation"
    );

    let PrepareCallablePurge::Prepared(token) = support::prepare_fixture_purge(&mut cs, &module)
    else {
        panic!("the old generation must enter the prepared state");
    };
    support::abort_fixture_purge(&mut cs, token).expect("the exact prepared purge aborts");

    assert!(
        cs.has_old_code(&module),
        "abort must leave the old generation in place (the C BIF does not drop it)"
    );
}

#[test]
fn prepare_on_load_distinguishes_absent_from_registered_without_candidate() {
    let bif_table = BifTable::new();
    let absent_name = support::atom("absent_prepare_on_load");
    let mut server = support::code_server();

    assert!(
        matches!(
            support::prepare_fixture_failed_purge(&mut server, &absent_name),
            Err(PrepareFailedOnLoadPurgeError::NoModule { module })
                if module == absent_name
        ),
        "a name with no logical registration is the OTP false case",
    );

    let (current, current_info) = load_factorial(&bif_table);
    let name = current_info.name.clone();
    support::publish_module(&mut server, current, current_info);
    assert!(matches!(
        support::prepare_fixture_failed_purge(&mut server, &name),
        Err(PrepareFailedOnLoadPurgeError::NoCandidate { module })
            if module == name
    ));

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
        dreamvm_code_server::DeleteResult::Deleted,
    );
    assert!(server.has_old_code(&name));
    assert!(matches!(
        support::prepare_fixture_failed_purge(&mut server, &name),
        Err(PrepareFailedOnLoadPurgeError::NoCandidate { module })
            if module == name
    ));
    complete_old(&mut server, &name);
    assert!(!server.is_registered(&name));
    assert!(
        matches!(
            support::prepare_fixture_failed_purge(&mut server, &name),
            Err(PrepareFailedOnLoadPurgeError::NoModule { module })
                if module == name
        ),
        "a retired entry with no logical generation is absent",
    );

    let preloaded_name = support::atom("preloaded_prepare_on_load");
    server
        .register_preloaded(preloaded_name.clone())
        .expect("the test name becomes a preloaded registration");
    assert!(matches!(
        support::prepare_fixture_failed_purge(&mut server, &preloaded_name),
        Err(PrepareFailedOnLoadPurgeError::NoCandidate { module })
            if module == preloaded_name
    ));
}

#[test]
fn refused_completion_preserves_the_exact_purge_token() {
    let bifs = BifTable::new();
    let mut server = support::code_server();
    let (first, first_info) = load_factorial(&bifs);
    let name = first_info.name.clone();
    support::publish_module(&mut server, first, first_info);
    let (second, second_info) = load_factorial(&bifs);
    support::publish_module(&mut server, second, second_info);
    let PrepareCallablePurge::Prepared(token) = support::prepare_fixture_purge(&mut server, &name)
    else {
        panic!("the real old generation prepares for purge");
    };
    let mut token = Some(token);
    let permission = match server
        .try_code_permission(dreamvm_code_server::CodePermissionPurpose::TracerAdmission)
    {
        dreamvm_code_server::CodePermissionAdmission::Acquired(permission) => permission,
        _ => panic!("the isolated tracer permission is available"),
    };
    assert_eq!(
        server.complete_old_callable_purge(&permission, &mut token),
        Err(dreamvm_code_server::CallablePurgeTokenError::Permission(
            dreamvm_code_server::CodePermissionRejection::WrongPurpose,
        )),
    );
    assert!(token.is_some());
    server
        .validate_pending_callable_purge(token.as_ref().unwrap())
        .unwrap();
    assert!(server.has_old_code(&name));
    permission
        .release()
        .unwrap_or_else(|_| panic!("tracer permission cleanup must not panic"));
    let permission =
        match server.try_code_permission(dreamvm_code_server::CodePermissionPurpose::Mutation) {
            dreamvm_code_server::CodePermissionAdmission::Acquired(permission) => permission,
            _ => panic!("the isolated mutation permission is available"),
        };
    let result = server.complete_old_callable_purge(&permission, &mut token);
    permission
        .release()
        .unwrap_or_else(|_| panic!("mutation permission cleanup must not panic"));
    result.unwrap();
    assert!(token.is_none());
    assert!(!server.has_old_code(&name));
}

// ---------------------------------------------------------------------------
// Failed on-load purge over a deleted old generation
//
// OTP's `erts_internal_purge_module_2` parks the ordinary old generation in
// `purge_state.saved_old` while `prepare_on_load` moves the rejected candidate
// into `Module::old`, and `complete` puts the saved one back. These tests pin
// that the displaced generation returns whole (code, metadata, filename) on
// every way out of the purge: completion, abort, and abandonment.
// ---------------------------------------------------------------------------

use dreamvm_code_server::{
    CallableGenerationLifecycle, DeleteResult, LoadedFilename, ModuleGeneration,
    PendingOnLoadState, RollbackResult,
};

const OLD_SOURCE: &str = "/old/on_load_test.beam";
const NEW_SOURCE: &str = "/new/on_load_test.beam";

fn is_path(filename: Option<&LoadedFilename>, expected: &str) -> bool {
    matches!(filename, Some(LoadedFilename::Path(path)) if path.as_os_str() == expected)
}

/// The real `on_load_test.beam` (`-on_load(init/0)`), lowered fresh.
fn load_on_load_fixture() -> (Arc<DreamModule>, LoadedModuleInfo) {
    let bytes = include_bytes!("fixtures/on_load_test.beam");
    let repr = dreamvm_loader::parse_beam(bytes).expect("on_load fixture parses");
    let module = lower(&repr, &BifTable::new()).expect("on_load fixture lowers");
    (Arc::new(module), repr.loaded_info())
}

struct DeletedOldWithFailedCandidate {
    server: support::TestCodeServer,
    name: Atom,
    old_module: *const dreamvm_code_server::ActivatedExecutionModule,
    old_generation: dreamvm_code_server::CallableGenerationSnapshot,
}

impl DeletedOldWithFailedCandidate {
    /// v1 (no hook, `/old`) is published and deleted into the old lane; v2
    /// (hook intact, `/new`) is staged and reported failed by `on_load`.
    fn new() -> Self {
        let mut server = support::code_server();
        let (v1, mut v1_info) = load_on_load_fixture();
        v1_info.on_load = None;
        let name = v1_info.name.clone();
        let token = support::stage_module(
            &mut server,
            v1,
            v1_info,
            Some(LoadedFilename::Path(OLD_SOURCE.into())),
        )
        .expect("v1 stages");
        support::commit_fixture_module(&mut server, token).expect("v1 publishes");
        let old_module = std::ptr::from_ref(support::current_module(&server, &name));
        let old_generation = server
            .callable_generation_snapshot(&name, ModuleGeneration::Current)
            .expect("v1 is current");
        assert_eq!(
            support::delete_fixture_module(&mut server, &name),
            DeleteResult::Deleted
        );

        let (v2, v2_info) = load_on_load_fixture();
        let _staged = support::stage_module(
            &mut server,
            v2,
            v2_info,
            Some(LoadedFilename::Path(NEW_SOURCE.into())),
        )
        .expect("v2 stages over the deleted v1");
        server
            .mark_pending_on_load_failed(&name)
            .expect("the hook failure is recorded");
        Self {
            server,
            name,
            old_module,
            old_generation,
        }
    }

    fn assert_old_lane_is_v1(&self) {
        let entry = self.server.entry(&self.name).expect("entry remains");
        let old = entry.old_module().expect("the deleted v1 is the old lane");
        assert_eq!(std::ptr::from_ref(old), self.old_module);
        let snapshot = self
            .server
            .callable_generation_snapshot(&self.name, ModuleGeneration::Old)
            .expect("v1's callable authority is the old lane's");
        assert_eq!(snapshot.generation, self.old_generation.generation);
        assert_eq!(snapshot.lifecycle, CallableGenerationLifecycle::Old);
    }

    fn assert_rollback_restores_v1(&mut self) {
        assert_eq!(
            support::rollback_fixture_module(&mut self.server, &self.name),
            RollbackResult::RolledBack
        );
        let current = support::current_module(&self.server, &self.name);
        assert_eq!(std::ptr::from_ref(current), self.old_module);
        assert!(is_path(self.server.source_path(&self.name), OLD_SOURCE));
        let info = self.server.entry(&self.name).unwrap().info.as_ref();
        assert!(
            info.expect("rolled-back metadata").on_load.is_none(),
            "v1's metadata, not the candidate's, returns with v1"
        );
    }
}

#[test]
fn failed_on_load_purge_completion_restores_the_deleted_old_generation() {
    let mut fixture = DeletedOldWithFailedCandidate::new();
    let token = support::prepare_fixture_failed_purge(&mut fixture.server, &fixture.name)
        .expect("the failed candidate moves into hard purge");
    let entry = fixture.server.entry(&fixture.name).unwrap();
    assert_ne!(
        entry.old_module().map(std::ptr::from_ref),
        Some(fixture.old_module),
        "the candidate displaces v1 while it is purged"
    );

    support::complete_fixture_purge(&mut fixture.server, token).expect("the purge completes");

    fixture.assert_old_lane_is_v1();
    assert!(fixture.server.pending_module(&fixture.name).is_none());
    assert!(!fixture.server.is_loaded(&fixture.name));
    fixture.assert_rollback_restores_v1();
}

#[test]
fn failed_on_load_purge_abort_restores_the_candidate_and_the_deleted_old_generation() {
    let mut fixture = DeletedOldWithFailedCandidate::new();
    let token = support::prepare_fixture_failed_purge(&mut fixture.server, &fixture.name)
        .expect("the failed candidate moves into hard purge");

    support::abort_fixture_purge(&mut fixture.server, token).expect("the purge aborts");

    let pending = fixture
        .server
        .pending_module(&fixture.name)
        .expect("the aborted candidate is pending again");
    assert_eq!(
        pending.on_load_state(),
        Some(PendingOnLoadState::FailedAwaitingPurge)
    );
    assert!(is_path(pending.source_path(), NEW_SOURCE));
    fixture.assert_old_lane_is_v1();

    let retry = support::prepare_fixture_failed_purge(&mut fixture.server, &fixture.name)
        .expect("the restored candidate purges again");
    support::complete_fixture_purge(&mut fixture.server, retry).expect("the retry completes");
    fixture.assert_old_lane_is_v1();
    fixture.assert_rollback_restores_v1();
}

#[test]
fn abandoned_failed_on_load_purge_restores_both_lanes_at_the_next_mutation() {
    let mut fixture = DeletedOldWithFailedCandidate::new();
    let token = support::prepare_fixture_failed_purge(&mut fixture.server, &fixture.name)
        .expect("the failed candidate moves into hard purge");

    drop(token);

    assert!(fixture.server.has_old_code(&fixture.name));
    fixture.assert_rollback_restores_v1();
    let pending = fixture
        .server
        .pending_module(&fixture.name)
        .expect("the abandoned candidate is pending again");
    assert_eq!(
        pending.on_load_state(),
        Some(PendingOnLoadState::FailedAwaitingPurge)
    );
    assert!(is_path(pending.source_path(), NEW_SOURCE));
}
