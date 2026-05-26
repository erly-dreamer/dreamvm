//! Unit tests covering every documented state-transition outcome.
//!
//! Each test constructs a minimal snapshot, applies one operation, and
//! asserts both the returned outcome and the resulting snapshot state.
//! Hand-built snapshots that would be invalid are tested separately
//! under the `validate` section.

use std::collections::{BTreeMap, BTreeSet};

use erly_symbols::{Atom, Pid};

use erly_code_server_model::{
    AtomicLoadOutcome, CodeServerModelError, DeleteOutcome, LoadOutcome, ModuleState,
    ModuleVersion, PurgeOutcome, Snapshot, SoftPurgeOutcome, is_holding_old, is_safe_to_load,
    processes_holding_old, versions_present, would_atomic_load, would_delete, would_load,
    would_purge, would_soft_purge,
};

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

fn atom(s: &str) -> Atom {
    Atom::from_utf8(s.as_bytes()).expect("valid atom")
}

fn ver(s: &str) -> ModuleVersion {
    ModuleVersion(std::borrow::Cow::Owned(s.to_owned()))
}

fn pid(node: &str, id: u32, serial: u32) -> Pid {
    Pid::new(atom(node), id, serial, 1)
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
    let module = atom("myapp");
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
    let module = atom("myapp");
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
    let module = atom("myapp");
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
    let module = atom("myapp");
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
    let module = atom("myapp");
    let original = snap_with(module.clone(), state_current_only("1.0.0"));
    let (new_snap, outcome) = would_load(&original, &module, ver("1.0.0"));
    assert_eq!(outcome, LoadOutcome::AlreadyCurrent);
    assert_eq!(new_snap, original);
}

// ---------------------------------------------------------------------------
// would_load -- deleted-state transitions (B1)
// ---------------------------------------------------------------------------

#[test]
fn load_deleted_state_same_label_is_already_current() {
    // current=None, old=Some("1.0.0"), load "1.0.0".
    // Model simplification: same label in old slot treated as AlreadyCurrent.
    let module = atom("myapp");
    let state = ModuleState {
        current: None,
        old: Some(ver("1.0.0")),
        holders_of_old: BTreeSet::new(),
    };
    let original = snap_with(module.clone(), state);
    let (new_snap, outcome) = would_load(&original, &module, ver("1.0.0"));
    assert_eq!(outcome, LoadOutcome::AlreadyCurrent);
    assert_eq!(new_snap, original);
}

#[test]
fn would_load_in_deleted_state_with_holders_returns_not_purged() {
    // current=None, old=Some("1.0.0"), holders={pid_a}, load "2.0.0".
    //
    // OTP: erlang:finish_loading/1 returns {not_purged, [Mod]} because the
    // BEAM-level refcount on old code is non-zero (code_server.erl:1348-1356).
    // holders_of_old is the model's proxy for that refcount.
    // Expected: NotPurged { holders: {pid_a} }, snapshot unchanged.
    let module = atom("myapp");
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
    assert_eq!(
        outcome,
        LoadOutcome::NotPurged {
            holders: holders.clone()
        }
    );
    assert_eq!(
        new_snap, original,
        "snapshot must be unchanged on not_purged"
    );
}

#[test]
fn would_load_in_deleted_state_without_holders_returns_initial_load() {
    // current=None, old=Some("1.0.0"), holders={}, load "2.0.0".
    //
    // OTP: with no holders, the BEAM has cleaned up old code and
    // erlang:finish_loading/1 proceeds as a fresh load (code_server.erl:1348-1356).
    // Expected: InitialLoad, new snapshot: current=Some("2.0.0"), old=None,
    // holders empty.
    let module = atom("myapp");
    let state = ModuleState {
        current: None,
        old: Some(ver("1.0.0")),
        holders_of_old: BTreeSet::new(),
    };
    let snap = snap_with(module.clone(), state);
    let (new_snap, outcome) = would_load(&snap, &module, ver("2.0.0"));
    assert_eq!(outcome, LoadOutcome::InitialLoad);
    let s = new_snap.modules.get(&module).unwrap();
    assert_eq!(s.current, Some(ver("2.0.0")));
    assert!(
        s.old.is_none(),
        "old must be cleared after fresh load from deleted state"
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
    let module = atom("myapp");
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
    assert!(state.holders_of_old.is_empty());
    new_snap.validate().expect("valid after purge");
}

#[test]
fn purge_with_old_no_holders() {
    let module = atom("myapp");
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
    new_snap.validate().expect("valid after purge no holders");
}

#[test]
fn purge_no_old() {
    let module = atom("myapp");
    let original = snap_with(module.clone(), state_current_only("1.0.0"));
    let (new_snap, outcome) = would_purge(&original, &module);
    assert_eq!(outcome, PurgeOutcome::NoOld);
    assert_eq!(new_snap, original);
}

#[test]
fn purge_not_loaded() {
    let module = atom("myapp");
    let other = atom("other");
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
    let module = atom("myapp");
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
    let module = atom("myapp");
    let snap = snap_with(module.clone(), state_current_and_old("2.0.0", "1.0.0"));
    let (new_snap, outcome) = would_soft_purge(&snap, &module);
    assert_eq!(outcome, SoftPurgeOutcome::Purged);
    let state = new_snap.modules.get(&module).unwrap();
    assert!(state.old.is_none());
    assert!(state.holders_of_old.is_empty());
    new_snap.validate().expect("valid after soft purge");
}

#[test]
fn soft_purge_no_old() {
    let module = atom("myapp");
    let original = snap_with(module.clone(), state_current_only("1.0.0"));
    let (new_snap, outcome) = would_soft_purge(&original, &module);
    assert_eq!(outcome, SoftPurgeOutcome::NoOld);
    assert_eq!(new_snap, original);
}

#[test]
fn soft_purge_not_loaded() {
    let module = atom("myapp");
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
    let module = atom("myapp");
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
    let module = atom("myapp");
    let original = snap_with(module.clone(), state_current_and_old("2.0.0", "1.0.0"));
    let (new_snap, outcome) = would_delete(&original, &module);
    assert_eq!(outcome, DeleteOutcome::BlockedByExistingOld);
    assert_eq!(new_snap, original);
}

#[test]
fn delete_no_current_module_absent() {
    let module = atom("myapp");
    let original = empty_snap();
    let (new_snap, outcome) = would_delete(&original, &module);
    assert_eq!(outcome, DeleteOutcome::NoCurrent);
    assert_eq!(new_snap, original);
}

#[test]
fn delete_no_current_current_is_none() {
    let module = atom("myapp");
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
    let module = atom("myapp");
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
fn validate_current_equals_old() {
    let module = atom("myapp");
    let state = ModuleState {
        current: Some(ver("1.0.0")),
        old: Some(ver("1.0.0")),
        holders_of_old: BTreeSet::new(),
    };
    let snap = snap_with(module.clone(), state);
    let err = snap.validate().unwrap_err();
    assert!(
        matches!(&err, CodeServerModelError::CurrentEqualsOld { module: m, version: v }
            if m == &module && v == &ver("1.0.0")),
        "unexpected error: {err:?}"
    );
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
    assert!(is_safe_to_load(&snap, &atom("myapp")));
}

#[test]
fn is_safe_to_load_current_only() {
    let module = atom("myapp");
    let snap = snap_with(module.clone(), state_current_only("1.0.0"));
    assert!(is_safe_to_load(&snap, &module));
}

#[test]
fn is_safe_to_load_old_no_holders() {
    let module = atom("myapp");
    let snap = snap_with(module.clone(), state_current_and_old("2.0.0", "1.0.0"));
    assert!(is_safe_to_load(&snap, &module));
}

#[test]
fn is_safe_to_load_old_with_holders() {
    let module = atom("myapp");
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
    assert!(processes_holding_old(&snap, &atom("myapp")).is_empty());
}

#[test]
fn processes_holding_old_with_holders() {
    let module = atom("myapp");
    let holder = pid("node@host", 11, 0);
    let mut holders = BTreeSet::new();
    holders.insert(holder.clone());
    let snap = snap_with(
        module.clone(),
        state_current_old_with_holders("2.0.0", "1.0.0", holders.clone()),
    );
    assert_eq!(processes_holding_old(&snap, &module), holders);
}

#[test]
fn versions_present_empty() {
    assert!(versions_present(&empty_snap()).is_empty());
}

#[test]
fn versions_present_current_and_old() {
    let module = atom("myapp");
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
    assert!(!is_holding_old(&snap, &p, &atom("myapp")));
}

#[test]
fn is_holding_old_true() {
    let module = atom("myapp");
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
    let module = atom("myapp");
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
    let module = atom("myapp");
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
    let state = snap2.modules.get(&module).unwrap();
    assert!(state.current.is_none());
    assert!(state.old.is_none());
}

// ---------------------------------------------------------------------------
// AlreadyCurrent preserves snapshot identity
// ---------------------------------------------------------------------------

#[test]
fn already_current_snapshot_unchanged_with_old_present() {
    let module = atom("myapp");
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
    // -- the answer is no. The load would instead fail with NotPurged (no
    // processes are killed), but that is a distinct concern from safety.
    let module = atom("myapp");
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
        "deleted state with holders: no auto-purge, so is_safe_to_load is true \
         (load would fail with NotPurged, not kill processes)"
    );
}

// ---------------------------------------------------------------------------
// would_load -- zombie entry (current=None, old=None)
// ---------------------------------------------------------------------------

#[test]
fn load_zombie_entry_treated_as_initial_load() {
    // Zombie state: current=None, old=None. Arises after delete+purge leaves
    // the map entry behind. would_load must treat this as InitialLoad and
    // produce a valid snapshot with current=Some(new_version), old=None.
    let module = atom("myapp");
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
    let a = atom("mod_a");
    let b = atom("mod_b");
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
    assert_eq!(new_snap.modules[&a].current, Some(ver("1.0.0")));
    assert_eq!(new_snap.modules[&b].current, Some(ver("1.0.0")));
    new_snap.validate().expect("valid after atomic load");
}

#[test]
fn atomic_load_aborts_when_a_module_has_old_code() {
    // mod_b already has both slots full; loading a new version would need a
    // purge, which atomic_load refuses. The whole batch (including the
    // otherwise-loadable mod_a) is rejected and the snapshot is unchanged.
    let a = atom("mod_a");
    let b = atom("mod_b");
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
    let a = atom("mod_a");
    let b = atom("mod_b");
    let mut modules = BTreeMap::new();
    modules.insert(a.clone(), state_current_and_old("2.0.0", "1.0.0"));
    modules.insert(b.clone(), state_current_and_old("2.0.0", "1.0.0"));
    let original = Snapshot { modules };

    let (_snap, outcome) = would_atomic_load(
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
}

#[test]
fn atomic_load_shift_into_empty_old_slot_succeeds() {
    // current-only module: loading a new version shifts current->old (the old
    // slot was empty), no purge needed, so atomic load succeeds.
    let a = atom("mod_a");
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
}

#[test]
fn atomic_load_already_current_is_not_a_failure() {
    // Loading the version already current is a no-op, not a not_purged abort.
    let a = atom("mod_a");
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
