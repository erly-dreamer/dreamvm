//! Finalization helpers for purge and `on_load` operations.
//!
//! OTP's `erts_code_purger` system process serializes purge and `on_load`
//! finalization requests. DREAM keeps the process-aware frame scan in
//! `dreamvm-interp`, where process stacks are available, and keeps the
//! decision-free registry transitions in this crate.
//!
//! # Protocol
//!
//! OTP's `erts_code_purger` handles three message kinds:
//!
//! 1. `{purge, Mod, From, Ref}` (hard purge): invokes `check_proc_code` with
//!    `Hard = true`, kills processes with frames in old `Mod`.
//! 2. `{soft_purge, Mod, From, Ref}` (soft purge): invokes `check_proc_code`
//!    with `Hard = false`, returns `false` (does not purge) if running
//!    consumers exist.
//! 3. `{finish_after_on_load, {Mod, Keep}, From, Ref}`: finalizes an `on_load`
//!    transaction; if `Keep = false`, purges the staging version.
//!
//! [`PurgerState`] provides the `on_load` finalization and failed-candidate
//! preparation seams. The interpreter's purge coordinator prepares an exact
//! old-generation token
//! before its process-code scan, aborts a false soft scan, and completes a
//! successful scan. Hard purge claims that token before signaling the decided
//! holder set through the owning runtime's process-delivery boundary.
//!
//! # `on_load` finish semantics
//!
//! `finish_after_on_load(Mod, Keep)`:
//! - `Keep = true`: the `on_load` function returned `ok`; the module becomes
//!   visible as current. No purge needed.
//! - `Keep = false`: the `on_load` function returned something else; the
//!   module never became visible. The staging version is purged.
//!
//! DREAM maps this to [`OnLoadResult::Ok`] (Keep = true) and
//! [`OnLoadResult::Fail`] (Keep = false).

use erly_symbols::Atom;

use crate::registry::{
    CallablePurgeToken, CodeServer, PendingModuleError, PrepareFailedOnLoadPurgeError,
    StagedModuleToken,
};

// ---------------------------------------------------------------------------
// PurgeOutcome
// ---------------------------------------------------------------------------

/// Outcome of a `PurgerState` purge operation.
///
/// Maps to the OTP return tuple from `erts_code_purger`: `{WasOld, DidKill}`
/// for hard purge, and `true | false` for soft purge.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PurgeOutcome {
    /// Whether there was an old generation to purge.
    pub was_old: bool,
    /// Whether any processes were killed (hard purge only; always false for
    /// soft purge).
    pub did_kill: bool,
}

impl PurgeOutcome {
    /// Outcome when there was nothing to purge.
    ///
    /// Corresponds to OTP's `{false, false}`: no old module to purge.
    pub fn nothing() -> Self {
        Self {
            was_old: false,
            did_kill: false,
        }
    }

    /// Outcome when old was purged cleanly (no processes killed).
    ///
    /// Corresponds to OTP's `{true, false}`: module purged, no process killed.
    pub fn purged_clean() -> Self {
        Self {
            was_old: true,
            did_kill: false,
        }
    }

    /// Outcome when old was purged and processes were killed.
    ///
    /// Corresponds to OTP's `{true, true}`: module purged, at least one
    /// process killed.
    pub fn purged_with_kills() -> Self {
        Self {
            was_old: true,
            did_kill: true,
        }
    }
}

// ---------------------------------------------------------------------------
// OnLoadResult
// ---------------------------------------------------------------------------

/// The result of an `on_load` hook function call.
///
/// Mirrors OTP's `handle_loader({finish_on_load, ...})`: if the `on_load`
/// function returns anything other than `ok`, `Keep = false` and the module is
/// rejected.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OnLoadResult {
    /// The on_load function returned `ok`; the module is accepted.
    Ok,
    /// The on_load function returned a non-ok value; the module is rejected.
    ///
    /// The contained string is a debug representation of the non-ok return value.
    Fail(String),
}

// ---------------------------------------------------------------------------
// PurgerState
// ---------------------------------------------------------------------------

/// The `erts_code_purger` equivalent: serialized purge state.
///
/// This is currently a zero-field type because [`CodeServer`] owns the
/// generation state. Keeping the named type makes the OTP protocol boundary
/// explicit and gives hook coordinators one place to finalize staged loads.
#[derive(Debug, Default)]
pub struct PurgerState;

impl PurgerState {
    /// Create a new purger state.
    pub fn new() -> Self {
        Self
    }

    // `purge` / `soft_purge` are NOT served here any more. The live-frame scan
    // that decides them needs each process's layer-7 frames (reachable only at
    // the interpreter layer), so the orchestration lives in `dreamvm-interp`'s
    // `try_purge_orchestrate`: it fans a real
    // `check_process_code` scan out to every process, collects the verdicts,
    // and drives the registry's exact prepare, abort, hard-claim, and complete
    // transitions. The old `PurgerState` arms here used a `spawn_intent` proxy
    // that missed running processes. `PurgerState` retains only the on-load
    // finalization and failed-candidate preparation seams below.

    /// Finish a staged `on_load` transaction.
    ///
    /// A successful result commits the pending candidate. A failed result
    /// records rejection but retains the exact candidate for the purger's
    /// later `prepare_on_load` hard-purge transition.
    ///
    /// Mirrors OTP's `erts_code_purger` `do_finish_after_on_load/3`, which
    /// calls `erlang:finish_after_on_load(Mod, Keep)` and conditionally purges
    /// the staging version. The previous version stays current while the hook
    /// runs. On Keep=false, the staging slot remains until `prepare_on_load`
    /// moves that exact generation through hard purge.
    ///
    /// The token is consumed and checked against both the code-server instance
    /// and candidate generation. A late result from an earlier hook therefore
    /// cannot finalize a replacement candidate for the same module.
    ///
    /// # Errors
    ///
    /// Returns [`PendingModuleError`] when the token is stale (belongs to
    /// another code server or an earlier candidate), the candidate was already
    /// finalized, or its NIF load is still in flight. A successful hook whose
    /// final commit fails terminal-aborts the exact offered candidate because
    /// the commit consumed its sole token; stale authority cannot abort a newer
    /// candidate.
    pub fn finish_staged_after_on_load(
        &self,
        token: StagedModuleToken,
        result: OnLoadResult,
        code_server: &mut CodeServer,
    ) -> Result<OnLoadResult, PendingModuleError> {
        match &result {
            OnLoadResult::Ok => {
                code_server.commit_staged_module(token)?;
            }
            OnLoadResult::Fail(_) => {
                code_server.mark_pending_on_load_failed_token(token)?;
            }
        }
        Ok(result)
    }

    /// Claim one rejected on-load candidate for the existing hard-purge path.
    ///
    /// The returned token is the only authority that can validate the scan,
    /// claim the kill phase, and complete removal of this exact candidate.
    /// CodeServer retains any displaced ordinary old generation until that
    /// terminal transition.
    #[doc(hidden)]
    pub fn prepare_failed_on_load_purge(
        &self,
        module: &Atom,
        code_server: &mut CodeServer,
    ) -> Result<CallablePurgeToken, PrepareFailedOnLoadPurgeError> {
        code_server.prepare_failed_on_load_purge(module)
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(all(test, not(feature = "term-heap-kernel-migration")))]
mod tests {
    use super::*;
    use crate::registry::{
        CallableGenerationLifecycle, CodeServer, GenerationCommitError, LoadResult, LoadedFilename,
        ModuleGeneration, PendingModuleError, PrepareFailedOnLoadPurgeError,
    };
    use std::path::PathBuf;
    use std::sync::Arc;

    use dreamvm_atom_table::AtomTable;
    use dreamvm_ir::{DreamModule, FunctionIr, Label, PortableModuleAtomImage};
    use dreamvm_loader::LoadedModuleInfo;
    use dreamvm_process::{ProcessTable, SpawnOpts};
    use dreamvm_term::VmIdentityDomain;
    use erly_symbols::{Atom, Mfa};

    fn make_atom(s: &str) -> Atom {
        Atom::from_utf8(s.as_bytes()).expect("ascii atom")
    }

    fn make_module_with_md5(name: &str, md5_byte: u8) -> (Arc<DreamModule>, LoadedModuleInfo) {
        let name_atom = make_atom(name);
        let atom_image = PortableModuleAtomImage::new(vec![name_atom.clone()])
            .expect("one atom is a valid module image");
        let idx = atom_image.locus_of(&name_atom).expect("module atom locus");
        let mut label_offsets = dreamvm_ir::LabelOffsets::new();
        label_offsets.insert(Label(1), 0);
        let mut dm = DreamModule::with_defaults(
            atom_image,
            idx,
            vec![FunctionIr {
                name: idx,
                arity: 0,
                entry: Label(1),
            }],
            vec![],
            label_offsets,
        );
        dm.metadata.md5 = [md5_byte; 16];
        let dm = Arc::new(dm);
        let info = LoadedModuleInfo {
            name: make_atom(name),
            md5: [md5_byte; 16],
            on_load: Some(Mfa::new(make_atom(name), make_atom(name), 0)),
        };
        (dm, info)
    }

    fn make_module(name: &str) -> (Arc<DreamModule>, LoadedModuleInfo) {
        make_module_with_md5(name, 0)
    }

    fn test_code_server() -> CodeServer {
        CodeServer::new(VmIdentityDomain::new(), Arc::new(AtomTable::default()))
    }

    trait PurgerRegistryTestExt {
        fn load_module(&mut self, module: Arc<DreamModule>, info: LoadedModuleInfo) -> LoadResult;
    }

    impl PurgerRegistryTestExt for CodeServer {
        fn load_module(&mut self, module: Arc<DreamModule>, info: LoadedModuleInfo) -> LoadResult {
            let token = self
                .stage_module(module, info, None)
                .expect("test module stages");
            self.commit_staged_module(token)
                .expect("test module publishes")
        }
    }

    // -----------------------------------------------------------------------
    // PurgeOutcome constructors
    // -----------------------------------------------------------------------

    #[test]
    fn purge_outcome_nothing() {
        let o = PurgeOutcome::nothing();
        assert!(!o.was_old && !o.did_kill);
    }

    #[test]
    fn purge_outcome_purged_clean() {
        let o = PurgeOutcome::purged_clean();
        assert!(o.was_old && !o.did_kill);
    }

    #[test]
    fn purge_outcome_purged_with_kills() {
        let o = PurgeOutcome::purged_with_kills();
        assert!(o.was_old && o.did_kill);
    }

    // -----------------------------------------------------------------------
    // Registry purge primitives
    // -----------------------------------------------------------------------
    //
    // The purge DECISION (which processes hold a live frame in the old
    // instance) is now made by the interpreter-layer orchestrator
    // (`dreamvm-interp`'s `try_purge_orchestrate`) over a real `is_CP` frame
    // scan, and exercised end-to-end by the `purge_live_frame` differential
    // oracle. The registry provides typed purge attempts and
    // `kill_pids_in_old` for a real, already-decided holder set.

    #[test]
    fn complete_old_purge_drops_the_old_generation() {
        let mut cs = test_code_server();
        // Two loads -> v1 promoted to old, v2 curr.
        for _ in 0..2 {
            let (dm, repr) = make_module("m");
            cs.load_module(dm, repr);
        }
        assert!(cs.entry(&make_atom("m")).unwrap().old_module().is_some());
        cs.complete_old_callable_purge_for_test(&make_atom("m"));
        assert!(
            cs.entry(&make_atom("m")).unwrap().old_module().is_none(),
            "completion must clear the old generation"
        );
        // Idempotent: a second remove (and an absent module) is a no-op.
        cs.complete_old_callable_purge_for_test(&make_atom("m"));
        cs.complete_old_callable_purge_for_test(&make_atom("ghost"));
    }

    #[test]
    fn kill_pids_in_old_signals_exactly_the_named_set() {
        use crate::registry::kill_pids_in_old;
        let at = Arc::new(AtomTable::default());
        let mut pt = ProcessTable::new(at);
        let victim = pt.spawn(SpawnOpts::default());
        let bystander = pt.spawn(SpawnOpts::default());

        // Only `victim` is in the decided holder set.
        kill_pids_in_old(&mut pt, std::slice::from_ref(&victim));

        assert!(
            pt.get(&victim)
                .map(|p| p.has_pending_signals())
                .unwrap_or(false),
            "the named victim must have a kill signal queued"
        );
        assert!(
            pt.get(&bystander)
                .map(|p| !p.has_pending_signals())
                .unwrap_or(true),
            "a bystander not in the set must be untouched"
        );
    }

    // -----------------------------------------------------------------------
    // finish_after_on_load
    // -----------------------------------------------------------------------

    #[test]
    fn finish_after_on_load_ok_keeps_module() {
        let purger = PurgerState::new();
        let mut cs = test_code_server();
        let (dm, repr) = make_module("m");
        let token = cs.stage_module(dm, repr, None).expect("candidate stages");
        assert!(!cs.is_loaded(&make_atom("m")));
        let r = purger
            .finish_staged_after_on_load(token, OnLoadResult::Ok, &mut cs)
            .expect("the owning token commits its candidate");
        assert_eq!(r, OnLoadResult::Ok);
        assert!(cs.is_loaded(&make_atom("m")));
    }

    #[test]
    fn staged_upgrade_commits_code_info_and_source_as_one_generation() {
        let purger = PurgerState::new();
        let mut cs = test_code_server();
        let name = make_atom("m");
        let old_path = LoadedFilename::Path(PathBuf::from("/old/m.beam"));
        let new_path = LoadedFilename::Atom("cover_compiled".to_owned());

        let (old, old_info) = make_module_with_md5("m", 1);
        let expected_old_info = old_info.clone();
        cs.load_module(old, old_info);
        cs.set_loaded_filename(&name, old_path.clone())
            .expect("unreserved test filename mutation succeeds");

        let (candidate, candidate_info) = make_module_with_md5("m", 2);
        let expected_candidate_info = candidate_info.clone();
        let token = cs
            .stage_module(candidate, candidate_info, Some(new_path.clone()))
            .expect("upgrade candidate stages");
        purger
            .finish_staged_after_on_load(token, OnLoadResult::Ok, &mut cs)
            .expect("successful hook commits candidate");

        let entry = cs.entry(&name).expect("committed module is registered");
        assert_eq!(
            entry.current_module().unwrap().module().metadata.md5,
            [2; 16]
        );
        assert_eq!(entry.info.as_ref(), Some(&expected_candidate_info));
        assert_eq!(entry.source_path.as_ref(), Some(&new_path));
        assert_eq!(entry.old_module().unwrap().module().metadata.md5, [1; 16]);
        assert_eq!(entry.info_old.as_ref(), Some(&expected_old_info));
        assert_eq!(entry.source_path_old.as_ref(), Some(&old_path));
    }

    #[test]
    fn staged_finish_rejects_a_token_from_another_code_server() {
        let purger = PurgerState::new();
        let mut owner = test_code_server();
        let mut other = test_code_server();
        let (dm, repr) = make_module("m");
        let token = owner
            .stage_module(dm, repr, None)
            .expect("candidate stages in its owning code server");

        assert_eq!(
            purger.finish_staged_after_on_load(token, OnLoadResult::Ok, &mut other),
            Err(PendingModuleError::StaleCandidate {
                module: make_atom("m")
            })
        );
        assert!(owner.pending_module(&make_atom("m")).is_some());
        assert!(!other.is_loaded(&make_atom("m")));
    }

    #[test]
    fn failed_on_load_moves_through_hard_purge_before_removal() {
        let purger = PurgerState::new();
        let mut cs = test_code_server();
        let (dm, repr) = make_module("m");
        let token = cs.stage_module(dm, repr, None).expect("candidate stages");
        let r = purger
            .finish_staged_after_on_load(
                token,
                OnLoadResult::Fail("bad_return".to_string()),
                &mut cs,
            )
            .expect("the owning token rejects but retains its candidate");
        assert!(matches!(r, OnLoadResult::Fail(_)));
        assert!(cs.pending_module(&make_atom("m")).is_some());
        let purge = purger
            .prepare_failed_on_load_purge(&make_atom("m"), &mut cs)
            .expect("the rejected candidate enters purge");
        cs.claim_hard_callable_purge(&purge)
            .expect("prepare_on_load always enters the hard purge path");
        cs.complete_old_callable_purge(purge)
            .expect("the exact rejected candidate completes purge");
        assert!(!cs.is_loaded(&make_atom("m")));
    }

    #[test]
    fn failed_on_load_purge_retains_the_exact_generation_until_hook_leases_drain() {
        let purger = PurgerState::new();
        let mut cs = test_code_server();
        let name = make_atom("m");
        let (dm, repr) = make_module("m");
        let token = cs.stage_module(dm, repr, None).expect("candidate stages");
        let lease = cs
            .acquire_pending_on_load(&name)
            .expect("the hook acquires its exact pending generation");
        purger
            .finish_staged_after_on_load(
                token,
                OnLoadResult::Fail("bad_return".to_owned()),
                &mut cs,
            )
            .expect("the failed candidate remains purgeable");
        let purge = purger
            .prepare_failed_on_load_purge(&name, &mut cs)
            .expect("the rejected candidate enters purge");
        cs.claim_hard_callable_purge(&purge)
            .expect("the exact attempt becomes irreversible");
        drop(purge);

        let retiring = cs
            .callable_generation_snapshot(&name, ModuleGeneration::Old)
            .expect("the surviving hook lease retains the rejected generation");
        assert_eq!(
            retiring.lifecycle,
            CallableGenerationLifecycle::PurgeRetiring
        );
        assert_eq!(retiring.live_leases, 1);
        assert!(cs.has_old_code(&name));
        assert!(cs.old_code_scan_identity(&name).is_some());

        drop(lease);
        assert!(
            matches!(
                purger.prepare_failed_on_load_purge(&name, &mut cs),
                Err(PrepareFailedOnLoadPurgeError::NoModule { module })
                    if module == name
            ),
            "the next serialized mutation retires the drained candidate and observes absence",
        );
        assert!(!cs.is_registered(&name));
    }

    #[test]
    fn close_rejects_pending_on_load_execution_publication_and_purge() {
        let purger = PurgerState::new();
        let mut cs = test_code_server();
        let name = make_atom("m");
        let (dm, repr) = make_module("m");
        let _token = cs
            .stage_module(dm, repr, None)
            .expect("candidate stages before close");
        cs.mark_pending_on_load_failed(&name)
            .expect("the candidate becomes purgeable before close");
        cs.close();

        assert_eq!(
            cs.acquire_pending_on_load(&name).unwrap_err(),
            PendingModuleError::CodeServerClosed,
        );
        assert!(matches!(
            cs.commit_pending_on_load_for_publication(&name),
            Err(GenerationCommitError::Pending(
                PendingModuleError::CodeServerClosed,
            )),
        ));
        assert!(matches!(
            purger.prepare_failed_on_load_purge(&name, &mut cs),
            Err(PrepareFailedOnLoadPurgeError::CodeServerClosed),
        ));
        assert!(cs.pending_module(&name).is_some());
    }

    #[test]
    fn failed_on_load_purge_restores_a_deleted_old_generation() {
        let purger = PurgerState::new();
        let mut cs = test_code_server();
        let name = make_atom("m");
        let old_path = LoadedFilename::Path(PathBuf::from("/old/m.beam"));
        let (old, old_info) = make_module_with_md5("m", 1);
        let expected_old_info = old_info.clone();
        cs.load_module(old, old_info);
        cs.set_loaded_filename(&name, old_path.clone())
            .expect("unreserved test filename mutation succeeds");
        assert_eq!(
            cs.delete_current(&name),
            crate::registry::DeleteResult::Deleted
        );

        let (candidate, candidate_info) = make_module_with_md5("m", 2);
        let candidate_token = cs
            .stage_module(candidate, candidate_info, None)
            .expect("a deleted old lane does not prevent on-load staging");
        purger
            .finish_staged_after_on_load(
                candidate_token,
                OnLoadResult::Fail("bad_return".to_owned()),
                &mut cs,
            )
            .expect("the exact candidate is retained as rejected");

        let purge = purger
            .prepare_failed_on_load_purge(&name, &mut cs)
            .expect("the rejected candidate displaces old under one token");
        assert!(
            cs.entry(&name)
                .unwrap()
                .old_module()
                .unwrap()
                .module()
                .metadata
                .md5
                != [1; 16],
            "the rejected candidate must be the process-code scan target"
        );
        cs.claim_hard_callable_purge(&purge)
            .expect("the exact prepare token claims hard purge");
        cs.complete_old_callable_purge(purge)
            .expect("completion removes only the rejected candidate");

        let restored = cs.entry(&name).expect("saved old remains registered");
        assert_eq!(
            restored.old_module().unwrap().module().metadata.md5,
            [1; 16]
        );
        assert_eq!(restored.info_old.as_ref(), Some(&expected_old_info));
        assert_eq!(restored.source_path_old.as_ref(), Some(&old_path));
        assert!(!cs.is_loaded(&name));
        assert!(cs.pending_module(&name).is_none());
    }

    // -----------------------------------------------------------------------
    // on_load rollback: BEAM-compat critical
    // -----------------------------------------------------------------------

    /// When `on_load` fails on an upgrade (a previous version existed), the
    /// previous version is restored as current. The module must remain
    /// callable.
    ///
    /// `Keep = false` discards the staged (new) version; the previous current
    /// version stays active.
    #[test]
    fn on_load_fail_on_upgrade_restores_previous_version() {
        let purger = PurgerState::new();
        let mut cs = test_code_server();

        // Load v1 (becomes curr).
        let (dm1, repr1) = make_module("m");
        let r1 = cs.load_module(dm1, repr1);
        assert_eq!(r1, LoadResult::Loaded);

        // Stage v2. v1 remains current and there is no old generation yet.
        let (dm2, repr2) = make_module("m");
        let token = cs
            .stage_module(dm2, repr2, None)
            .expect("upgrade candidate stages");
        assert!(cs.current_module(&make_atom("m")).is_some());
        assert!(!cs.has_old_code(&make_atom("m")));

        // Simulate on_load Fail for v2.
        let fail = OnLoadResult::Fail("bad".to_string());
        let r = purger
            .finish_staged_after_on_load(token, fail, &mut cs)
            .expect("failed hook aborts its candidate");
        assert!(matches!(r, OnLoadResult::Fail(_)));

        assert!(cs.pending_module(&make_atom("m")).is_some());
        let purge = purger
            .prepare_failed_on_load_purge(&make_atom("m"), &mut cs)
            .expect("the rejected replacement enters purge");
        cs.claim_hard_callable_purge(&purge)
            .expect("prepare_on_load claims the hard purge");
        cs.complete_old_callable_purge(purge)
            .expect("only the rejected replacement is purged");

        // v1 remains current throughout; the rejected candidate is gone.
        assert!(
            cs.is_loaded(&make_atom("m")),
            "previous version must be restored as curr on on_load Fail"
        );
        let entry = cs.entry(&make_atom("m")).unwrap();
        assert!(
            entry.old_module().is_none(),
            "old slot must be empty after rollback restores it to curr"
        );
        // The restored curr must be v1 (same Arc pointer).
        assert_eq!(
            entry.current_module().unwrap().module().metadata.md5,
            [0; 16]
        );
    }

    /// When `on_load` fails on a fresh first load (no previous version), the
    /// module is `undef`. A load that never succeeded leaves nothing callable.
    ///
    /// `Keep = false` with no previous `curr` means the module slot is cleared
    /// entirely.
    #[test]
    fn on_load_fail_on_fresh_load_leaves_module_undef() {
        let purger = PurgerState::new();
        let mut cs = test_code_server();

        // Stage v1 as a first load without making it current.
        let (dm, repr) = make_module("m");
        let token = cs
            .stage_module(dm, repr, None)
            .expect("first-load candidate stages");

        // Simulate on_load Fail with no previous version.
        let fail = OnLoadResult::Fail("bad".to_string());
        purger
            .finish_staged_after_on_load(token, fail, &mut cs)
            .expect("failed hook retains first-load candidate for purge");
        let purge = purger
            .prepare_failed_on_load_purge(&make_atom("m"), &mut cs)
            .expect("the rejected first load enters purge");
        cs.claim_hard_callable_purge(&purge)
            .expect("prepare_on_load claims the hard purge");
        cs.complete_old_callable_purge(purge)
            .expect("the rejected first load completes purge");

        // Module must be undef (no curr).
        assert!(
            !cs.is_loaded(&make_atom("m")),
            "module must be undef when on_load Fail has no previous version to restore"
        );
    }
}
