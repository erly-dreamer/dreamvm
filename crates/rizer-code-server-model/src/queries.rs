//! Predicate query functions over a [`Snapshot`].
//!
//! These are pure accessors that answer specific questions the analyzer asks
//! repeatedly. Naming them locks the contract so callers don't have to
//! repeat the same field-navigation logic.

use std::collections::BTreeSet;

use rizer_symbols::{Atom, Pid};

use crate::model::{ModuleVersion, Snapshot};

/// Is loading a new version of `module` safe under the current snapshot?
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
/// use [`crate::would_load`] and inspect [`crate::LoadOutcome`].
///
/// Note: the deleted state (`current=None, old=Some(v)`) is always safe,
/// even when `holders_of_old` is non-empty. Auto-purge in the OTP code
/// server is conditioned on `erlang:module_loaded(Mod)` being true; in the
/// deleted state the module is not loaded, so no purge can occur on load.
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

/// Pids currently holding old code for `module`.
///
/// Returns an empty set when the module is not loaded, when no old version
/// exists, or when no processes are holding it.
///
/// Analogue of `erlang:check_process_code/2` applied across all known
/// processes in the snapshot.
pub fn processes_holding_old(snap: &Snapshot, module: &Atom) -> BTreeSet<Pid> {
    snap.modules
        .get(module)
        .map(|s| s.holders_of_old.clone())
        .unwrap_or_default()
}

/// All currently-loaded module versions across the snapshot.
///
/// Returns one `(module, version)` pair per live version slot (current and
/// old if present). Useful for "what versions are in flight?" queries during
/// upgrade analysis.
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

/// Is `pid` executing old code for `module` according to the snapshot?
///
/// Analogue of `erlang:check_process_code/2` for a single process. Returns
/// `false` when the module is not loaded, when no old version exists, or when
/// the pid is not in `holders_of_old`.
pub fn is_holding_old(snap: &Snapshot, pid: &Pid, module: &Atom) -> bool {
    snap.modules
        .get(module)
        .map(|s| s.holders_of_old.contains(pid))
        .unwrap_or(false)
}
