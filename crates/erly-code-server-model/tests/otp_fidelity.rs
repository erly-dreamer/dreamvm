//! OTP-fidelity property tests for `erly-code-server-model`.
//!
//! These tests encode documented OTP post-conditions for each `would_*`
//! operation as checkable invariants. Per-outcome *post-conditions* that
//! encode OTP behaviour directly catch bugs the snapshot-shape invariant
//! proptests in `proptest.rs` do not: those verify the snapshot *structure*
//! stays valid, not that each outcome matches what OTP actually does.
//!
//! Group C anchors the deleted-state load semantics: loading a different label
//! into a module in the deleted state (`current=None, old=Some(v_old)`)
//! succeeds and preserves the old slot, because `erlang:finish_loading/1`'s
//! `not_purged` guard is `curr.code_hdr && old.code_hdr` -- slot occupancy,
//! not refcount -- and `curr.code_hdr` is NULL in the deleted state.
//!
//! Reference sources cited inline:
//!   - `code_server.erl:323-329` -- module_loaded check before auto-purge.
//!   - `beam_bif_load.c:446` -- `erlang:finish_loading/1`'s `not_purged`
//!     guard: `curr.code_hdr && old.code_hdr` (slot occupancy).
//!   - `beam_bif_load.c:2468-2475` -- `beam_make_current_old`: old slot left
//!     untouched when `curr.code_hdr` is NULL.
//!   - `beam_load.c:307,315` -- `erts_finish_loading` writes `curr` only.
//!   - `do_finish_loading/2` in `code_server.erl` -- atomic_load per-module pass.

use std::collections::{BTreeMap, BTreeSet};

use erly_symbols::{Atom, Pid};
use proptest::prelude::*;

use erly_code_server_model::{
    AtomicLoadOutcome, DeleteOutcome, LoadOutcome, ModuleState, ModuleVersion, PurgeOutcome,
    Snapshot, SoftPurgeOutcome, would_atomic_load, would_delete, would_load, would_purge,
    would_soft_purge,
};

// ---------------------------------------------------------------------------
// Shared generators (mirrors proptest.rs; kept local to avoid a pub module)
// ---------------------------------------------------------------------------

fn arb_atom() -> impl Strategy<Value = Atom> {
    "[a-z]{1,8}".prop_map(|s| Atom::from_utf8(s.as_bytes()).expect("valid atom"))
}

fn arb_version() -> impl Strategy<Value = ModuleVersion> {
    (0u32..5u32).prop_map(|n| ModuleVersion(std::borrow::Cow::Owned(format!("{n}.0.0"))))
}

fn arb_pid() -> impl Strategy<Value = Pid> {
    (arb_atom(), 1u32..100u32, 0u32..10u32)
        .prop_map(|(node, id, serial)| Pid::new(node, id, serial, 1))
}

fn arb_holders() -> impl Strategy<Value = BTreeSet<Pid>> {
    proptest::collection::btree_set(arb_pid(), 0..4usize)
}

/// Strategy over valid single-module states:
///   `(current, old, holders_of_old)` satisfying `Snapshot::validate()`.
///
/// Filters out shapes that violate the two structural invariants:
///   - `current == old` is forbidden.
///   - `holders_of_old` non-empty requires `old` to be `Some`.
fn arb_pre_state()
-> impl Strategy<Value = (Option<ModuleVersion>, Option<ModuleVersion>, BTreeSet<Pid>)> {
    (
        proptest::option::of(arb_version()),
        proptest::option::of(arb_version()),
        arb_holders(),
    )
        .prop_filter("structural invariants", |(current, old, holders)| {
            // holders-without-old forbidden
            if !holders.is_empty() && old.is_none() {
                return false;
            }
            // current == old forbidden
            if let (Some(c), Some(o)) = (current, old)
                && c == o
            {
                return false;
            }
            true
        })
}

/// Build a one-module `Snapshot` from a pre-state triple. Caller is
/// responsible for ensuring the triple satisfies `validate()`.
fn snap_from_pre_state(
    module: &Atom,
    current: Option<ModuleVersion>,
    old: Option<ModuleVersion>,
    holders: BTreeSet<Pid>,
) -> Snapshot {
    let state = ModuleState {
        current,
        old,
        holders_of_old: holders,
    };
    let mut modules = BTreeMap::new();
    modules.insert(module.clone(), state);
    Snapshot { modules }
}

/// Fixed module atoms used across tests (small, predictable set).
fn fixed_modules() -> Vec<Atom> {
    ["foo", "bar", "baz"]
        .iter()
        .map(|s| Atom::from_utf8(s.as_bytes()).unwrap())
        .collect()
}

fn module_foo() -> Atom {
    Atom::from_utf8(b"foo").unwrap()
}

// ---------------------------------------------------------------------------
// Op enum + sequence generator (parallel to proptest.rs; local copy)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
enum Op {
    Load {
        module: Atom,
        version: ModuleVersion,
    },
    Purge {
        module: Atom,
    },
    SoftPurge {
        module: Atom,
    },
    Delete {
        module: Atom,
    },
}

impl Op {
    fn module(&self) -> &Atom {
        match self {
            Op::Load { module, .. }
            | Op::Purge { module }
            | Op::SoftPurge { module }
            | Op::Delete { module } => module,
        }
    }
}

fn arb_module_set() -> impl Strategy<Value = Vec<Atom>> {
    Just(fixed_modules())
}

fn arb_op(modules: Vec<Atom>) -> impl Strategy<Value = Op> {
    let module_strat = proptest::sample::select(modules);
    (module_strat, arb_version()).prop_flat_map(|(module, version)| {
        let m1 = module.clone();
        let m2 = module.clone();
        let m3 = module.clone();
        let m4 = module.clone();
        prop_oneof![
            Just(Op::Load {
                module: m1,
                version
            }),
            Just(Op::Purge { module: m2 }),
            Just(Op::SoftPurge { module: m3 }),
            Just(Op::Delete { module: m4 }),
        ]
    })
}

fn arb_op_sequence(modules: Vec<Atom>) -> impl Strategy<Value = Vec<Op>> {
    proptest::collection::vec(arb_op(modules), 1..20)
}

fn apply_op(snap: &Snapshot, op: &Op) -> Snapshot {
    match op {
        Op::Load { module, version } => would_load(snap, module, version.clone()).0,
        Op::Purge { module } => would_purge(snap, module).0,
        Op::SoftPurge { module } => would_soft_purge(snap, module).0,
        Op::Delete { module } => would_delete(snap, module).0,
    }
}

// ---------------------------------------------------------------------------
// Group A: per-outcome post-conditions
// ---------------------------------------------------------------------------

// --- A1: would_load post-conditions -----------------------------------------

// For every outcome of `would_load`, assert the documented OTP post-condition.
//
// Reference: `code_server.erl:323-329` (load dispatch), `:339-346` (load
// result handling); `beam_bif_load.c:446` (finish_loading's `not_purged`
// slot-occupancy guard).
proptest! {
    #[test]
    fn load_outcome_post_conditions(
        (current, old, holders) in arb_pre_state(),
        new_version in arb_version(),
    ) {
        let module = module_foo();
        let snap = snap_from_pre_state(&module, current.clone(), old.clone(), holders.clone());
        prop_assume!(snap.validate().is_ok());

        let (new_snap, outcome) = would_load(&snap, &module, new_version.clone());

        match &outcome {
            // A fresh load: slot was empty. Only current is set, no old, no holders.
            LoadOutcome::InitialLoad => {
                let s = new_snap.modules.get(&module).expect("module present after InitialLoad");
                prop_assert_eq!(&s.current, &Some(new_version.clone()),
                    "InitialLoad: current must equal new_version");
                prop_assert!(s.old.is_none(),
                    "InitialLoad: old must be None");
                prop_assert!(s.holders_of_old.is_empty(),
                    "InitialLoad: holders_of_old must be empty");
            }

            // The new version equals the existing current (or the deleted-state
            // same-label case). Snapshot must be unchanged.
            LoadOutcome::AlreadyCurrent => {
                prop_assert_eq!(new_snap, snap,
                    "AlreadyCurrent: snapshot must be unchanged");
            }

            // Current shifted to old; old slot was empty before.
            // `code_server.erl:339-346`.
            LoadOutcome::LoadedAfterShift => {
                let s = new_snap.modules.get(&module).expect("module present after LoadedAfterShift");
                prop_assert_eq!(&s.current, &Some(new_version.clone()),
                    "LoadedAfterShift: current must equal new_version");
                let prev_current = current.as_ref().expect("LoadedAfterShift requires a prior current");
                prop_assert_eq!(&s.old, &Some(prev_current.clone()),
                    "LoadedAfterShift: old must equal the previous current");
                prop_assert!(s.holders_of_old.is_empty(),
                    "LoadedAfterShift: the freshly-shifted old has no holders yet");
            }

            // Prior old was auto-purged; current shifted to old.
            // The killed set must equal the prior holders_of_old.
            // `code_server.erl:323-329`.
            LoadOutcome::LoadedWithAutoPurge { killed } => {
                let s = new_snap.modules.get(&module).expect("module present after LoadedWithAutoPurge");
                prop_assert_eq!(killed, &holders,
                    "LoadedWithAutoPurge: killed must equal prior holders_of_old");
                let prev_current = current.as_ref().expect("LoadedWithAutoPurge requires a prior current");
                prop_assert_eq!(&s.current, &Some(new_version.clone()),
                    "LoadedWithAutoPurge: current must equal new_version");
                prop_assert_eq!(&s.old, &Some(prev_current.clone()),
                    "LoadedWithAutoPurge: old must equal the previous current");
                prop_assert!(s.holders_of_old.is_empty(),
                    "LoadedWithAutoPurge: newly-shifted old has no holders yet");
            }

            // Deleted state, different label: new code loaded into the empty
            // current slot; the old slot is preserved untouched, holders
            // carried forward. finish_loading's not_purged guard is
            // `curr.code_hdr && old.code_hdr` (beam_bif_load.c:446); curr is
            // NULL in the deleted state so it short-circuits and the load
            // succeeds regardless of holders. beam_make_current_old
            // (beam_bif_load.c:2468-2475) leaves the old slot alone.
            LoadOutcome::LoadedIntoDeletedSlot => {
                prop_assert!(current.is_none(),
                    "LoadedIntoDeletedSlot: input must be in deleted state (current=None)");
                let prev_old = old.as_ref()
                    .expect("LoadedIntoDeletedSlot: input must be in deleted state (old=Some)");
                let s = new_snap.modules.get(&module)
                    .expect("module present after LoadedIntoDeletedSlot");
                prop_assert_eq!(&s.current, &Some(new_version.clone()),
                    "LoadedIntoDeletedSlot: current must equal new_version");
                prop_assert_eq!(&s.old, &Some(prev_old.clone()),
                    "LoadedIntoDeletedSlot: old must be preserved untouched");
                prop_assert_eq!(&s.holders_of_old, &holders,
                    "LoadedIntoDeletedSlot: holders_of_old carried forward (no purge)");
            }
        }
    }
}

// --- A2: would_purge post-conditions ----------------------------------------

// For every outcome of `would_purge`, assert the documented OTP post-condition.
//
// `code:purge/1` unconditionally removes old and kills any holders.
proptest! {
    #[test]
    fn purge_outcome_post_conditions(
        (current, old, holders) in arb_pre_state(),
    ) {
        let module = module_foo();
        let snap = snap_from_pre_state(&module, current.clone(), old.clone(), holders.clone());
        prop_assume!(snap.validate().is_ok());

        let (new_snap, outcome) = would_purge(&snap, &module);

        match &outcome {
            // Old removed; killed set equals prior holders_of_old.
            PurgeOutcome::Purged { killed } => {
                prop_assert!(old.is_some(),
                    "Purged: input must have had old=Some(_)");
                prop_assert_eq!(killed, &holders,
                    "Purged: killed must equal prior holders_of_old");
                let s = new_snap.modules.get(&module).expect("module present after Purged");
                prop_assert_eq!(&s.current, &current,
                    "Purged: current is preserved");
                prop_assert!(s.old.is_none(),
                    "Purged: old slot must be cleared");
                prop_assert!(s.holders_of_old.is_empty(),
                    "Purged: holders_of_old must be empty after purge");
            }

            // No old existed; snapshot unchanged.
            PurgeOutcome::NoOld => {
                prop_assert!(old.is_none(),
                    "NoOld: input must have had old=None");
                prop_assert_eq!(new_snap, snap,
                    "NoOld: snapshot must be unchanged");
            }

            // Module not in map; snapshot unchanged.
            PurgeOutcome::NotLoaded => {
                // In this proptest, the module is always inserted, so NotLoaded
                // can only arise when both current and old are None (zombie entry
                // is actually absent from a default snapshot and we insert it).
                // The structural filter allows (None, None, empty). Snap always
                // has the entry, but the operation sees current=None, old=None
                // and falls through to NoOld in that path -- so NotLoaded should
                // not arise here. Assert it doesn't.
                prop_assert!(
                    false,
                    "NotLoaded unexpected: module was inserted into snap; got {outcome:?}"
                );
            }
        }
    }
}

// --- A3: would_soft_purge post-conditions -----------------------------------

// For every outcome of `would_soft_purge`, assert the documented OTP
// post-condition.
//
// `code:soft_purge/1` removes old only when holders are empty.
proptest! {
    #[test]
    fn soft_purge_outcome_post_conditions(
        (current, old, holders) in arb_pre_state(),
    ) {
        let module = module_foo();
        let snap = snap_from_pre_state(&module, current.clone(), old.clone(), holders.clone());
        prop_assume!(snap.validate().is_ok());

        let (new_snap, outcome) = would_soft_purge(&snap, &module);

        match &outcome {
            // Old removed; no holders existed (soft purge refuses if holders present).
            SoftPurgeOutcome::Purged => {
                prop_assert!(old.is_some(),
                    "Purged: input must have had old=Some(_)");
                prop_assert!(holders.is_empty(),
                    "Purged: soft_purge only succeeds when holders are empty");
                let s = new_snap.modules.get(&module).expect("module present after Purged");
                prop_assert_eq!(&s.current, &current,
                    "Purged: current is preserved");
                prop_assert!(s.old.is_none(),
                    "Purged: old slot must be cleared");
                prop_assert!(s.holders_of_old.is_empty(),
                    "Purged: holders_of_old must be empty");
            }

            // Holders present; purge refused, snapshot unchanged.
            SoftPurgeOutcome::BlockedByHolders { holders: blocked } => {
                prop_assert!(old.is_some(),
                    "BlockedByHolders: input must have had old=Some(_)");
                prop_assert!(!holders.is_empty(),
                    "BlockedByHolders: must be triggered by non-empty holders");
                prop_assert_eq!(blocked, &holders,
                    "BlockedByHolders: reported holders must equal prior holders_of_old");
                prop_assert_eq!(new_snap, snap,
                    "BlockedByHolders: snapshot must be unchanged");
            }

            // No old existed; snapshot unchanged.
            SoftPurgeOutcome::NoOld => {
                prop_assert!(old.is_none(),
                    "NoOld: input must have had old=None");
                prop_assert_eq!(new_snap, snap,
                    "NoOld: snapshot must be unchanged");
            }

            // See note in purge_outcome_post_conditions: not expected here.
            SoftPurgeOutcome::NotLoaded => {
                prop_assert!(
                    false,
                    "NotLoaded unexpected: module was inserted into snap"
                );
            }
        }
    }
}

// --- A4: would_delete post-conditions ---------------------------------------

// For every outcome of `would_delete`, assert the documented OTP
// post-condition.
//
// `code:delete/1` moves current to old. Fails if old slot is occupied.
// Reference: `code_server.erl:339-346`.
proptest! {
    #[test]
    fn delete_outcome_post_conditions(
        (current, old, holders) in arb_pre_state(),
    ) {
        let module = module_foo();
        let snap = snap_from_pre_state(&module, current.clone(), old.clone(), holders.clone());
        prop_assume!(snap.validate().is_ok());

        let (new_snap, outcome) = would_delete(&snap, &module);

        match &outcome {
            // Current moved to old; old slot was empty.
            // Holders of the new old slot start at empty (it was current, unreferenced as old).
            DeleteOutcome::Deleted => {
                let prev_current = current.as_ref().expect("Deleted: input must have had current=Some(_)");
                prop_assert!(old.is_none(),
                    "Deleted: input must have had old=None");
                let s = new_snap.modules.get(&module).expect("module present after Deleted");
                prop_assert!(s.current.is_none(),
                    "Deleted: current must now be None");
                prop_assert_eq!(&s.old, &Some(prev_current.clone()),
                    "Deleted: old must equal the previous current");
                prop_assert!(s.holders_of_old.is_empty(),
                    "Deleted: holders_of_old must start empty (version was current, not old)");
            }

            // Old slot is occupied; delete refused, snapshot unchanged.
            DeleteOutcome::BlockedByExistingOld => {
                prop_assert!(current.is_some(),
                    "BlockedByExistingOld: input must have had current=Some(_)");
                prop_assert!(old.is_some(),
                    "BlockedByExistingOld: input must have had old=Some(_)");
                prop_assert_eq!(new_snap, snap,
                    "BlockedByExistingOld: snapshot must be unchanged");
            }

            // No current exists; nothing to delete.
            DeleteOutcome::NoCurrent => {
                prop_assert!(current.is_none(),
                    "NoCurrent: input must have had current=None");
                prop_assert_eq!(new_snap, snap,
                    "NoCurrent: snapshot must be unchanged");
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Group B: cross-operation invariants
// ---------------------------------------------------------------------------

// --- B1: delete + load(same label) = AlreadyCurrent -------------------------

// After a successful `would_delete`, reloading the module with the label that
// was previously `current` returns `LoadOutcome::AlreadyCurrent`.
//
// This encodes the model's label-as-identity simplification: the deleted-state
// same-label reload is a no-op because the version occupies the old slot.
// Consumers that need to distinguish same-label reloads must soft-purge first.
proptest! {
    #[test]
    fn delete_then_load_same_label_is_already_current(
        current_ver in arb_version(),
    ) {
        // Start with current=Some(v), old=None (delete precondition satisfied).
        let module = module_foo();
        let snap = snap_from_pre_state(
            &module,
            Some(current_ver.clone()),
            None,
            BTreeSet::new(),
        );
        prop_assume!(snap.validate().is_ok());

        let (after_delete, delete_outcome) = would_delete(&snap, &module);
        prop_assume!(matches!(delete_outcome, DeleteOutcome::Deleted));

        let (_after_load, load_outcome) = would_load(&after_delete, &module, current_ver.clone());

        prop_assert!(
            matches!(load_outcome, LoadOutcome::AlreadyCurrent),
            "Expected AlreadyCurrent after delete+reload of same label, got {load_outcome:?}"
        );
    }
}

// --- B2: purge is idempotent on its output ----------------------------------

// Running `would_purge` twice in a row: the second call always returns
// `PurgeOutcome::NoOld` (the old slot is already empty after the first purge).
proptest! {
    #[test]
    fn purge_is_idempotent(
        (current, old, holders) in arb_pre_state(),
    ) {
        let module = module_foo();
        let snap = snap_from_pre_state(&module, current.clone(), old.clone(), holders.clone());
        prop_assume!(snap.validate().is_ok());

        let (snap_after_first, _) = would_purge(&snap, &module);
        let (snap_after_second, second_outcome) = would_purge(&snap_after_first, &module);

        // The second purge must be a no-op on the old slot.
        prop_assert!(
            matches!(second_outcome, PurgeOutcome::NoOld | PurgeOutcome::NotLoaded),
            "Second purge must return NoOld (or NotLoaded for absent module), got {second_outcome:?}"
        );

        // And applying a third purge must be idempotent too (snapshot stable).
        let (_, third_outcome) = would_purge(&snap_after_second, &module);
        prop_assert!(
            matches!(third_outcome, PurgeOutcome::NoOld | PurgeOutcome::NotLoaded),
            "Third purge must also return NoOld, got {third_outcome:?}"
        );
    }
}

// --- B3: atomic_load all-or-nothing -----------------------------------------

// Two sub-properties of `would_atomic_load`:
//
// 1. On `NotPurged`: the returned snapshot equals the input snapshot exactly
//    (no partial application). Reference: `code_server.erl::finish_loading/3`.
//
// 2. On `Loaded`: no sub-outcome is `LoadedWithAutoPurge` -- atomic_load
//    never auto-purges; if it would it rejects the whole batch instead.
//    Reference: `code_server.erl::do_finish_loading/2`.
proptest! {
    #[test]
    fn atomic_load_all_or_nothing(
        // Generate 1-4 (module, version) pairs from the fixed module set.
        module_versions in proptest::collection::vec(
            (proptest::sample::select(fixed_modules()), arb_version()),
            1..4usize,
        ),
    ) {
        let ops: Vec<(Atom, ModuleVersion)> = module_versions;
        let snap = Snapshot::default();
        let (new_snap, outcome) = would_atomic_load(&snap, &ops);

        match &outcome {
            AtomicLoadOutcome::Duplicated { .. } => {
                prop_assert_eq!(new_snap, snap,
                    "Duplicated: snapshot must be identical to input (no partial application)");
            }
            AtomicLoadOutcome::NotPurged { .. } => {
                prop_assert_eq!(new_snap, snap,
                    "NotPurged: snapshot must be identical to input (no partial application)");
            }
            AtomicLoadOutcome::Loaded { outcomes } => {
                for (module, sub) in outcomes {
                    prop_assert!(
                        !matches!(sub, LoadOutcome::LoadedWithAutoPurge { .. }),
                        "Loaded: sub-outcome for {module:?} must not be LoadedWithAutoPurge \
                         (atomic_load never auto-purges)"
                    );
                }
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Group C: deleted-state load preserves old (real OTP fidelity)
// ---------------------------------------------------------------------------

// The property anchoring the deleted-state load fix.
//
// Loading a *different* label into a module in the deleted state
// (`current=None, old=Some(v_old)`) SUCCEEDS and PRODUCES the state
// `current=Some(new), old=Some(v_old)` with `holders_of_old` carried forward
// -- exactly the shape an earlier model wrongly treated as "forbidden".
//
// OTP fidelity: `erlang:finish_loading/1`'s `not_purged` guard is
// `curr.code_hdr && old.code_hdr` (`beam_bif_load.c:446`). In the deleted
// state `curr.code_hdr` is NULL, so the guard short-circuits to false and the
// load succeeds regardless of holders. `beam_make_current_old`
// (`beam_bif_load.c:2468-2475`) skips the make-current-old block when
// `curr.code_hdr` is NULL and returns NIL, leaving the OLD slot untouched.
//
// Method: run an arbitrary op sequence starting from an arbitrary pre-seeded
// snapshot (not just `Snapshot::default()`) so deleted-state-with-holders
// input shapes arise. At each step where the previous state for the operated-on
// module was `current=None, old=Some(_), holders=non-empty` and the op is a
// Load with a label differing from the old slot, assert the post-condition:
// both slots full, the old label and its holders preserved exactly.
proptest! {
    #[test]
    fn load_from_deleted_state_with_holders_preserves_old(
        pre_state in arb_pre_state(),
        ops in arb_module_set().prop_flat_map(arb_op_sequence),
    ) {
        let (current, old, holders): (Option<ModuleVersion>, Option<ModuleVersion>, BTreeSet<Pid>)
            = pre_state;
        // Seed the snapshot with the generated pre-state for `foo`, so that
        // deleted-state-with-holders input shapes arise during the sequence.
        let module_foo = module_foo();
        let initial_snap = snap_from_pre_state(
            &module_foo,
            current.clone(),
            old.clone(),
            holders.clone(),
        );
        prop_assume!(initial_snap.validate().is_ok());

        let mut snap = initial_snap;

        for op in &ops {
            let prev_state = snap.modules.get(op.module()).cloned();
            let new_snap = apply_op(&snap, op);

            // The interesting case: module was in deleted state with holders,
            // and the op is a Load with a label that differs from the old slot.
            // Assert the real OTP post-state: new code occupies current, the old
            // version and its holders are preserved untouched (no purge).
            if let (Some(prev), Op::Load { version, .. }) = (&prev_state, op)
                && prev.current.is_none()
                && let Some(prev_old) = &prev.old
                && !prev.holders_of_old.is_empty()
                && version != prev_old
            {
                let new_state = new_snap.modules.get(op.module())
                    .expect("module present after deleted-state load");
                prop_assert_eq!(&new_state.current, &Some(version.clone()),
                    "deleted-state load: new code occupies the current slot.\n\
                     prev={:?}\nop={:?}\nnew={:?}", prev, op, new_state);
                prop_assert_eq!(&new_state.old, &Some(prev_old.clone()),
                    "deleted-state load: the old version is preserved untouched.\n\
                     prev={:?}\nop={:?}\nnew={:?}", prev, op, new_state);
                prop_assert_eq!(&new_state.holders_of_old, &prev.holders_of_old,
                    "deleted-state load: holders of old are carried forward (no purge).\n\
                     prev={:?}\nop={:?}\nnew={:?}", prev, op, new_state);
            }

            snap = new_snap;
        }
    }
}

// ---------------------------------------------------------------------------
// Group D: validate() holds after every operation on pre-seeded snapshots
// ---------------------------------------------------------------------------

// Extends the `invariants_hold_after_any_sequence` property in `proptest.rs`
// by seeding the initial snapshot with an arbitrary pre-state rather than
// starting from `Snapshot::default()`. This exercises deleted-state-with-holders
// shapes that can only arise via the operation chain in the default-seeded test.
proptest! {
    #[test]
    fn validate_holds_after_sequence_on_pre_seeded_snapshot(
        pre_state in arb_pre_state(),
        ops in arb_module_set().prop_flat_map(arb_op_sequence),
    ) {
        let (current, old, holders): (Option<ModuleVersion>, Option<ModuleVersion>, BTreeSet<Pid>)
            = pre_state;
        let module_foo = module_foo();
        let initial = snap_from_pre_state(
            &module_foo,
            current,
            old,
            holders,
        );
        prop_assume!(initial.validate().is_ok());

        let mut snap = initial;
        for op in &ops {
            snap = apply_op(&snap, op);

            prop_assert!(
                snap.validate().is_ok(),
                "validate() failed after op {op:?}: {:?}",
                snap.validate().unwrap_err()
            );

            // Also verify the holders-without-old invariant explicitly.
            for state in snap.modules.values() {
                if !state.holders_of_old.is_empty() {
                    prop_assert!(
                        state.old.is_some(),
                        "holders_of_old non-empty but old is None after op {op:?}"
                    );
                }
            }
        }
    }
}
