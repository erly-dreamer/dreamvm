//! Finalization helpers for purge and `on_load` operations.
//!
//! # What this module is
//!
//! OTP's `erts_code_purger` system process serializes purge and `on_load`
//! finalization requests. DREAM keeps the process-aware frame scan in
//! `dreamvm-interp`, where process stacks are available, and keeps the
//! decision-free registry transitions in this crate.
//!
//! # Protocol (OTP source: `erts_code_purger.erl:91-176`)
//!
//! OTP's `erts_code_purger` handles three message types:
//!
//! 1. `{purge, Mod, From, Ref}` -- hard purge (line 109):
//!    calls `do_purge/2` which invokes `check_proc_code` with `Hard = true`.
//!    Kills processes with frames in old `Mod`.
//!
//! 2. `{soft_purge, Mod, From, Ref}` -- soft purge (line 136):
//!    calls `do_soft_purge/2` which invokes `check_proc_code` with `Hard = false`.
//!    Returns `false` (do not purge) if running consumers exist.
//!
//! 3. `{finish_after_on_load, {Mod, Keep}, From, Ref}` (line 154):
//!    finalizes an on_load transaction; if `Keep = false`, purges the
//!    on_load staging version.
//!
//! `PurgerState` provides the `on_load` finalization seam. The interpreter's
//! purge coordinator uses [`crate::registry::CodeServer::remove_old`] and
//! [`crate::registry::kill_pids_in_old`] after completing its frame scan.
//!
//! # On_load finish semantics (OTP: `code_server.erl:1360`)
//!
//! `finish_after_on_load(Mod, Keep)`:
//! - `Keep = true`:  the on_load function returned `ok`; the module becomes
//!   visible as current. No purge needed.
//! - `Keep = false`: the on_load function returned something else; the module
//!   never became visible. The staging version is purged.
//!
//! DREAM maps this to `OnLoadResult::Ok` (Keep = true) and
//! `OnLoadResult::Fail(reason)` (Keep = false) in `CodeServer`.

use erly_symbols::Atom;

use crate::registry::{CodeServer, PendingModuleError, StagedModuleToken};

// ---------------------------------------------------------------------------
// PurgeOutcome
// ---------------------------------------------------------------------------

/// Outcome of a `PurgerState` purge operation.
///
/// Maps to the OTP return tuple from `erts_code_purger`:
/// `{WasOld, DidKill}` for hard purge (line 107);
/// `true | false` for soft purge (line 132).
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
    /// OTP: `{false, false}` -- no old module to purge.
    pub fn nothing() -> Self {
        Self {
            was_old: false,
            did_kill: false,
        }
    }

    /// Outcome when old was purged cleanly (no processes killed).
    ///
    /// OTP: `{true, false}` -- module purged, no process killed.
    pub fn purged_clean() -> Self {
        Self {
            was_old: true,
            did_kill: false,
        }
    }

    /// Outcome when old was purged and processes were killed.
    ///
    /// OTP: `{true, true}` -- module purged, at least one process killed.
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

/// The result of an on_load hook function call.
///
/// OTP: `code_server.erl:1360` -- `handle_loader({finish_on_load, ...})`:
/// if the on_load function returns anything other than `ok`, `Keep = false`
/// and the module is rejected.
///
/// The OTP quote: "if `OnLoadRes =:= ok` then `Keep = true` else `Keep = false`".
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
/// This is currently a zero-field type because `CodeServer` owns the generation
/// state. Keeping the named type makes the OTP protocol boundary explicit and
/// gives hook coordinators one place to finalize staged loads.
///
/// OTP source: `erts_code_purger.erl:36` -- `loop/1` entry point for the
/// system process.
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
    // and drives the registry's decision-free primitives
    // (`CodeServer::remove_old` / `kill_pids_in_old`). The old `PurgerState`
    // arms here used a `spawn_intent` proxy that missed running processes.
    // `PurgerState` retains only the on_load-finish protocol below.

    /// Finish a staged `on_load` transaction.
    ///
    /// A successful result commits the pending candidate. A failed result
    /// aborts it, leaving the previous current generation untouched; a failed
    /// first load therefore leaves the module unavailable.
    ///
    /// OTP source: `erts_code_purger.erl:166` -- `do_finish_after_on_load/3`:
    /// calls `erlang:finish_after_on_load(Mod, Keep)` and conditionally purges
    /// the staging version. The previous version stays current while the hook
    /// runs; on Keep=false, only the staging slot is discarded.
    ///
    /// The token is consumed and checked against both the code-server instance
    /// and candidate generation. A late result from an earlier hook therefore
    /// cannot finalize a replacement candidate for the same module.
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
                code_server.abort_staged_module(token)?;
            }
        }
        Ok(result)
    }

    /// Finalize an immediately committed legacy load.
    ///
    /// Existing scheduler and interpreter callers use `load_module` before the
    /// hook runs. This compatibility operation preserves their rollback until
    /// they migrate to [`Self::finish_staged_after_on_load`]. It never finalizes
    /// a pending candidate by module name because that would let a late result
    /// claim a newer candidate without its token.
    pub fn finish_after_on_load(
        &self,
        module_name: &Atom,
        result: OnLoadResult,
        code_server: &mut CodeServer,
    ) -> OnLoadResult {
        if code_server.pending_module(module_name).is_some() {
            tracing::error!(
                module = module_name.as_str(),
                "refusing to finalize a pending on_load candidate without its token"
            );
            return result;
        }
        match &result {
            OnLoadResult::Ok => {}
            OnLoadResult::Fail(_) => {
                // Rollback: discard the failed curr. If old exists, restore it
                // to curr so the previous version stays callable.
                //
                // OTP: `code_server.erl:1360` -- on Keep=false the old version
                // stays current; `module_info/0` must reflect the old version.
                if let Some(entry) = code_server.entry_mut(module_name) {
                    entry.curr = None;
                    entry.repr = None;
                    entry.source_path = None;
                    if entry.old.is_some() {
                        // Restore old -> curr. The module remains callable.
                        entry.curr = entry.old.take();
                        // Restore the repr and source_path for the old (now
                        // current) version so module_info / is_loaded report the
                        // restored generation, not the rejected one.
                        entry.repr = entry.repr_old.take();
                        entry.source_path = entry.source_path_old.take();
                    }
                }
            }
        }
        result
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use crate::registry::{CodeServer, LoadResult, LoadedFilename, PendingModuleError};
    use std::path::PathBuf;
    use std::sync::Arc;

    use dreamvm_atom_table::AtomTable;
    use dreamvm_ir::{DreamModule, FunctionIr, Label};
    use dreamvm_loader::ModuleRepr;
    use dreamvm_process::{ProcessTable, SpawnOpts};
    use erly_symbols::Atom;

    fn make_atom(s: &str) -> Atom {
        Atom::from_utf8(s.as_bytes()).expect("ascii atom")
    }

    fn make_module(name: &str) -> (Arc<DreamModule>, Arc<ModuleRepr>) {
        let at = AtomTable::default();
        let idx = at.intern(name).expect("intern");
        let dm = Arc::new(DreamModule::with_defaults(
            idx.clone(),
            vec![FunctionIr {
                name: idx,
                arity: 0,
                entry: Label(1),
            }],
            vec![],
            dreamvm_ir::LabelOffsets::new(),
        ));
        let repr = Arc::new(ModuleRepr {
            source_identity: dreamvm_loader::BeamSourceIdentity::Synthetic,
            name: make_atom(name),
            atoms: vec![],
            exports: vec![],
            imports: vec![],
            locals: vec![],
            functions: vec![],
            type_chunk_version: None,
            literals: vec![],
            line_table: None,
            attributes: None,
            compile_info: None,
            md5: [0u8; 16],
            records: vec![],
        });
        (dm, repr)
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
    // oracle. The registry only provides `remove_old` (drop the old generation)
    // and `kill_pids_in_old` (signal a real, already-decided holder set).

    #[test]
    fn remove_old_drops_the_old_generation() {
        let mut cs = CodeServer::new();
        // Two loads -> v1 promoted to old, v2 curr.
        for _ in 0..2 {
            let (dm, repr) = make_module("m");
            cs.load_module(dm, repr);
        }
        assert!(cs.entry(&make_atom("m")).unwrap().old.is_some());
        cs.remove_old(&make_atom("m"));
        assert!(
            cs.entry(&make_atom("m")).unwrap().old.is_none(),
            "remove_old must clear the old generation"
        );
        // Idempotent: a second remove (and an absent module) is a no-op.
        cs.remove_old(&make_atom("m"));
        cs.remove_old(&make_atom("ghost"));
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
        let mut cs = CodeServer::new();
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
    fn staged_upgrade_commits_code_repr_and_source_as_one_generation() {
        let purger = PurgerState::new();
        let mut cs = CodeServer::new();
        let name = make_atom("m");
        let old_path = LoadedFilename::Path(PathBuf::from("/old/m.beam"));
        let new_path = LoadedFilename::Atom("cover_compiled".to_owned());

        let (old, old_repr) = make_module("m");
        let old_ptr = Arc::clone(&old);
        let old_repr_ptr = Arc::clone(&old_repr);
        cs.load_module(old, old_repr);
        cs.set_loaded_filename(&name, old_path.clone());

        let (candidate, candidate_repr) = make_module("m");
        let candidate_ptr = Arc::clone(&candidate);
        let candidate_repr_ptr = Arc::clone(&candidate_repr);
        let token = cs
            .stage_module(candidate, candidate_repr, Some(new_path.clone()))
            .expect("upgrade candidate stages");
        purger
            .finish_staged_after_on_load(token, OnLoadResult::Ok, &mut cs)
            .expect("successful hook commits candidate");

        let entry = cs.entry(&name).expect("committed module is registered");
        assert!(Arc::ptr_eq(entry.curr.as_ref().unwrap(), &candidate_ptr));
        assert!(Arc::ptr_eq(
            entry.repr.as_ref().unwrap(),
            &candidate_repr_ptr
        ));
        assert_eq!(entry.source_path.as_ref(), Some(&new_path));
        assert!(Arc::ptr_eq(entry.old.as_ref().unwrap(), &old_ptr));
        assert!(Arc::ptr_eq(entry.repr_old.as_ref().unwrap(), &old_repr_ptr));
        assert_eq!(entry.source_path_old.as_ref(), Some(&old_path));
    }

    #[test]
    fn staged_finish_rejects_a_token_from_another_code_server() {
        let purger = PurgerState::new();
        let mut owner = CodeServer::new();
        let mut other = CodeServer::new();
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
    fn finish_after_on_load_fail_removes_module() {
        let purger = PurgerState::new();
        let mut cs = CodeServer::new();
        let (dm, repr) = make_module("m");
        let token = cs.stage_module(dm, repr, None).expect("candidate stages");
        let r = purger
            .finish_staged_after_on_load(
                token,
                OnLoadResult::Fail("bad_return".to_string()),
                &mut cs,
            )
            .expect("the owning token aborts its candidate");
        assert!(matches!(r, OnLoadResult::Fail(_)));
        assert!(!cs.is_loaded(&make_atom("m")));
    }

    #[test]
    fn legacy_finish_rolls_back_an_immediately_committed_upgrade() {
        let purger = PurgerState::new();
        let mut cs = CodeServer::new();
        let name = make_atom("m");
        let old_path = LoadedFilename::Path(PathBuf::from("/old/m.beam"));

        let (old, old_repr) = make_module("m");
        let old_ptr = Arc::clone(&old);
        let old_repr_ptr = Arc::clone(&old_repr);
        cs.load_module(old, old_repr);
        cs.set_loaded_filename(&name, old_path.clone());
        let (rejected, rejected_repr) = make_module("m");
        assert_eq!(
            cs.load_module(rejected, rejected_repr),
            LoadResult::Upgraded
        );

        let result =
            purger.finish_after_on_load(&name, OnLoadResult::Fail("bad".to_owned()), &mut cs);
        assert!(matches!(result, OnLoadResult::Fail(_)));
        let entry = cs.entry(&name).expect("previous module remains registered");
        assert!(Arc::ptr_eq(entry.curr.as_ref().unwrap(), &old_ptr));
        assert!(Arc::ptr_eq(entry.repr.as_ref().unwrap(), &old_repr_ptr));
        assert_eq!(entry.source_path.as_ref(), Some(&old_path));
        assert!(entry.old.is_none());
    }

    #[test]
    fn legacy_finish_never_finalizes_a_pending_candidate_by_name() {
        let purger = PurgerState::new();
        let mut cs = CodeServer::new();
        let name = make_atom("m");
        let (dm, repr) = make_module("m");
        let _token = cs.stage_module(dm, repr, None).expect("candidate stages");

        assert_eq!(
            purger.finish_after_on_load(&name, OnLoadResult::Ok, &mut cs),
            OnLoadResult::Ok
        );
        assert!(cs.pending_module(&name).is_some());
        assert!(!cs.is_loaded(&name));
    }

    // -----------------------------------------------------------------------
    // on_load rollback: BEAM-compat critical
    // -----------------------------------------------------------------------

    /// OTP: when on_load fails on an upgrade (a previous version existed),
    /// the previous version is restored as current. The module must remain
    /// callable.
    ///
    /// code_server.erl:1360 + erts_code_purger.erl:166: Keep=false discards
    /// the staged (new) version; the previous current version stays active.
    #[test]
    fn on_load_fail_on_upgrade_restores_previous_version() {
        let purger = PurgerState::new();
        let mut cs = CodeServer::new();

        // Load v1 (becomes curr).
        let (dm1, repr1) = make_module("m");
        let r1 = cs.load_module(dm1.clone(), repr1);
        assert_eq!(r1, LoadResult::Loaded);

        // Stage v2. v1 remains current and there is no old generation yet.
        let (dm2, repr2) = make_module("m");
        let token = cs
            .stage_module(dm2, repr2, None)
            .expect("upgrade candidate stages");
        assert!(Arc::ptr_eq(
            cs.lookup_current(&make_atom("m")).as_ref().unwrap(),
            &dm1
        ));
        assert!(!cs.has_old_code(&make_atom("m")));

        // Simulate on_load Fail for v2.
        let fail = OnLoadResult::Fail("bad".to_string());
        let r = purger
            .finish_staged_after_on_load(token, fail, &mut cs)
            .expect("failed hook aborts its candidate");
        assert!(matches!(r, OnLoadResult::Fail(_)));

        // v1 must be restored as curr; the module is still callable.
        assert!(
            cs.is_loaded(&make_atom("m")),
            "previous version must be restored as curr on on_load Fail"
        );
        let entry = cs.entry(&make_atom("m")).unwrap();
        assert!(
            entry.old.is_none(),
            "old slot must be empty after rollback restores it to curr"
        );
        // The restored curr must be v1 (same Arc pointer).
        assert!(
            Arc::ptr_eq(entry.curr.as_ref().unwrap(), &dm1),
            "curr must be the v1 module after rollback"
        );
    }

    /// OTP: when on_load fails on a fresh first load (no previous version),
    /// the module is `undef`. A load that never succeeded leaves nothing callable.
    ///
    /// code_server.erl:1360 + erts_code_purger.erl:166: Keep=false with no
    /// previous curr means the module slot is cleared entirely.
    #[test]
    fn on_load_fail_on_fresh_load_leaves_module_undef() {
        let purger = PurgerState::new();
        let mut cs = CodeServer::new();

        // Stage v1 as a first load without making it current.
        let (dm, repr) = make_module("m");
        let token = cs
            .stage_module(dm, repr, None)
            .expect("first-load candidate stages");

        // Simulate on_load Fail with no previous version.
        let fail = OnLoadResult::Fail("bad".to_string());
        purger
            .finish_staged_after_on_load(token, fail, &mut cs)
            .expect("failed hook aborts first-load candidate");

        // Module must be undef (no curr).
        assert!(
            !cs.is_loaded(&make_atom("m")),
            "module must be undef when on_load Fail has no previous version to restore"
        );
    }

    /// `on_load` rollback restores the representation alongside the executable
    /// module so `module_info` queries describe the active generation.
    #[test]
    fn on_load_fail_restores_repr_alongside_curr() {
        let purger = PurgerState::new();
        let mut cs = CodeServer::new();

        // Load v1 (becomes curr).
        let (dm1, repr1) = make_module("m");
        let repr1_ptr = Arc::clone(&repr1);
        cs.load_module(dm1, repr1);

        // Stage v2 while v1 remains current.
        let (dm2, repr2) = make_module("m");
        let token = cs
            .stage_module(dm2, repr2, None)
            .expect("upgrade candidate stages");
        assert!(cs.entry(&make_atom("m")).unwrap().repr_old.is_none());

        // Simulate on_load Fail for v2.
        purger
            .finish_staged_after_on_load(token, OnLoadResult::Fail("bad".to_string()), &mut cs)
            .expect("failed hook aborts candidate");

        // After rollback, curr repr must match v1's repr (same Arc pointer).
        let entry = cs.entry(&make_atom("m")).unwrap();
        assert!(
            entry.repr.is_some(),
            "repr must be restored (not None) after on_load rollback"
        );
        assert!(
            Arc::ptr_eq(entry.repr.as_ref().unwrap(), &repr1_ptr),
            "repr must point to v1's representation after rollback"
        );
        // repr_old must be cleared after rollback.
        assert!(
            entry.repr_old.is_none(),
            "repr_old must be cleared after rollback"
        );
    }
}
