use std::collections::{BTreeMap, BTreeSet};

use erly_symbols::{Atom, Pid};

use erly_inspect::code_server_model::{
    AtomicLoadOutcome, CodeServerModelError, DeleteOutcome, LoadOutcome, ModuleState,
    ModuleVersion, PurgeOutcome, Snapshot, SoftPurgeOutcome, is_holding_old, is_safe_to_load,
    is_safe_to_load_file, processes_holding_old, versions_present, would_atomic_load, would_delete,
    would_load, would_purge, would_soft_purge,
};

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

fn ver(s: &str) -> ModuleVersion {
    ModuleVersion(std::borrow::Cow::Owned(s.to_owned()))
}

fn pid(node: &str, id: u32, serial: u32) -> Pid {
    Pid::new(Atom::known(node), id, serial, 1)
}

fn snap_with(module: Atom, state: ModuleState) -> Snapshot {
    let mut modules = BTreeMap::new();
    modules.insert(module, state);
    Snapshot { modules }
}

fn empty_snap() -> Snapshot {
    Snapshot::default()
}

fn state_current_only(ver_str: &str) -> ModuleState {
    ModuleState {
        current: Some(ver(ver_str)),
        old: None,
        holders_of_old: BTreeSet::new(),
    }
}

fn state_current_and_old(cur: &str, old: &str) -> ModuleState {
    ModuleState {
        current: Some(ver(cur)),
        old: Some(ver(old)),
        holders_of_old: BTreeSet::new(),
    }
}

fn state_current_old_with_holders(cur: &str, old: &str, holders: BTreeSet<Pid>) -> ModuleState {
    ModuleState {
        current: Some(ver(cur)),
        old: Some(ver(old)),
        holders_of_old: holders,
    }
}

// ---------------------------------------------------------------------------
// would_load
// ---------------------------------------------------------------------------

#[test]
fn load_initial_load() {
    let module = Atom::known("myapp");
    let snap = empty_snap();
    let (new_snap, outcome) = would_load(&snap, &module, ver("1.0.0"));
    assert_eq!(outcome, LoadOutcome::InitialLoad);
    let state = new_snap.modules.get(&module).unwrap();
    assert_eq!(state.current, Some(ver("1.0.0")));
    assert!(state.old.is_none());
    assert!(state.holders_of_old.is_empty());
    new_snap.validate().expect("valid after initial load");
}

#[test]
fn load_after_shift() {
    let module = Atom::known("myapp");
    let snap = snap_with(module.clone(), state_current_only("1.0.0"));
    let (new_snap, outcome) = would_load(&snap, &module, ver("2.0.0"));
    assert_eq!(outcome, LoadOutcome::LoadedAfterShift);
    let state = new_snap.modules.get(&module).unwrap();
    assert_eq!(state.current, Some(ver("2.0.0")));
    assert_eq!(state.old, Some(ver("1.0.0")));
    assert!(state.holders_of_old.is_empty());
    new_snap.validate().expect("valid after shift");
}

#[test]
fn load_with_auto_purge_no_holders() {
    let module = Atom::known("myapp");
    let snap = snap_with(module.clone(), state_current_and_old("2.0.0", "1.0.0"));
    let (new_snap, outcome) = would_load(&snap, &module, ver("3.0.0"));
    assert_eq!(
        outcome,
        LoadOutcome::LoadedWithAutoPurge {
            killed: BTreeSet::new()
        }
    );
    let state = new_snap.modules.get(&module).unwrap();
    assert_eq!(state.current, Some(ver("3.0.0")));
    assert_eq!(state.old, Some(ver("2.0.0")));
    assert!(state.holders_of_old.is_empty());
    new_snap.validate().expect("valid after auto-purge");
}

#[test]
fn load_with_auto_purge_with_holders() {
    let module = Atom::known("myapp");
    let holder1 = pid("node@host", 42, 0);
    let holder2 = pid("node@host", 43, 0);
    let mut holders = BTreeSet::new();
    holders.insert(holder1.clone());
    holders.insert(holder2.clone());
    let snap = snap_with(
        module.clone(),
        state_current_old_with_holders("2.0.0", "1.0.0", holders.clone()),
    );
    let (new_snap, outcome) = would_load(&snap, &module, ver("3.0.0"));
    assert_eq!(
        outcome,
        LoadOutcome::LoadedWithAutoPurge { killed: holders }
    );
    let state = new_snap.modules.get(&module).unwrap();
    assert_eq!(state.current, Some(ver("3.0.0")));
    assert_eq!(state.old, Some(ver("2.0.0")));
    assert!(state.holders_of_old.is_empty());
    new_snap
        .validate()
        .expect("valid after auto-purge with holders");
}

#[test]
fn load_already_current() {
    let module = Atom::known("myapp");
    let original = snap_with(module.clone(), state_current_only("1.0.0"));
    let (new_snap, outcome) = would_load(&original, &module, ver("1.0.0"));
    assert_eq!(outcome, LoadOutcome::AlreadyCurrent);
    assert_eq!(new_snap, original);
}

// ---------------------------------------------------------------------------
// would_load -- deleted-state transitions (B1)
// ---------------------------------------------------------------------------

#[test]
fn load_deleted_state_same_label_loads_into_deleted_slot() {
    // current=None, old=Some("1.0.0"), load "1.0.0".
    // OTP (pinned 29.1.2): the deleted-state load succeeds for any label;
    // the same label then occupies both slots, naming two distinct code
    // areas. Verified live: `code:load_binary(M, "v1", Bin)` after delete
    // returns {module, M} and leaves the old slot for a later purge.
    let module = Atom::known("myapp");
    let state = ModuleState {
        current: None,
        old: Some(ver("1.0.0")),
        holders_of_old: BTreeSet::new(),
    };
    let original = snap_with(module.clone(), state);
    let (new_snap, outcome) = would_load(&original, &module, ver("1.0.0"));
    assert_eq!(outcome, LoadOutcome::LoadedIntoDeletedSlot);
    let s = new_snap.modules.get(&module).unwrap();
    assert_eq!(
        s.current,
        Some(ver("1.0.0")),
        "same-label reload populates the current slot"
    );
    assert_eq!(
        s.old,
        Some(ver("1.0.0")),
        "same-label reload preserves the old slot"
    );
    assert!(s.holders_of_old.is_empty());
    new_snap
        .validate()
        .expect("equal labels in distinct slots validate");
}

#[test]
fn would_load_in_deleted_state_with_holders_succeeds_and_preserves_old() {
    // current=None, old=Some("1.0.0"), holders={pid_a}, load "2.0.0".
    //
    // OTP fidelity: erlang:finish_loading/1's not_purged guard is
    // `curr.code_hdr && old.code_hdr` (beam_bif_load.c:446). In the deleted
    // state curr.code_hdr is NULL, so the guard short-circuits to false: the
    // occupancy guard passes regardless of how many processes hold the old
    // version. (The guard only excludes the occupied-slot rejection; a
    // complete load still requires the object-code bytes to load.)
    // beam_make_current_old (beam_bif_load.c:2468-2475) confirms:
    // when curr.code_hdr is NULL the make-current-old block is skipped entirely
    // and it returns NIL, leaving the OLD slot untouched. erts_finish_loading
    // then writes the new code into `curr` only (beam_load.c:307,315), never
    // touching `old`.
    //
    // Correct post-state: current=Some("2.0.0"), old=Some("1.0.0"),
    // holders_of_old preserved. (An earlier model wrongly called this state
    // "forbidden"; the otp_fidelity Group C property now asserts it directly.)
    let module = Atom::known("myapp");
    let pid_a = pid("node@host", 7, 0);
    let mut holders = BTreeSet::new();
    holders.insert(pid_a.clone());
    let state = ModuleState {
        current: None,
        old: Some(ver("1.0.0")),
        holders_of_old: holders.clone(),
    };
    let original = snap_with(module.clone(), state);
    let (new_snap, outcome) = would_load(&original, &module, ver("2.0.0"));

    assert_eq!(outcome, LoadOutcome::LoadedIntoDeletedSlot);
    let s = new_snap
        .modules
        .get(&module)
        .expect("module present after deleted-state load");
    assert_eq!(
        s.current,
        Some(ver("2.0.0")),
        "deleted-state load: new code occupies the current slot"
    );
    assert_eq!(
        s.old,
        Some(ver("1.0.0")),
        "deleted-state load: the pre-existing old version is preserved"
    );
    assert_eq!(
        s.holders_of_old, holders,
        "deleted-state load: holders of old are carried forward (no purge)"
    );
    new_snap
        .validate()
        .expect("valid after deleted-state load that preserves old");
}

#[test]
fn would_load_in_deleted_state_without_holders_preserves_old() {
    // current=None, old=Some("1.0.0"), holders={}, load "2.0.0".
    //
    // OTP fidelity: the deleted-state load succeeds and PRESERVES the old slot
    // regardless of holders. finish_loading's not_purged guard is
    // `curr.code_hdr && old.code_hdr` (beam_bif_load.c:446); curr.code_hdr is
    // NULL in the deleted state, so the guard short-circuits and the load runs.
    // erts_finish_loading writes the new code into `curr` only
    // (beam_load.c:307,315); the old slot is untouched. The model previously
    // (wrongly) returned InitialLoad with old=None here, dropping the old slot.
    // Expected: LoadedIntoDeletedSlot, current=Some("2.0.0"), old=Some("1.0.0"),
    // holders empty.
    let module = Atom::known("myapp");
    let state = ModuleState {
        current: None,
        old: Some(ver("1.0.0")),
        holders_of_old: BTreeSet::new(),
    };
    let snap = snap_with(module.clone(), state);
    let (new_snap, outcome) = would_load(&snap, &module, ver("2.0.0"));
    assert_eq!(outcome, LoadOutcome::LoadedIntoDeletedSlot);
    let s = new_snap.modules.get(&module).unwrap();
    assert_eq!(s.current, Some(ver("2.0.0")));
    assert_eq!(
        s.old,
        Some(ver("1.0.0")),
        "old must be preserved after deleted-state load (BEAM leaves it untouched)"
    );
    assert!(s.holders_of_old.is_empty());
    new_snap
        .validate()
        .expect("valid after fresh load from deleted-no-holders state");
}

// ---------------------------------------------------------------------------
// would_purge
// ---------------------------------------------------------------------------

#[test]
fn purge_with_old_and_holders() {
    let module = Atom::known("myapp");
    let holder = pid("node@host", 10, 0);
    let mut holders = BTreeSet::new();
    holders.insert(holder.clone());
    let snap = snap_with(
        module.clone(),
        state_current_old_with_holders("2.0.0", "1.0.0", holders.clone()),
    );
    let (new_snap, outcome) = would_purge(&snap, &module);
    assert_eq!(outcome, PurgeOutcome::Purged { killed: holders });
    let state = new_snap.modules.get(&module).unwrap();
    assert!(state.old.is_none());
    assert!(
        state.holders_of_old.is_empty(),
        "purge removes every holder of the purged generation"
    );
    assert_eq!(
        state.current,
        Some(ver("2.0.0")),
        "purge removes only the old generation; current is retained"
    );
    new_snap.validate().expect("valid after purge");
}

#[test]
fn purge_with_old_no_holders() {
    let module = Atom::known("myapp");
    let snap = snap_with(module.clone(), state_current_and_old("2.0.0", "1.0.0"));
    let (new_snap, outcome) = would_purge(&snap, &module);
    assert_eq!(
        outcome,
        PurgeOutcome::Purged {
            killed: BTreeSet::new()
        }
    );
    let state = new_snap.modules.get(&module).unwrap();
    assert!(state.old.is_none());
    assert_eq!(
        state.current,
        Some(ver("2.0.0")),
        "purge removes only the old generation; current is retained"
    );
    new_snap.validate().expect("valid after purge no holders");
}

#[test]
fn purge_no_old() {
    let module = Atom::known("myapp");
    let original = snap_with(module.clone(), state_current_only("1.0.0"));
    let (new_snap, outcome) = would_purge(&original, &module);
    assert_eq!(outcome, PurgeOutcome::NoOld);
    assert_eq!(new_snap, original);
}

#[test]
fn purge_not_loaded() {
    let module = Atom::known("myapp");
    let other = Atom::known("other");
    let original = snap_with(other, state_current_only("1.0.0"));
    let (new_snap, outcome) = would_purge(&original, &module);
    assert_eq!(outcome, PurgeOutcome::NotLoaded);
    assert_eq!(new_snap, original);
}

// ---------------------------------------------------------------------------
// would_soft_purge
// ---------------------------------------------------------------------------

#[test]
fn soft_purge_blocked_by_holders() {
    let module = Atom::known("myapp");
    let holder = pid("node@host", 7, 0);
    let mut holders = BTreeSet::new();
    holders.insert(holder.clone());
    let original = snap_with(
        module.clone(),
        state_current_old_with_holders("2.0.0", "1.0.0", holders.clone()),
    );
    let (new_snap, outcome) = would_soft_purge(&original, &module);
    assert_eq!(outcome, SoftPurgeOutcome::BlockedByHolders { holders });
    assert_eq!(new_snap, original);
}

#[test]
fn soft_purge_succeeds_no_holders() {
    let module = Atom::known("myapp");
    let snap = snap_with(module.clone(), state_current_and_old("2.0.0", "1.0.0"));
    let (new_snap, outcome) = would_soft_purge(&snap, &module);
    assert_eq!(outcome, SoftPurgeOutcome::Purged);
    let state = new_snap.modules.get(&module).unwrap();
    assert!(state.old.is_none());
    assert!(state.holders_of_old.is_empty());
    assert_eq!(
        state.current,
        Some(ver("2.0.0")),
        "soft purge removes only the old generation; current is retained"
    );
    new_snap.validate().expect("valid after soft purge");
}

#[test]
fn soft_purge_no_old() {
    let module = Atom::known("myapp");
    let original = snap_with(module.clone(), state_current_only("1.0.0"));
    let (new_snap, outcome) = would_soft_purge(&original, &module);
    assert_eq!(outcome, SoftPurgeOutcome::NoOld);
    assert_eq!(new_snap, original);
}

#[test]
fn soft_purge_not_loaded() {
    let module = Atom::known("myapp");
    let original = empty_snap();
    let (new_snap, outcome) = would_soft_purge(&original, &module);
    assert_eq!(outcome, SoftPurgeOutcome::NotLoaded);
    assert_eq!(new_snap, original);
}

// ---------------------------------------------------------------------------
// would_delete
// ---------------------------------------------------------------------------

#[test]
fn delete_current_to_old() {
    let module = Atom::known("myapp");
    let snap = snap_with(module.clone(), state_current_only("1.0.0"));
    let (new_snap, outcome) = would_delete(&snap, &module);
    assert_eq!(outcome, DeleteOutcome::Deleted);
    let state = new_snap.modules.get(&module).unwrap();
    assert!(state.current.is_none());
    assert_eq!(state.old, Some(ver("1.0.0")));
    assert!(state.holders_of_old.is_empty());
    new_snap.validate().expect("valid after delete");
}

#[test]
fn delete_blocked_by_existing_old() {
    let module = Atom::known("myapp");
    let original = snap_with(module.clone(), state_current_and_old("2.0.0", "1.0.0"));
    let (new_snap, outcome) = would_delete(&original, &module);
    assert_eq!(outcome, DeleteOutcome::BlockedByExistingOld);
    assert_eq!(new_snap, original);
}

#[test]
fn delete_no_current_module_absent() {
    let module = Atom::known("myapp");
    let original = empty_snap();
    let (new_snap, outcome) = would_delete(&original, &module);
    assert_eq!(outcome, DeleteOutcome::NoCurrent);
    assert_eq!(new_snap, original);
}

#[test]
fn delete_no_current_current_is_none() {
    let module = Atom::known("myapp");
    let state = ModuleState {
        current: None,
        old: Some(ver("1.0.0")),
        holders_of_old: BTreeSet::new(),
    };
    let original = snap_with(module.clone(), state);
    let (new_snap, outcome) = would_delete(&original, &module);
    assert_eq!(outcome, DeleteOutcome::NoCurrent);
    assert_eq!(new_snap, original);
}

// ---------------------------------------------------------------------------
// Snapshot::validate -- error variant reachability
// ---------------------------------------------------------------------------

#[test]
fn validate_holders_without_old() {
    let module = Atom::known("myapp");
    let holder = pid("node@host", 99, 0);
    let mut holders = BTreeSet::new();
    holders.insert(holder);
    let state = ModuleState {
        current: Some(ver("1.0.0")),
        old: None,
        holders_of_old: holders.clone(),
    };
    let snap = snap_with(module.clone(), state);
    let err = snap.validate().unwrap_err();
    assert!(
        matches!(&err, CodeServerModelError::HoldersWithoutOld { module: m, holders: h }
            if m == &module && h == &holders),
        "unexpected error: {err:?}"
    );
}

#[test]
fn validate_allows_same_label_in_distinct_slots() {
    // A same-label reload into a deleted module leaves the same label in both
    // slots, naming two distinct code areas. That state is valid.
    let module = Atom::known("myapp");
    let state = ModuleState {
        current: Some(ver("1.0.0")),
        old: Some(ver("1.0.0")),
        holders_of_old: BTreeSet::new(),
    };
    let snap = snap_with(module, state);
    snap.validate()
        .expect("equal labels in distinct slots validate");
}

#[test]
fn validate_empty_snap_is_ok() {
    empty_snap().validate().expect("empty snapshot is valid");
}

// ---------------------------------------------------------------------------
// Predicate queries
// ---------------------------------------------------------------------------

#[test]
fn is_safe_to_load_not_loaded() {
    let snap = empty_snap();
    assert!(is_safe_to_load(&snap, &Atom::known("myapp")));
}

#[test]
fn is_safe_to_load_current_only() {
    let module = Atom::known("myapp");
    let snap = snap_with(module.clone(), state_current_only("1.0.0"));
    assert!(is_safe_to_load(&snap, &module));
}

#[test]
fn is_safe_to_load_old_no_holders() {
    let module = Atom::known("myapp");
    let snap = snap_with(module.clone(), state_current_and_old("2.0.0", "1.0.0"));
    assert!(is_safe_to_load(&snap, &module));
}

#[test]
fn is_safe_to_load_old_with_holders() {
    let module = Atom::known("myapp");
    let holder = pid("node@host", 5, 0);
    let mut holders = BTreeSet::new();
    holders.insert(holder);
    let snap = snap_with(
        module.clone(),
        state_current_old_with_holders("2.0.0", "1.0.0", holders),
    );
    assert!(!is_safe_to_load(&snap, &module));
}

#[test]
fn processes_holding_old_not_loaded() {
    let snap = empty_snap();
    assert!(processes_holding_old(&snap, &Atom::known("myapp")).is_empty());
}

#[test]
fn processes_holding_old_with_holders() {
    let module = Atom::known("myapp");
    let holder = pid("node@host", 11, 0);
    let mut holders = BTreeSet::new();
    holders.insert(holder.clone());
    let snap = snap_with(
        module.clone(),
        state_current_old_with_holders("2.0.0", "1.0.0", holders.clone()),
    );
    assert_eq!(processes_holding_old(&snap, &module), &holders);
}

#[test]
fn versions_present_empty() {
    assert!(versions_present(&empty_snap()).is_empty());
}

#[test]
fn versions_present_current_and_old() {
    let module = Atom::known("myapp");
    let snap = snap_with(module.clone(), state_current_and_old("2.0.0", "1.0.0"));
    let vp = versions_present(&snap);
    assert!(vp.contains(&(module.clone(), ver("2.0.0"))));
    assert!(vp.contains(&(module.clone(), ver("1.0.0"))));
    assert_eq!(vp.len(), 2);
}

#[test]
fn is_holding_old_not_loaded() {
    let p = pid("node@host", 1, 0);
    let snap = empty_snap();
    assert!(!is_holding_old(&snap, &p, &Atom::known("myapp")));
}

#[test]
fn is_holding_old_true() {
    let module = Atom::known("myapp");
    let holder = pid("node@host", 20, 0);
    let mut holders = BTreeSet::new();
    holders.insert(holder.clone());
    let snap = snap_with(
        module.clone(),
        state_current_old_with_holders("2.0.0", "1.0.0", holders),
    );
    assert!(is_holding_old(&snap, &holder, &module));
}

#[test]
fn is_holding_old_false_not_in_set() {
    let module = Atom::known("myapp");
    let holder = pid("node@host", 20, 0);
    let other_pid = pid("node@host", 99, 0);
    let mut holders = BTreeSet::new();
    holders.insert(holder);
    let snap = snap_with(
        module.clone(),
        state_current_old_with_holders("2.0.0", "1.0.0", holders),
    );
    assert!(!is_holding_old(&snap, &other_pid, &module));
}

// ---------------------------------------------------------------------------
// Sequence sanity: delete then purge workflow
// ---------------------------------------------------------------------------

#[test]
fn delete_then_purge_workflow() {
    let module = Atom::known("myapp");
    let snap0 = snap_with(module.clone(), state_current_only("1.0.0"));

    let (snap1, del_outcome) = would_delete(&snap0, &module);
    assert_eq!(del_outcome, DeleteOutcome::Deleted);
    snap1.validate().expect("valid after delete");

    let (snap2, purge_outcome) = would_purge(&snap1, &module);
    assert_eq!(
        purge_outcome,
        PurgeOutcome::Purged {
            killed: BTreeSet::new()
        }
    );
    snap2.validate().expect("valid after purge");
    assert!(
        !snap2.modules.contains_key(&module),
        "purging an old-only module removes its empty map entry"
    );
}

// ---------------------------------------------------------------------------
// AlreadyCurrent preserves snapshot identity
// ---------------------------------------------------------------------------

#[test]
fn already_current_snapshot_unchanged_with_old_present() {
    let module = Atom::known("myapp");
    let original = snap_with(module.clone(), state_current_and_old("2.0.0", "1.0.0"));
    let (new_snap, outcome) = would_load(&original, &module, ver("2.0.0"));
    assert_eq!(outcome, LoadOutcome::AlreadyCurrent);
    assert_eq!(new_snap, original);
}

// ---------------------------------------------------------------------------
// is_safe_to_load -- deleted state with holders is safe
// ---------------------------------------------------------------------------

#[test]
fn is_safe_to_load_deleted_state_with_holders_is_safe() {
    // current=None, old=Some("1.0.0"), holders={p1}.
    // Module is in deleted state: erlang:module_loaded returns false,
    // so no auto-purge can occur on load. is_safe_to_load returns true because
    // its contract is "would this load kill running processes via auto-purge?"
    // -- the answer is no. The load itself succeeds (LoadedIntoDeletedSlot,
    // old preserved, no processes killed); safety is a distinct concern.
    let module = Atom::known("myapp");
    let holder = pid("node@host", 7, 0);
    let mut holders = BTreeSet::new();
    holders.insert(holder);
    let state = ModuleState {
        current: None,
        old: Some(ver("1.0.0")),
        holders_of_old: holders,
    };
    let snap = snap_with(module.clone(), state);
    assert!(
        is_safe_to_load(&snap, &module),
        "deleted state with holders: no auto-purge can occur, so is_safe_to_load \
         is true (safety is a distinct concern from the load outcome)"
    );
}

// ---------------------------------------------------------------------------
// would_load -- zombie entry (current=None, old=None)
// ---------------------------------------------------------------------------

#[test]
fn load_zombie_entry_treated_as_initial_load() {
    // Slotless state: current=None, old=None. A caller-supplied snapshot can
    // carry such an entry (no operation produces it; purge and soft purge
    // remove old-only entries). would_load must treat this as InitialLoad
    // and produce a valid snapshot with current=Some(new_version), old=None.
    let module = Atom::known("myapp");
    let state = ModuleState {
        current: None,
        old: None,
        holders_of_old: BTreeSet::new(),
    };
    let snap = snap_with(module.clone(), state);
    let (new_snap, outcome) = would_load(&snap, &module, ver("2.0.0"));
    assert_eq!(outcome, LoadOutcome::InitialLoad);
    let s = new_snap.modules.get(&module).unwrap();
    assert_eq!(s.current, Some(ver("2.0.0")));
    assert!(s.old.is_none());
    assert!(s.holders_of_old.is_empty());
    new_snap
        .validate()
        .expect("valid after load from zombie state");
}

// ---------------------------------------------------------------------------
// would_atomic_load (code:atomic_load/1) -- all-or-nothing, strict (no purge)
// ---------------------------------------------------------------------------

#[test]
fn atomic_load_fresh_modules_all_load() {
    let a = Atom::known("mod_a");
    let b = Atom::known("mod_b");
    let (new_snap, outcome) = would_atomic_load(
        &empty_snap(),
        &[(a.clone(), ver("1.0.0")), (b.clone(), ver("1.0.0"))],
    );

    match outcome {
        AtomicLoadOutcome::Loaded { outcomes } => {
            assert_eq!(outcomes.len(), 2);
            assert_eq!(outcomes[0], (a.clone(), LoadOutcome::InitialLoad));
            assert_eq!(outcomes[1], (b.clone(), LoadOutcome::InitialLoad));
        }
        other => panic!("expected Loaded, got {other:?}"),
    }
    let expected = {
        let mut modules = BTreeMap::new();
        modules.insert(a.clone(), state_current_only("1.0.0"));
        modules.insert(b.clone(), state_current_only("1.0.0"));
        Snapshot { modules }
    };
    assert_eq!(
        new_snap, expected,
        "each fresh module lands in the current slot only"
    );
    new_snap.validate().expect("valid after atomic load");
}

/// The per-module outcomes follow the request order, not lexical order:
/// the first requested module reports first even when its name sorts last.
#[test]
fn atomic_load_reports_outcomes_in_request_order() {
    let zz = Atom::known("zz_last");
    let aa = Atom::known("aa_first");
    let (new_snap, outcome) = would_atomic_load(
        &empty_snap(),
        &[(zz.clone(), ver("1.0.0")), (aa.clone(), ver("1.0.0"))],
    );

    match outcome {
        AtomicLoadOutcome::Loaded { outcomes } => {
            assert_eq!(outcomes.len(), 2);
            assert_eq!(
                outcomes[0],
                (zz, LoadOutcome::InitialLoad),
                "first requested module must report first"
            );
            assert_eq!(outcomes[1], (aa, LoadOutcome::InitialLoad));
        }
        other => panic!("expected Loaded, got {other:?}"),
    }
    new_snap.validate().expect("valid after atomic load");
}

#[test]
fn atomic_load_aborts_when_a_module_has_old_code() {
    // mod_b already has both slots full; loading a new version would need a
    // purge, which atomic_load refuses. The whole batch (including the
    // otherwise-loadable mod_a) is rejected and the snapshot is unchanged.
    let a = Atom::known("mod_a");
    let b = Atom::known("mod_b");
    let mut modules = BTreeMap::new();
    modules.insert(b.clone(), state_current_and_old("2.0.0", "1.0.0"));
    let original = Snapshot { modules };

    let (new_snap, outcome) = would_atomic_load(
        &original,
        &[(a.clone(), ver("1.0.0")), (b.clone(), ver("3.0.0"))],
    );

    match outcome {
        AtomicLoadOutcome::NotPurged { modules } => {
            assert!(modules.contains(&b), "mod_b needs a purge");
            assert!(!modules.contains(&a), "mod_a does not");
            assert_eq!(modules.len(), 1);
        }
        other => panic!("expected NotPurged, got {other:?}"),
    }
    // Atomicity: nothing applied, mod_a never loaded.
    assert_eq!(new_snap, original, "snapshot must be unchanged on abort");
    assert!(!new_snap.modules.contains_key(&a));
}

#[test]
fn atomic_load_collects_every_not_purged_module() {
    let a = Atom::known("mod_a");
    let b = Atom::known("mod_b");
    let mut modules = BTreeMap::new();
    modules.insert(a.clone(), state_current_and_old("2.0.0", "1.0.0"));
    modules.insert(b.clone(), state_current_and_old("2.0.0", "1.0.0"));
    let original = Snapshot { modules };

    let (new_snap, outcome) = would_atomic_load(
        &original,
        &[(a.clone(), ver("3.0.0")), (b.clone(), ver("3.0.0"))],
    );

    match outcome {
        AtomicLoadOutcome::NotPurged { modules } => {
            assert!(modules.contains(&a) && modules.contains(&b));
            assert_eq!(modules.len(), 2, "both offending modules reported");
        }
        other => panic!("expected NotPurged, got {other:?}"),
    }
    // Atomicity: both refusals abort the whole batch.
    assert_eq!(
        new_snap, original,
        "multi-refusal abort leaves the snapshot unchanged"
    );
}

#[test]
fn atomic_load_shift_into_empty_old_slot_succeeds() {
    // current-only module: loading a new version shifts current->old (the old
    // slot was empty), no purge needed, so atomic load succeeds.
    let a = Atom::known("mod_a");
    let original = snap_with(a.clone(), state_current_only("1.0.0"));

    let (new_snap, outcome) = would_atomic_load(&original, &[(a.clone(), ver("2.0.0"))]);

    match outcome {
        AtomicLoadOutcome::Loaded { outcomes } => {
            assert_eq!(outcomes, vec![(a.clone(), LoadOutcome::LoadedAfterShift)]);
        }
        other => panic!("expected Loaded, got {other:?}"),
    }
    assert_eq!(new_snap.modules[&a].current, Some(ver("2.0.0")));
    assert_eq!(new_snap.modules[&a].old, Some(ver("1.0.0")));
    assert!(
        new_snap.modules[&a].holders_of_old.is_empty(),
        "the shifted-out generation starts with no recorded holders"
    );
    new_snap
        .validate()
        .expect("valid after atomic shift into the empty old slot");
}

#[test]
fn atomic_load_already_current_is_not_a_failure() {
    // Loading the version already current is a no-op, not a not_purged abort.
    // The control uses a current-only state: with both slots occupied the
    // not_purged pre-pass refuses the module regardless of the requested
    // version, which the occupied-slot test below covers separately.
    let a = Atom::known("mod_a");
    let original = snap_with(a.clone(), state_current_only("1.0.0"));

    let (new_snap, outcome) = would_atomic_load(&original, &[(a.clone(), ver("1.0.0"))]);

    match outcome {
        AtomicLoadOutcome::Loaded { outcomes } => {
            assert_eq!(outcomes, vec![(a.clone(), LoadOutcome::AlreadyCurrent)]);
        }
        other => panic!("expected Loaded, got {other:?}"),
    }
    assert_eq!(
        new_snap, original,
        "no-op load leaves the snapshot unchanged"
    );
}

// ---------------------------------------------------------------------------
// is_safe_to_load_file -- slot-occupancy predicate for load_file/1 semantics
// ---------------------------------------------------------------------------

#[test]
fn is_safe_to_load_file_not_loaded() {
    // Module absent: no slots occupied, safe to load.
    assert!(is_safe_to_load_file(&empty_snap(), &Atom::known("myapp")));
}

#[test]
fn is_safe_to_load_file_current_only() {
    // Only current slot filled: old slot empty, safe to load.
    let module = Atom::known("myapp");
    let snap = snap_with(module.clone(), state_current_only("1.0.0"));
    assert!(is_safe_to_load_file(&snap, &module));
}

#[test]
fn is_safe_to_load_file_both_slots_no_holders_is_unsafe() {
    // Both slots occupied, no holders. Under load_binary/3 auto-purge semantics
    // this is "safe" (no processes killed). Under load_file/1 semantics it is
    // UNSAFE: finish_loading_1's not_purged guard fires on `curr.code_hdr &&
    // old.code_hdr` (beam_bif_load.c:446), slot-occupancy only, and returns
    // not_purged. is_safe_to_load_file must return false here regardless of
    // holders.
    let module = Atom::known("myapp");
    let snap = snap_with(module.clone(), state_current_and_old("2.0.0", "1.0.0"));
    assert!(
        !is_safe_to_load_file(&snap, &module),
        "both slots occupied with no holders must be unsafe for load_file/1"
    );
}

#[test]
fn is_safe_to_load_file_both_slots_with_holders_is_unsafe() {
    // Both slots occupied, holders present. This fixture exercises only
    // is_safe_to_load_file, which must stay false on slot occupancy alone;
    // the auto-purge predicate owns its own fixture.
    let module = Atom::known("myapp");
    let holder = pid("node@host", 5, 0);
    let mut holders = BTreeSet::new();
    holders.insert(holder);
    let snap = snap_with(
        module.clone(),
        state_current_old_with_holders("2.0.0", "1.0.0", holders),
    );
    assert!(!is_safe_to_load_file(&snap, &module));
}

#[test]
fn is_safe_to_load_file_deleted_state_with_holders_is_safe() {
    // current=None, old=Some, holders present. curr.code_hdr is NULL so
    // finish_loading_1's occupancy guard short-circuits and does not reject
    // the load, regardless of holder count. is_safe_to_load_file returns true.
    let module = Atom::known("myapp");
    let holder = pid("node@host", 7, 0);
    let mut holders = BTreeSet::new();
    holders.insert(holder);
    let state = ModuleState {
        current: None,
        old: Some(ver("1.0.0")),
        holders_of_old: holders,
    };
    let snap = snap_with(module.clone(), state);
    assert!(is_safe_to_load_file(&snap, &module));
}

// ---------------------------------------------------------------------------
// would_atomic_load -- duplicate-module detection (seen-flag pre-pass)
// ---------------------------------------------------------------------------

#[test]
fn atomic_load_rejects_duplicate_module() {
    // OTP's finish_loading_1 runs a seen-flag pre-pass (beam_bif_load.c:429-441)
    // before the not_purged pass and rejects the entire batch with
    // {error, [{M, duplicated}]} on any duplicate module. The model must do the
    // same: the first time a module appears is fine; the second occurrence
    // triggers Duplicated for that atom and the whole batch is rejected.
    let a = Atom::known("mod_a");
    let b = Atom::known("mod_b");
    let snap = empty_snap();

    let (_new_snap, outcome) = would_atomic_load(
        &snap,
        &[
            (a.clone(), ver("1.0.0")),
            (b.clone(), ver("1.0.0")),
            (a.clone(), ver("2.0.0")), // duplicate
        ],
    );

    match outcome {
        AtomicLoadOutcome::Duplicated { modules } => {
            assert!(modules.contains(&a), "mod_a is the duplicate");
            assert!(!modules.contains(&b), "mod_b appears only once");
            assert_eq!(modules.len(), 1);
        }
        other => panic!("expected Duplicated, got {other:?}"),
    }
}

#[test]
fn atomic_load_duplicate_does_not_apply_any_loads() {
    // Atomicity: a Duplicated result must leave the snapshot unchanged.
    let a = Atom::known("mod_a");
    let original = empty_snap();

    let (new_snap, outcome) = would_atomic_load(
        &original,
        &[(a.clone(), ver("1.0.0")), (a.clone(), ver("2.0.0"))],
    );

    assert!(
        matches!(outcome, AtomicLoadOutcome::Duplicated { .. }),
        "expected Duplicated"
    );
    assert_eq!(
        new_snap, original,
        "snapshot must be unchanged when batch is rejected for duplicates"
    );
}

#[test]
fn atomic_load_duplicate_reported_once_even_if_appears_three_times() {
    // The Duplicated set contains the module atom once regardless of how many
    // times it appears beyond the first.
    let a = Atom::known("mod_a");
    let snap = empty_snap();

    let (_snap, outcome) = would_atomic_load(
        &snap,
        &[
            (a.clone(), ver("1.0.0")),
            (a.clone(), ver("2.0.0")),
            (a.clone(), ver("3.0.0")),
        ],
    );

    match outcome {
        AtomicLoadOutcome::Duplicated { modules } => {
            assert_eq!(modules.len(), 1, "mod_a reported once in the set");
            assert!(modules.contains(&a));
        }
        other => panic!("expected Duplicated, got {other:?}"),
    }
}

// ---------------------------------------------------------------------------
// would_load -- deleted-state same-label with holders
// ---------------------------------------------------------------------------

/// Deleted-state same-label load with holders: the load populates the
/// current slot and carries the old slot and its holders forward untouched,
/// leaving one label in both slots.
///
/// OTP fidelity (pinned 29.1.2): `finish_loading`'s `not_purged` guard is
/// `curr.code_hdr && old.code_hdr`; `curr.code_hdr` is NULL in the deleted
/// state, so the guard short-circuits and the load succeeds regardless of
/// label or holders. Verified live: reloading the same `.beam` after delete
/// returns `{module, M}` and the old holder survives until a later purge.
#[test]
fn would_load_in_deleted_state_with_holders_same_label_loads_into_deleted_slot() {
    // current=None, old=Some("1.0.0"), holders={pid_a}, load "1.0.0".
    // Reverts-to-break: restoring a same-label AlreadyCurrent guard in the
    // deleted-state load path yields AlreadyCurrent with an unchanged
    // snapshot, failing the outcome and post-state assertions below.
    let module = Atom::known("myapp");
    let pid_a = pid("node@host", 5, 0);
    let mut holders = BTreeSet::new();
    holders.insert(pid_a);
    let state = ModuleState {
        current: None,
        old: Some(ver("1.0.0")),
        holders_of_old: holders,
    };
    let original = snap_with(module.clone(), state);
    let (new_snap, outcome) = would_load(&original, &module, ver("1.0.0"));
    assert_eq!(outcome, LoadOutcome::LoadedIntoDeletedSlot);
    let s = new_snap.modules.get(&module).unwrap();
    assert_eq!(
        s.current,
        Some(ver("1.0.0")),
        "same-label reload populates the current slot"
    );
    assert_eq!(
        s.old,
        Some(ver("1.0.0")),
        "same-label reload preserves the old slot"
    );
    assert_eq!(
        s.holders_of_old, original.modules[&module].holders_of_old,
        "holders of old survive the same-label deleted-state reload"
    );
    new_snap
        .validate()
        .expect("equal labels in distinct slots validate");
}

// ---------------------------------------------------------------------------
// versions_present -- deleted state (current=None, old=Some)
// ---------------------------------------------------------------------------

#[test]
fn versions_present_in_deleted_state_returns_old() {
    // current=None, old=Some("1.0.0"): the module is in the deleted state.
    // versions_present must include the old version and nothing else for this
    // module. Reverts-to-break: if the old-slot branch in versions_present is
    // removed the returned set is empty.
    let module = Atom::known("myapp");
    let state = ModuleState {
        current: None,
        old: Some(ver("1.0.0")),
        holders_of_old: BTreeSet::new(),
    };
    let snap = snap_with(module.clone(), state);
    let vp = versions_present(&snap);
    assert!(
        vp.contains(&(module.clone(), ver("1.0.0"))),
        "old version must appear in versions_present for a deleted-state module"
    );
    assert_eq!(
        vp.len(),
        1,
        "only the old version present; no current to report"
    );
}

// ---------------------------------------------------------------------------
// would_atomic_load: deleted-state module passes the occupancy guard
// ---------------------------------------------------------------------------

#[test]
fn would_atomic_load_in_deleted_state_succeeds() {
    // current=None, old=Some("1.0.0"), load "2.0.0" atomically.
    // The deleted-state module does NOT abort atomic_load: curr.code_hdr is NULL
    // so finish_loading's not_purged guard (curr.code_hdr && old.code_hdr,
    // beam_bif_load.c:446) short-circuits to false. The load yields
    // LoadedIntoDeletedSlot; post-state: current=Some("2.0.0"),
    // old=Some("1.0.0"), holders carried forward.
    // Reverts-to-break: if would_atomic_load treats deleted-state the same as
    // full-slots (i.e. puts it in not_purged), outcome is NotPurged, not Loaded.
    let module = Atom::known("myapp");
    let state = ModuleState {
        current: None,
        old: Some(ver("1.0.0")),
        holders_of_old: BTreeSet::new(),
    };
    let original = snap_with(module.clone(), state);

    let (new_snap, outcome) = would_atomic_load(&original, &[(module.clone(), ver("2.0.0"))]);

    match outcome {
        AtomicLoadOutcome::Loaded { outcomes } => {
            assert_eq!(outcomes.len(), 1);
            assert_eq!(
                outcomes[0],
                (module.clone(), LoadOutcome::LoadedIntoDeletedSlot)
            );
        }
        other => panic!("expected Loaded, got {other:?}"),
    }
    let s = new_snap
        .modules
        .get(&module)
        .expect("module present after atomic load");
    assert_eq!(
        s.current,
        Some(ver("2.0.0")),
        "new version loaded into current slot"
    );
    assert_eq!(
        s.old,
        Some(ver("1.0.0")),
        "pre-existing old version preserved"
    );
    assert!(
        s.holders_of_old.is_empty(),
        "no holders were present; carried forward empty"
    );
    new_snap
        .validate()
        .expect("valid after atomic load from deleted state");
}

/// The same atomic deleted-state path preserves nonempty holder identity:
/// loading into the deleted slot never purges, so old-code holders survive
/// the batch untouched.
#[test]
fn would_atomic_load_in_deleted_state_preserves_nonempty_holders() {
    let module = Atom::known("myapp");
    let holder = pid("node@host", 9, 0);
    let mut holders = BTreeSet::new();
    holders.insert(holder);
    let state = ModuleState {
        current: None,
        old: Some(ver("1.0.0")),
        holders_of_old: holders.clone(),
    };
    let original = snap_with(module.clone(), state);

    let (new_snap, outcome) = would_atomic_load(&original, &[(module.clone(), ver("2.0.0"))]);

    match outcome {
        AtomicLoadOutcome::Loaded { outcomes } => {
            assert_eq!(
                outcomes,
                vec![(module.clone(), LoadOutcome::LoadedIntoDeletedSlot)]
            );
        }
        other => panic!("expected Loaded, got {other:?}"),
    }
    let s = new_snap
        .modules
        .get(&module)
        .expect("module present after atomic load");
    assert_eq!(
        s.holders_of_old, holders,
        "atomic deleted-state load must carry nonempty holders forward"
    );
    new_snap
        .validate()
        .expect("valid after atomic load from deleted state with holders");
}

#[test]
fn purge_and_auto_purge_remove_killed_pids_from_other_modules_holders() {
    let mod_a = Atom::known("mod_a");
    let mod_b = Atom::known("mod_b");
    let victim = pid("node@host", 77, 0);
    let survivor = pid("node@host", 88, 0);

    let mut a_holders = BTreeSet::new();
    a_holders.insert(victim.clone());
    let mut b_holders = BTreeSet::new();
    b_holders.insert(victim.clone());
    b_holders.insert(survivor.clone());

    let mut modules = BTreeMap::new();
    modules.insert(
        mod_a.clone(),
        state_current_old_with_holders("2.0.0", "1.0.0", a_holders),
    );
    modules.insert(
        mod_b.clone(),
        state_current_old_with_holders("2.0.0", "1.0.0", b_holders),
    );
    let snap = Snapshot { modules };

    // Brutal purge of mod_a kills `victim`, so mod_b must no longer list `victim`.
    let (after_purge, outcome) = would_purge(&snap, &mod_a);
    assert_eq!(
        outcome,
        PurgeOutcome::Purged {
            killed: BTreeSet::from([victim.clone()])
        }
    );
    assert_eq!(
        processes_holding_old(&after_purge, &mod_b),
        &BTreeSet::from([survivor.clone()])
    );

    // Auto-purge via would_load also kills `victim` and clears it from mod_b.
    let (after_load, load_outcome) = would_load(&snap, &mod_a, ver("3.0.0"));
    assert_eq!(
        load_outcome,
        LoadOutcome::LoadedWithAutoPurge {
            killed: BTreeSet::from([victim.clone()])
        }
    );
    assert_eq!(
        processes_holding_old(&after_load, &mod_b),
        &BTreeSet::from([survivor])
    );

    // When victim was the sole holder on mod_b, purging mod_a makes mod_b soft-purgeable and safe.
    let mut only_victim_modules = BTreeMap::new();
    only_victim_modules.insert(
        mod_a.clone(),
        state_current_old_with_holders("2.0.0", "1.0.0", BTreeSet::from([victim.clone()])),
    );
    only_victim_modules.insert(
        mod_b.clone(),
        state_current_old_with_holders("2.0.0", "1.0.0", BTreeSet::from([victim])),
    );
    let snap_shared = Snapshot {
        modules: only_victim_modules,
    };
    let (after_shared_purge, _) = would_purge(&snap_shared, &mod_a);
    assert!(is_safe_to_load(&after_shared_purge, &mod_b));
    let (_, soft_outcome) = would_soft_purge(&after_shared_purge, &mod_b);
    assert_eq!(soft_outcome, SoftPurgeOutcome::Purged);
}

#[test]
fn purging_old_only_module_removes_entry_and_subsequent_purge_reports_not_loaded() {
    let module = Atom::known("myapp");
    let deleted = snap_with(
        module.clone(),
        ModuleState {
            current: None,
            old: Some(ver("1.0.0")),
            holders_of_old: BTreeSet::new(),
        },
    );

    let (after_purge, purge_out) = would_purge(&deleted, &module);
    assert_eq!(
        purge_out,
        PurgeOutcome::Purged {
            killed: BTreeSet::new()
        }
    );
    assert!(!after_purge.modules.contains_key(&module));
    assert_eq!(
        would_purge(&after_purge, &module),
        (after_purge.clone(), PurgeOutcome::NotLoaded)
    );

    let (after_soft, soft_out) = would_soft_purge(&deleted, &module);
    assert_eq!(soft_out, SoftPurgeOutcome::Purged);
    assert!(!after_soft.modules.contains_key(&module));
    assert_eq!(
        would_soft_purge(&after_soft, &module),
        (after_soft.clone(), SoftPurgeOutcome::NotLoaded)
    );

    // A hand-constructed slotless entry also reports NotLoaded rather than NoOld.
    let slotless = snap_with(
        module.clone(),
        ModuleState {
            current: None,
            old: None,
            holders_of_old: BTreeSet::new(),
        },
    );
    assert_eq!(
        would_purge(&slotless, &module),
        (slotless.clone(), PurgeOutcome::NotLoaded)
    );
    assert_eq!(
        would_soft_purge(&slotless, &module),
        (slotless.clone(), SoftPurgeOutcome::NotLoaded)
    );
}

#[test]
fn atomic_load_rejects_occupied_slot_pair_even_when_repeating_current_label() {
    let a = Atom::known("mod_a");
    let b = Atom::known("mod_b");
    let original = snap_with(a.clone(), state_current_and_old("2.0.0", "1.0.0"));

    // Repeating current label "2.0.0" still hits finish_loading's `curr && old`
    // occupancy guard and must abort the whole batch as NotPurged.
    let (new_snap, outcome) = would_atomic_load(
        &original,
        &[(a.clone(), ver("2.0.0")), (b.clone(), ver("1.0.0"))],
    );
    assert_eq!(
        outcome,
        AtomicLoadOutcome::NotPurged {
            modules: BTreeSet::from([a])
        }
    );
    assert_eq!(new_snap, original);
}
