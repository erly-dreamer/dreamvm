//! The pure-function operations modelling OTP code server transitions.
//!
//! Each function takes an immutable [`Snapshot`] reference and returns a new
//! snapshot plus a typed outcome. The original snapshot is never modified.
//! All functions are total over their input shapes: no panics on user data.

use std::collections::{BTreeMap, BTreeSet};

use erly_symbols::{Atom, Pid};

use crate::code_server_model::model::{ModuleState, ModuleVersion, Snapshot};

// ---------------------------------------------------------------------------
// Load
// ---------------------------------------------------------------------------

/// Outcome of [`would_load`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LoadOutcome {
    /// Module was not loaded; new version is now `current`. No old exists.
    InitialLoad,

    /// Previous `current` shifted to `old`. The old slot was empty before the
    /// load, so no processes were holding an old version. Covers the case where
    /// `current` was `Some` and there was no prior `old`.
    LoadedAfterShift,

    /// Previous `current` shifted to `old`; the prior `old` was automatically
    /// purged. Any processes that were holding the purged old version are
    /// listed as `killed`.
    LoadedWithAutoPurge {
        /// Pids that held the auto-purged old version and were killed.
        killed: BTreeSet<Pid>,
    },

    /// The new version is identical to the current version. No state change.
    /// Returned for analyzer convenience so callers always get a uniform
    /// (snapshot, outcome) pair.
    AlreadyCurrent,

    /// New code was loaded into the empty `current` slot of a module in the
    /// deleted state (`current=None, old=Some(v_old)`), whatever label the
    /// new code carries, including a label equal to `v_old` (the same label
    /// then occupies both slots, naming two distinct code areas). The
    /// pre-existing old version is preserved untouched. Holders of the old
    /// version are carried forward; nothing is purged or killed.
    ///
    /// This is what `erlang:finish_loading/1` does in the deleted state,
    /// *regardless of refcount*. Its `not_purged` guard is
    /// `curr.code_hdr && old.code_hdr` (`beam_bif_load.c:446`); in the deleted
    /// state `curr.code_hdr` is NULL, so the guard short-circuits to false and
    /// the occupied-slot rejection never fires (a complete load still requires
    /// the object-code bytes to load). `beam_make_current_old`
    /// (`beam_bif_load.c:2468-2475`) skips the make-current-old block entirely
    /// when `curr.code_hdr` is NULL and returns NIL, leaving the old slot
    /// alone; `erts_finish_loading` then writes the new code into `curr` only
    /// (`beam_load.c:307,315`).
    ///
    /// Post-state: `current=Some(new_version)`, `old=Some(v_old)`,
    /// `holders_of_old` preserved.
    LoadedIntoDeletedSlot,
}

/// Predict the outcome of loading new module bytes under auto-purge semantics
/// (matching `code:load_binary/3` or a force-load workflow).
///
/// `code:load_file/1` differs in that it returns `not_purged` when both slots
/// are occupied, checked by slot occupancy alone (not holder count) per
/// `finish_loading_1`'s guard `curr.code_hdr && old.code_hdr`
/// (`beam_bif_load.c:446`). Callers predicting `code:load_file/1` outcomes
/// should gate on [`is_safe_to_load_file`](crate::code_server_model::is_safe_to_load_file), not
/// [`is_safe_to_load`](crate::code_server_model::is_safe_to_load). The latter is holder-aware and
/// appropriate for auto-purging load paths such as `code:load_binary/3`.
///
/// Returns the new snapshot and a [`LoadOutcome`] describing what the OTP
/// code server would do:
///
/// - Not loaded -> [`LoadOutcome::InitialLoad`].
/// - Loaded, new version equals current -> [`LoadOutcome::AlreadyCurrent`].
/// - Loaded, current only (no old) -> [`LoadOutcome::LoadedAfterShift`];
///   current shifts to old.
/// - Loaded, both current and old exist -> [`LoadOutcome::LoadedWithAutoPurge`];
///   prior old is purged (and its holders killed and removed from every
///   module's `holders_of_old`), current shifts to old, new version becomes
///   current.
/// - Deleted state (`current=None, old=Some(v_old)`), any new label
///   -> [`LoadOutcome::LoadedIntoDeletedSlot`]; the load succeeds
///   unconditionally (regardless of `holders_of_old`), including when the
///   new label equals `v_old`. `finish_loading`'s
///   `not_purged` guard is `curr.code_hdr && old.code_hdr`
///   (`beam_bif_load.c:446`); `curr.code_hdr` is NULL in the deleted state, so
///   it short-circuits and the load proceeds. New snapshot has
///   `current=Some(new_version)`, `old=Some(v_old)`, `holders_of_old`
///   preserved (`beam_make_current_old` at `beam_bif_load.c:2468-2475` leaves
///   the old slot untouched when `curr.code_hdr` is NULL).
///
/// Holder evidence precondition for both shift outcomes
/// ([`LoadOutcome::LoadedAfterShift`] and [`LoadOutcome::LoadedWithAutoPurge`]):
/// the new old slot's `holders_of_old` starts empty because [`Snapshot`] does
/// not track processes executing `current`. `erlang:check_process_code/2`
/// only inspects the live node's `old` slot, so refreshing holder evidence
/// from the live peer is meaningful only after the corresponding load shift
/// has actually occurred on the live node; a simulated shift cannot
/// synthesize holder evidence for a version still in `current` on the peer.
pub fn would_load(
    snap: &Snapshot,
    module: &Atom,
    new_version: ModuleVersion,
) -> (Snapshot, LoadOutcome) {
    let (new_state, outcome) = load_transition(snap.modules.get(module), new_version);
    let new_snap = match new_state {
        Some(new_state) => {
            let mut modules = snap.modules.clone();
            modules.insert(module.clone(), new_state);
            if let LoadOutcome::LoadedWithAutoPurge { killed } = &outcome {
                remove_killed_holders(&mut modules, killed);
            }
            Snapshot { modules }
        }
        None => snap.clone(),
    };
    (new_snap, outcome)
}

/// Compute one module's load transition without cloning the snapshot map.
///
/// `None` in the first tuple slot means that loading is a no-op and the
/// caller should preserve the existing module state.
fn load_transition(
    state: Option<&ModuleState>,
    new_version: ModuleVersion,
) -> (Option<ModuleState>, LoadOutcome) {
    match state {
        None => {
            let new_state = ModuleState {
                current: Some(new_version),
                old: None,
                holders_of_old: BTreeSet::new(),
            };
            (Some(new_state), LoadOutcome::InitialLoad)
        }
        Some(s) => match (&s.current, &s.old) {
            (None, None) => {
                // Slotless entry: a caller-supplied snapshot can carry a map
                // entry with neither slot occupied; no `would_*` operation
                // produces this state (purge and soft purge remove old-only
                // entries). Treat as initial load.
                let new_state = ModuleState {
                    current: Some(new_version),
                    old: None,
                    holders_of_old: BTreeSet::new(),
                };
                (Some(new_state), LoadOutcome::InitialLoad)
            }
            (None, Some(v_old)) => {
                // Deleted state: current moved to old via would_delete.
                // The old slot is live; current is vacant. Loading any label,
                // including one equal to the old slot's label (which then
                // names two distinct code areas), populates the current slot
                // while the old slot and its holders stay untouched. OTP's
                // code_server.erl:323-329 checks `erlang:module_loaded(Mod)`
                // before deciding whether to do_purge; in the deleted state
                // that returns false, so no auto-purge occurs for either
                // load_binary (Purge=true) or load_file (Purge=false). The
                // load then calls erlang:finish_loading/1, whose `not_purged`
                // guard is `curr.code_hdr && old.code_hdr`
                // (beam_bif_load.c:446). In the deleted state curr.code_hdr is
                // NULL, so the guard short-circuits to false: the occupancy
                // guard passes regardless of refcount / holders. (The guard
                // only excludes the occupied-slot rejection; a complete load
                // still requires the object-code bytes to load.)
                // beam_make_current_old (beam_bif_load.c:2468-2475) skips the
                // make-current-old block when curr.code_hdr is NULL and
                // returns NIL, leaving the OLD slot untouched;
                // erts_finish_loading then writes the new code into `curr`
                // only (beam_load.c:307,315). Verified against pinned OTP
                // 29.1.2: reloading the same `.beam` in the deleted state
                // returns `{module, M}` and the old holder survives until a
                // later purge.
                //
                // Post-state: current=Some(new), old=Some(v_old) preserved,
                // holders_of_old carried forward. (holders_of_old gates the
                // PURGE / soft-purge operations -- a valid refcount proxy
                // there -- but finish_loading checks slot occupancy, not
                // refcount, so it does not gate this load.)
                let new_state = ModuleState {
                    current: Some(new_version),
                    old: Some(v_old.clone()),
                    holders_of_old: s.holders_of_old.clone(),
                };
                (Some(new_state), LoadOutcome::LoadedIntoDeletedSlot)
            }
            (Some(current_ver), old_slot) => {
                if current_ver == &new_version {
                    // Label-as-identity: see scope doc "Model simplifications"
                    // for the current-slot same-label simplification.
                    return (None, LoadOutcome::AlreadyCurrent);
                }
                match old_slot {
                    None => {
                        let new_state = ModuleState {
                            current: Some(new_version),
                            old: Some(current_ver.clone()),
                            holders_of_old: BTreeSet::new(),
                        };
                        (Some(new_state), LoadOutcome::LoadedAfterShift)
                    }
                    Some(_) => {
                        let killed = s.holders_of_old.clone();
                        let new_state = ModuleState {
                            current: Some(new_version),
                            old: Some(current_ver.clone()),
                            holders_of_old: BTreeSet::new(),
                        };
                        (Some(new_state), LoadOutcome::LoadedWithAutoPurge { killed })
                    }
                }
            }
        },
    }
}

// ---------------------------------------------------------------------------
// Purge
// ---------------------------------------------------------------------------

/// Outcome of [`would_purge`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PurgeOutcome {
    /// `old` was present and has been removed. Any processes holding old code
    /// are listed as `killed` (they receive an EXIT signal in the real runtime).
    Purged {
        /// Pids killed by the purge. May be empty if no processes held old code.
        killed: BTreeSet<Pid>,
    },

    /// No `old` version existed. Snapshot unchanged.
    NoOld,

    /// Module is not loaded at all. Snapshot unchanged.
    NotLoaded,
}

/// Predict the outcome of `code:purge/1`.
///
/// A brutal purge unconditionally removes the `old` version and kills any
/// processes still holding references to it. Killed processes are also removed
/// from every other module's `holders_of_old` set in the returned snapshot.
/// When `current` is absent (deleted state), purging `old` removes the module
/// entry from [`Snapshot::modules`] so no slotless entry remains.
///
/// - Not loaded (absent or neither slot occupied) -> [`PurgeOutcome::NotLoaded`].
/// - Current loaded, no old -> [`PurgeOutcome::NoOld`].
/// - Old present -> [`PurgeOutcome::Purged`]; old removed, holders killed.
pub fn would_purge(snap: &Snapshot, module: &Atom) -> (Snapshot, PurgeOutcome) {
    let state = snap.modules.get(module);

    match state {
        None => (snap.clone(), PurgeOutcome::NotLoaded),
        Some(s) => match (&s.current, &s.old) {
            (None, None) => (snap.clone(), PurgeOutcome::NotLoaded),
            (Some(_), None) => (snap.clone(), PurgeOutcome::NoOld),
            (cur, Some(_)) => {
                let killed = s.holders_of_old.clone();
                let mut modules = snap.modules.clone();
                if cur.is_some() {
                    modules.insert(
                        module.clone(),
                        ModuleState {
                            current: cur.clone(),
                            old: None,
                            holders_of_old: BTreeSet::new(),
                        },
                    );
                } else {
                    modules.remove(module);
                }
                remove_killed_holders(&mut modules, &killed);
                (Snapshot { modules }, PurgeOutcome::Purged { killed })
            }
        },
    }
}

// ---------------------------------------------------------------------------
// Soft purge
// ---------------------------------------------------------------------------

/// Outcome of [`would_soft_purge`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SoftPurgeOutcome {
    /// Old removed; no holders existed.
    Purged,

    /// Old has active holders; soft purge refuses to proceed. Snapshot
    /// unchanged. The analyzer should route this to a "must ensure processes
    /// release old code first" finding.
    BlockedByHolders {
        /// The processes holding the old version.
        holders: BTreeSet<Pid>,
    },

    /// No `old` version existed. Snapshot unchanged.
    NoOld,

    /// Module is not loaded at all. Snapshot unchanged.
    NotLoaded,
}

/// Predict the outcome of `code:soft_purge/1`.
///
/// A soft purge removes the `old` version only if no processes are still
/// holding references to it. If holders exist the purge is refused and the
/// snapshot is unchanged. When `current` is absent (deleted state), a
/// successful soft purge removes the module entry from [`Snapshot::modules`].
///
/// - Not loaded (absent or neither slot occupied) -> [`SoftPurgeOutcome::NotLoaded`].
/// - Current loaded, no old -> [`SoftPurgeOutcome::NoOld`].
/// - Old present, holders non-empty -> [`SoftPurgeOutcome::BlockedByHolders`].
/// - Old present, holders empty -> [`SoftPurgeOutcome::Purged`].
///
/// Holder evidence precondition: live OTP holder checks
/// (`erlang:check_process_code/2`) observe `old`-slot holders only after the
/// corresponding module shift or delete has actually occurred on the live
/// node. A simulated shift in this model cannot synthesize live holder
/// evidence for a version still in `current` on the peer, so refresh holder
/// evidence from the node after performing the real operation before
/// trusting [`SoftPurgeOutcome::Purged`] over the shifted state.
pub fn would_soft_purge(snap: &Snapshot, module: &Atom) -> (Snapshot, SoftPurgeOutcome) {
    let state = snap.modules.get(module);

    match state {
        None => (snap.clone(), SoftPurgeOutcome::NotLoaded),
        Some(s) => match (&s.current, &s.old) {
            (None, None) => (snap.clone(), SoftPurgeOutcome::NotLoaded),
            (Some(_), None) => (snap.clone(), SoftPurgeOutcome::NoOld),
            (cur, Some(_)) => {
                if !s.holders_of_old.is_empty() {
                    (
                        snap.clone(),
                        SoftPurgeOutcome::BlockedByHolders {
                            holders: s.holders_of_old.clone(),
                        },
                    )
                } else if cur.is_some() {
                    let new_state = ModuleState {
                        current: cur.clone(),
                        old: None,
                        holders_of_old: BTreeSet::new(),
                    };
                    let new_snap = with_module(snap, module.clone(), new_state);
                    (new_snap, SoftPurgeOutcome::Purged)
                } else {
                    let new_snap = without_module(snap, module);
                    (new_snap, SoftPurgeOutcome::Purged)
                }
            }
        },
    }
}

// ---------------------------------------------------------------------------
// Delete
// ---------------------------------------------------------------------------

/// Outcome of [`would_delete`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DeleteOutcome {
    /// `current` moved to `old`; the module no longer has a current version.
    /// The module entry remains (with old set) so a subsequent purge can clean
    /// it up.
    Deleted,

    /// The module already has both a `current` and an `old`. `code:delete/1`
    /// requires that the old slot be empty before moving current into it.
    /// Snapshot unchanged; the analyzer routes this to a "must purge before
    /// delete" finding.
    BlockedByExistingOld,

    /// No `current` version exists; nothing to delete. Snapshot unchanged.
    NoCurrent,
}

/// Predict the outcome of `code:delete/1`.
///
/// Delete marks the current version as old without loading a new version.
/// It is the first step in a two-step "module going away" workflow
/// (`delete` then `purge`). The operation fails if an old slot already exists.
///
/// - Not loaded (module absent) -> [`DeleteOutcome::NoCurrent`].
/// - `current` is `None` -> [`DeleteOutcome::NoCurrent`].
/// - `current` is `Some`, `old` is `Some` -> [`DeleteOutcome::BlockedByExistingOld`].
/// - `current` is `Some`, `old` is `None` -> [`DeleteOutcome::Deleted`]; current
///   moves to old, and `holders_of_old` starts empty because [`Snapshot`] does
///   not track processes executing `current`. `erlang:check_process_code/2`
///   only inspects the live node's `old` slot, so refreshing holder evidence
///   is meaningful only after the delete has actually occurred on the live
///   peer: a simulated delete cannot synthesize holder evidence for a
///   version still in `current` on the node.
pub fn would_delete(snap: &Snapshot, module: &Atom) -> (Snapshot, DeleteOutcome) {
    let state = snap.modules.get(module);

    match state {
        None => (snap.clone(), DeleteOutcome::NoCurrent),
        Some(s) => match &s.current {
            None => (snap.clone(), DeleteOutcome::NoCurrent),
            Some(current_ver) => {
                if s.old.is_some() {
                    (snap.clone(), DeleteOutcome::BlockedByExistingOld)
                } else {
                    let new_state = ModuleState {
                        current: None,
                        old: Some(current_ver.clone()),
                        holders_of_old: BTreeSet::new(),
                    };
                    let new_snap = with_module(snap, module.clone(), new_state);
                    (new_snap, DeleteOutcome::Deleted)
                }
            }
        },
    }
}

// ---------------------------------------------------------------------------
// Atomic load (code:atomic_load/1)
// ---------------------------------------------------------------------------

/// Outcome of [`would_atomic_load`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AtomicLoadOutcome {
    /// All modules loaded atomically. Per-module sub-outcomes are listed in
    /// input order. None of these is [`LoadOutcome::LoadedWithAutoPurge`] --
    /// that case is exactly the abort condition (see `NotPurged`), so a
    /// successful atomic load never auto-purges.
    Loaded {
        /// Per-module sub-outcome, in the order the modules were supplied.
        outcomes: Vec<(Atom, LoadOutcome)>,
    },

    /// Aborted: at least one module appears more than once in the input list.
    /// `erlang:finish_loading/1` runs a `seen`-flag pre-pass
    /// (`beam_bif_load.c:429-441`) before the `not_purged` pass, resets each
    /// module's `seen` flag to 0, then on each entry checks `seen` and sets it
    /// to 1; any module hit twice is flagged `duplicated` and the whole batch
    /// is rejected with `{error, [{M, duplicated}]}`.
    ///
    /// The whole batch is rejected and the snapshot is unchanged. Lists the
    /// modules that appeared more than once.
    Duplicated {
        /// Modules that appeared more than once in the input list.
        modules: BTreeSet<Atom>,
    },

    /// Aborted: at least one module has both version slots occupied
    /// (`current=Some, old=Some`). `erlang:finish_loading/1`'s `not_purged`
    /// guard fires unconditionally on slot occupancy (`curr.code_hdr &&
    /// old.code_hdr`, `beam_bif_load.c:446`), even if the requested label
    /// matches `current`, and unlike `code:load_binary/3`,
    /// `code:atomic_load/1` does **not** auto-purge.
    ///
    /// A module in the deleted state (`current=None, old=Some`) does NOT
    /// abort: `curr.code_hdr` is NULL so the guard short-circuits and the
    /// load succeeds (the [`LoadOutcome::LoadedIntoDeletedSlot`] sub-outcome),
    /// regardless of holders.
    ///
    /// The whole batch is rejected and the snapshot is unchanged. Lists the
    /// offending modules.
    NotPurged {
        /// Modules that could not be loaded because both version slots were
        /// occupied.
        modules: BTreeSet<Atom>,
    },
}

/// Predict the outcome of `code:atomic_load(Modules)` -- the all-or-nothing
/// multi-module loader (OTP-21+, the relup-safe load mechanism).
///
/// Two pre-passes reproduce `erlang:finish_loading/1`'s guards:
///
/// 1. **Duplicate-module check** (`beam_bif_load.c:429-441`): a `seen`-flag
///    sweep detects any module that appears more than once in the input list
///    and rejects the entire batch with
///    [`AtomicLoadOutcome::Duplicated`].
///
/// 2. **Slot-occupancy check** (`beam_bif_load.c:443-455`): a module that
///    already has both version slots occupied (`current=Some, old=Some`)
///    fails with `not_purged` unconditionally (including when the requested
///    label equals `current`) rather than auto-purging the old version. A
///    module in the deleted state (`current=None, old=Some`) does NOT abort:
///    `curr.code_hdr` is NULL so the guard short-circuits and the load
///    proceeds.
///
/// Both guards reject the whole batch like OTP. The duplicate summary is a
/// set of unique module names, though: OTP's reply lists one error per
/// occurrence after the first (a triple occurrence yields two entries), and
/// this model collapses that to one entry per offending module.
///
/// If neither pre-pass fires, every load is applied and per-module
/// sub-outcomes are returned ([`AtomicLoadOutcome::Loaded`]).
///
/// Failure conditions outside the version-slot model (`sticky_directory`,
/// `pending_on_load`, `badfile`) are not represented -- the same boundary
/// [`would_load`] draws.
///
/// Reference: `lib/kernel/src/code_server.erl::finish_loading/3` and
/// `do_finish_loading/2`; the atomicity, `duplicated`, and `not_purged`
/// reasons originate in the `erlang:finish_loading/1` BIF.
pub fn would_atomic_load(
    snap: &Snapshot,
    modules: &[(Atom, ModuleVersion)],
) -> (Snapshot, AtomicLoadOutcome) {
    // Pre-pass 1: seen-flag duplicate detection (beam_bif_load.c:429-441).
    // OTP resets each module's seen flag, then on each entry checks it and
    // sets it to 1; any module encountered a second time is flagged duplicated
    // and the whole batch is rejected.
    let mut seen: BTreeSet<Atom> = BTreeSet::new();
    let mut duplicated: BTreeSet<Atom> = BTreeSet::new();
    for (module, _) in modules {
        if !seen.insert(module.clone()) {
            duplicated.insert(module.clone());
        }
    }
    if !duplicated.is_empty() {
        return (
            snap.clone(),
            AtomicLoadOutcome::Duplicated {
                modules: duplicated,
            },
        );
    }

    // Pre-pass 2 + application: not_purged check (beam_bif_load.c:443-455).
    let mut predicted_modules = snap.modules.clone();
    let mut outcomes: Vec<(Atom, LoadOutcome)> = Vec::new();
    let mut not_purged: BTreeSet<Atom> = BTreeSet::new();

    for (module, version) in modules {
        if let Some(existing) = predicted_modules.get(module)
            && existing.current.is_some()
            && existing.old.is_some()
        {
            // Both version slots are occupied: finish_loading's `not_purged`
            // guard (`curr.code_hdr && old.code_hdr`, beam_bif_load.c:446)
            // fires regardless of version labels. A deleted-state module
            // (`current=None, old=Some`) does not abort because `curr.code_hdr`
            // is NULL.
            not_purged.insert(module.clone());
            continue;
        }
        let (new_state, outcome) = load_transition(predicted_modules.get(module), version.clone());
        debug_assert!(!matches!(outcome, LoadOutcome::LoadedWithAutoPurge { .. }));
        if let Some(new_state) = new_state {
            predicted_modules.insert(module.clone(), new_state);
        }
        outcomes.push((module.clone(), outcome));
    }

    if !not_purged.is_empty() {
        // All-or-nothing: nothing is applied, original snapshot returned.
        return (
            snap.clone(),
            AtomicLoadOutcome::NotPurged {
                modules: not_purged,
            },
        );
    }

    (
        Snapshot {
            modules: predicted_modules,
        },
        AtomicLoadOutcome::Loaded { outcomes },
    )
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

/// Return a new snapshot with `module` updated to `new_state`. Cloning the
/// BTreeMap is O(n) where n is bounded by the number of loaded modules.
fn with_module(snap: &Snapshot, module: Atom, new_state: ModuleState) -> Snapshot {
    let mut modules = snap.modules.clone();
    modules.insert(module, new_state);
    Snapshot { modules }
}

/// Return a new snapshot with `module` removed.
fn without_module(snap: &Snapshot, module: &Atom) -> Snapshot {
    let mut modules = snap.modules.clone();
    modules.remove(module);
    Snapshot { modules }
}

/// Remove processes killed by a purge from every module's `holders_of_old`.
fn remove_killed_holders(modules: &mut BTreeMap<Atom, ModuleState>, killed: &BTreeSet<Pid>) {
    if killed.is_empty() {
        return;
    }
    for state in modules.values_mut() {
        state.holders_of_old.retain(|pid| !killed.contains(pid));
    }
}
