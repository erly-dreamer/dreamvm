//! Predicate query functions over a [`Snapshot`].
//!
//! These are pure accessors that answer specific questions the analyzer asks
//! repeatedly. Naming them locks the contract so callers don't have to
//! repeat the same field-navigation logic.

use std::collections::BTreeSet;

use erly_symbols::{Atom, Pid};

use crate::code_server_model::model::{ModuleVersion, Snapshot};

/// Is loading a new version of `module` safe under **auto-purge** semantics
/// (`code:load_binary/3` and related force-load workflows)?
///
/// "Safe" means the load would not kill any running processes via an
/// automatic purge. Specifically, a load is safe when:
///
/// - No old version exists yet (no auto-purge can occur), or
/// - An old version exists but has no holders (the auto-purge would kill
///   nobody).
///
/// Returns `false` only when a load would trigger an auto-purge that kills
/// at least one running process. Callers wanting the full outcome should
/// use [`crate::code_server_model::would_load`] and inspect [`crate::code_server_model::LoadOutcome`].
///
/// Note: the deleted state (`current=None, old=Some(v)`) is always safe,
/// even when `holders_of_old` is non-empty. Auto-purge in the OTP code
/// server is conditioned on `erlang:module_loaded(Mod)` being true; in the
/// deleted state the module is not loaded, so no purge can occur on load.
///
/// For `code:load_file/1` semantics -- where OTP's `finish_loading_1` checks
/// slot occupancy alone, not holder count -- use
/// [`is_safe_to_load_file`] instead.
///
/// Holder evidence precondition: live OTP holder checks
/// (`erlang:check_process_code/2`) observe `old`-slot holders only after the
/// corresponding module shift or delete has actually occurred on the live
/// node. A simulated shift in this model cannot synthesize live holder
/// evidence for a version still in `current` on the peer, so refresh holder
/// evidence from the node after performing the real operation before
/// relying on a "kills nobody" prediction over the shifted state.
pub fn is_safe_to_load(snap: &Snapshot, module: &Atom) -> bool {
    match snap.modules.get(module) {
        None => true,
        Some(s) => match (&s.current, &s.old) {
            // No old slot: no auto-purge can occur.
            (_, None) => true,
            // Current present, old present with holders: auto-purge would
            // kill the holders.
            (Some(_), Some(_)) => s.holders_of_old.is_empty(),
            // Deleted state (current=None, old=Some): module is not loaded,
            // so erlang:module_loaded returns false and no auto-purge occurs.
            (None, Some(_)) => true,
        },
    }
}

/// Is loading a new version of `module` safe under **`code:load_file/1`**
/// semantics?
///
/// `code:load_file/1` delegates to `erlang:finish_loading/1`, whose
/// `not_purged` guard is `curr.code_hdr && old.code_hdr`
/// (`beam_bif_load.c:446`). The guard fires on slot occupancy alone: if both
/// the `current` slot and the `old` slot are occupied, the load returns
/// `{error, not_purged}` regardless of how many processes hold old code.
///
/// This predicate returns `false` whenever both version slots are occupied
/// (`current=Some(_)` **and** `old=Some(_)`). It does **not** inspect
/// `holders_of_old`. Compare with [`is_safe_to_load`], which is the
/// holder-aware check appropriate for auto-purging load paths such as
/// `code:load_binary/3`.
///
/// The deleted state (`current=None, old=Some(v)`) is always safe: `curr.code_hdr`
/// is NULL there, so the guard short-circuits and the load succeeds
/// unconditionally (yielding [`crate::code_server_model::LoadOutcome::LoadedIntoDeletedSlot`]).
///
/// Callers predicting `code:load_file/1` outcomes should gate on this
/// predicate rather than on [`is_safe_to_load`].
pub fn is_safe_to_load_file(snap: &Snapshot, module: &Atom) -> bool {
    match snap.modules.get(module) {
        None => true,
        Some(s) => match (&s.current, &s.old) {
            // Both slots occupied: finish_loading_1's not_purged guard fires.
            (Some(_), Some(_)) => false,
            // All other states: current slot, old slot, or neither is absent.
            // The guard does not fire and the load proceeds.
            _ => true,
        },
    }
}

/// Pids currently holding old code for `module`.
///
/// Borrows out of the snapshot: the set is a field of [`ModuleState`], so a
/// caller that only iterates or tests membership pays nothing. Callers that
/// need it to outlive the snapshot clone it themselves.
///
/// Returns an empty set when `module` has no entry in the snapshot at all.
/// An existing entry is returned with whatever holder set it records: a
/// deleted-state entry (`current=None, old=Some`) can carry holders, and
/// this getter reports them unchanged rather than treating the module as
/// unloaded.
///
/// Analogue of `erlang:check_process_code/2` applied across all known
/// processes in the snapshot.
///
/// [`ModuleState`]: crate::code_server_model::ModuleState
pub fn processes_holding_old<'a>(snap: &'a Snapshot, module: &Atom) -> &'a BTreeSet<Pid> {
    /// The "not loaded / nothing held" answer, so the uniform empty-set
    /// contract costs no allocation.
    static NONE: BTreeSet<Pid> = BTreeSet::new();
    snap.modules
        .get(module)
        .map_or(&NONE, |s| &s.holders_of_old)
}

/// All distinct module versions across the snapshot, as `(module, version)`
/// pairs.
///
/// A pair appears once per distinct version label: a module whose `current`
/// and `old` slots carry the same label (a same-label reload into a deleted
/// module) yields a single `(module, version)` entry. Useful for "what
/// versions are in flight?" queries during upgrade analysis.
pub fn versions_present(snap: &Snapshot) -> BTreeSet<(Atom, ModuleVersion)> {
    let mut result = BTreeSet::new();
    for (module, state) in &snap.modules {
        if let Some(ver) = &state.current {
            result.insert((module.clone(), ver.clone()));
        }
        if let Some(ver) = &state.old {
            result.insert((module.clone(), ver.clone()));
        }
    }
    result
}

/// Is `pid` recorded as holding old code for `module` in the snapshot?
///
/// Tests membership in `holders_of_old` -- a reference relationship, not an
/// execution location. Like `erlang:check_process_code/2` (its OTP analogue),
/// this covers any reference into old code, including a continuation pointer
/// captured while the process was executing that version. Returns `false`
/// when the module has no snapshot entry or the pid is not in the holder set.
pub fn is_holding_old(snap: &Snapshot, pid: &Pid, module: &Atom) -> bool {
    snap.modules
        .get(module)
        .map(|s| s.holders_of_old.contains(pid))
        .unwrap_or(false)
}
