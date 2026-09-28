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
