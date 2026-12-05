use std::collections::{BTreeMap, BTreeSet};

use erly_symbols::{Atom, Pid};
use proptest::prelude::*;

use erly_inspect::code_server_model::{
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
/// Filters out shapes that violate the structural invariant:
///   - `holders_of_old` non-empty requires `old` to be `Some`.
///
/// Equal labels in distinct `current` and `old` slots are valid (a same-label
/// reload into a deleted module leaves both slots carrying one label), so
/// they are generated too.
fn arb_pre_state()
-> impl Strategy<Value = (Option<ModuleVersion>, Option<ModuleVersion>, BTreeSet<Pid>)> {
    (
        proptest::option::of(arb_version()),
        proptest::option::of(arb_version()),
        arb_holders(),
    )
        .prop_filter("structural invariants", |(_, old, holders)| {
            // holders-without-old forbidden
            holders.is_empty() || old.is_some()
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
        let m2 = module.clone();
        let m3 = module.clone();
        let m4 = module.clone();
        prop_oneof![
            Just(Op::Load { module, version }),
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
        prop_assert!(
            snap.validate().is_ok(),
            "generated pre-state must satisfy validate(), got {:?}",
            snap.validate()
        );

        let (new_snap, outcome) = would_load(&snap, &module, new_version.clone());

        match (&current, &old) {
            // Slotless entry: must take InitialLoad.
            (None, None) => {
                prop_assert_eq!(
                    outcome,
                    LoadOutcome::InitialLoad,
                    "slotless pre-state must yield InitialLoad"
                );
                let s = new_snap.modules.get(&module).expect("module present after InitialLoad");
                prop_assert_eq!(&s.current, &Some(new_version.clone()),
                    "InitialLoad: current must equal new_version");
                prop_assert!(s.old.is_none(),
                    "InitialLoad: old must be None");
                prop_assert!(s.holders_of_old.is_empty(),
                    "InitialLoad: holders_of_old must be empty");
            }

            // Deleted state with any label (including one equal to the old
            // slot's): LoadedIntoDeletedSlot, old slot and holders preserved.
            (None, Some(prev_old)) => {
                prop_assert_eq!(
                    outcome,
                    LoadOutcome::LoadedIntoDeletedSlot,
                    "deleted-state load must yield LoadedIntoDeletedSlot"
                );
                let s = new_snap.modules.get(&module)
                    .expect("module present after LoadedIntoDeletedSlot");
                prop_assert_eq!(&s.current, &Some(new_version.clone()),
                    "LoadedIntoDeletedSlot: current must equal new_version");
                prop_assert_eq!(&s.old, &Some(prev_old.clone()),
                    "LoadedIntoDeletedSlot: old must be preserved untouched");
                prop_assert_eq!(&s.holders_of_old, &holders,
                    "LoadedIntoDeletedSlot: holders_of_old carried forward (no purge)");
            }

            // Current matches incoming label: no-op AlreadyCurrent.
            (Some(prev_current), _) if prev_current == &new_version => {
                prop_assert_eq!(
                    outcome,
                    LoadOutcome::AlreadyCurrent,
                    "same-current reload must yield AlreadyCurrent"
                );
                prop_assert_eq!(new_snap, snap,
                    "AlreadyCurrent: snapshot must be unchanged");
            }

            // Current only, different label: current shifts to old.
            (Some(prev_current), None) => {
                prop_assert_eq!(
                    outcome,
                    LoadOutcome::LoadedAfterShift,
                    "current-only different-label load must yield LoadedAfterShift"
                );
                let s = new_snap.modules.get(&module).expect("module present after LoadedAfterShift");
                prop_assert_eq!(&s.current, &Some(new_version.clone()),
                    "LoadedAfterShift: current must equal new_version");
                prop_assert_eq!(&s.old, &Some(prev_current.clone()),
                    "LoadedAfterShift: old must equal the previous current");
                prop_assert!(s.holders_of_old.is_empty(),
                    "LoadedAfterShift: snapshot does not track current holders, so holders_of_old starts empty");
            }

            // Both slots occupied, different label: auto-purge old and shift current to old.
            (Some(prev_current), Some(_)) => {
                prop_assert_eq!(
                    outcome,
                    LoadOutcome::LoadedWithAutoPurge { killed: holders.clone() },
                    "both-slots-occupied different-label load must yield LoadedWithAutoPurge with prior holders"
                );
                let s = new_snap.modules.get(&module).expect("module present after LoadedWithAutoPurge");
                prop_assert_eq!(&s.current, &Some(new_version.clone()),
                    "LoadedWithAutoPurge: current must equal new_version");
                prop_assert_eq!(&s.old, &Some(prev_current.clone()),
                    "LoadedWithAutoPurge: old must equal the previous current");
                prop_assert!(s.holders_of_old.is_empty(),
                    "LoadedWithAutoPurge: snapshot does not track current holders, so holders_of_old starts empty");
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
        prop_assert!(
            snap.validate().is_ok(),
            "generated pre-state must satisfy validate(), got {:?}",
            snap.validate()
        );

        let (new_snap, outcome) = would_purge(&snap, &module);

        match (&current, &old) {
            (_, Some(_)) => {
                prop_assert_eq!(
                    outcome,
                    PurgeOutcome::Purged { killed: holders },
                    "Purged: killed must equal prior holders_of_old"
                );
                if current.is_some() {
                    let s = new_snap.modules.get(&module).expect("module present when current exists");
                    prop_assert_eq!(&s.current, &current, "Purged: current is preserved");
                    prop_assert!(s.old.is_none(), "Purged: old slot must be cleared");
                    prop_assert!(s.holders_of_old.is_empty(), "Purged: holders_of_old must be empty");
                } else {
                    prop_assert!(
                        !new_snap.modules.contains_key(&module),
                        "Purged: old-only module must be removed from map"
                    );
                }
            }
            (Some(_), None) => {
                prop_assert_eq!(outcome, PurgeOutcome::NoOld);
                prop_assert_eq!(new_snap, snap, "NoOld: snapshot must be unchanged");
            }
            (None, None) => {
                prop_assert_eq!(outcome, PurgeOutcome::NotLoaded);
                prop_assert_eq!(new_snap, snap, "NotLoaded: snapshot must be unchanged");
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
        prop_assert!(
            snap.validate().is_ok(),
            "generated pre-state must satisfy validate(), got {:?}",
            snap.validate()
        );

        let (new_snap, outcome) = would_soft_purge(&snap, &module);

        match (&current, &old) {
            (_, Some(_)) if !holders.is_empty() => {
                prop_assert_eq!(
                    outcome,
                    SoftPurgeOutcome::BlockedByHolders { holders },
                    "BlockedByHolders: reported holders must equal prior holders_of_old"
                );
                prop_assert_eq!(new_snap, snap, "BlockedByHolders: snapshot must be unchanged");
            }
            (_, Some(_)) => {
                prop_assert_eq!(outcome, SoftPurgeOutcome::Purged);
                if current.is_some() {
                    let s = new_snap.modules.get(&module).expect("module present when current exists");
                    prop_assert_eq!(&s.current, &current, "Purged: current is preserved");
                    prop_assert!(s.old.is_none(), "Purged: old slot must be cleared");
                    prop_assert!(s.holders_of_old.is_empty(), "Purged: holders_of_old must be empty");
                } else {
                    prop_assert!(
                        !new_snap.modules.contains_key(&module),
                        "Purged: old-only module must be removed from map"
                    );
                }
            }
            (Some(_), None) => {
                prop_assert_eq!(outcome, SoftPurgeOutcome::NoOld);
                prop_assert_eq!(new_snap, snap, "NoOld: snapshot must be unchanged");
            }
            (None, None) => {
                prop_assert_eq!(outcome, SoftPurgeOutcome::NotLoaded);
                prop_assert_eq!(new_snap, snap, "NotLoaded: snapshot must be unchanged");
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
        prop_assert!(
            snap.validate().is_ok(),
            "generated pre-state must satisfy validate(), got {:?}",
            snap.validate()
        );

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
                    "Deleted: snapshot does not track current holders, so holders_of_old starts empty");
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

// --- B1: delete + load(same label) = LoadedIntoDeletedSlot -------------------

// After a successful `would_delete`, reloading the module with the label that
// was previously `current` loads into the vacant current slot and leaves the
// old slot (and its holders) untouched, so both slots carry the same label.
//
// OTP fidelity (pinned 29.1.2): `finish_loading`'s `not_purged` guard is
// `curr.code_hdr && old.code_hdr`; `curr.code_hdr` is NULL in the deleted
// state, so the reload succeeds regardless of the label and never purges.
proptest! {
    #[test]
    fn delete_then_load_same_label_loads_into_deleted_slot(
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
        prop_assert!(snap.validate().is_ok());

        let (after_delete, delete_outcome) = would_delete(&snap, &module);
        prop_assert_eq!(
            delete_outcome,
            DeleteOutcome::Deleted,
            "current-only snapshot must delete into old"
        );

        let (after_load, load_outcome) = would_load(&after_delete, &module, current_ver.clone());

        prop_assert_eq!(
            load_outcome,
            LoadOutcome::LoadedIntoDeletedSlot,
            "same-label reload after delete must load into the deleted slot"
        );
        let s = after_load
            .modules
            .get(&module)
            .expect("module present after deleted-slot load");
        prop_assert_eq!(
            &s.current,
            &Some(current_ver.clone()),
            "same-label reload must populate the current slot"
        );
        prop_assert_eq!(
            &s.old,
            &Some(current_ver),
            "same-label reload must preserve the old slot (same label in both)"
        );
        prop_assert!(
            s.holders_of_old.is_empty(),
            "same-label reload must carry the old holders forward"
        );
        after_load
            .validate()
            .expect("equal labels in distinct slots validate");
    }
}

// --- B2: purge is idempotent on its output ----------------------------------

// Running `would_purge` twice in a row: the second and third calls are no-ops
// (`NoOld` when `current` remains, `NotLoaded` when neither slot remains) and
// leave the snapshot unchanged.
proptest! {
    #[test]
    fn purge_is_idempotent(
        (current, old, holders) in arb_pre_state(),
    ) {
        let module = module_foo();
        let snap = snap_from_pre_state(&module, current.clone(), old.clone(), holders.clone());
        prop_assert!(
            snap.validate().is_ok(),
            "generated pre-state must satisfy validate(), got {:?}",
            snap.validate()
        );

        let expected_noop = if current.is_some() {
            PurgeOutcome::NoOld
        } else {
            PurgeOutcome::NotLoaded
        };

        let (snap_after_first, _) = would_purge(&snap, &module);
        let (snap_after_second, second_outcome) = would_purge(&snap_after_first, &module);

        prop_assert_eq!(
            second_outcome,
            expected_noop.clone(),
            "Second purge must be a no-op matching whether current remains"
        );
        prop_assert_eq!(
            &snap_after_second,
            &snap_after_first,
            "Second purge must leave the snapshot unchanged"
        );

        let (snap_after_third, third_outcome) = would_purge(&snap_after_second, &module);
        prop_assert_eq!(
            third_outcome,
            expected_noop,
            "Third purge must also be a no-op"
        );
        prop_assert_eq!(
            &snap_after_third,
            &snap_after_second,
            "Third purge must leave the snapshot unchanged"
        );
    }
}

// --- B3: atomic_load all-or-nothing -----------------------------------------

// Two sub-properties of `would_atomic_load`:
//
// 1. On `Duplicated` or `NotPurged`: the returned snapshot equals the input
//    snapshot exactly (no partial application).
//    Reference: `code_server.erl::finish_loading/3`.
//
// 2. On `Loaded`: no sub-outcome is `LoadedWithAutoPurge` -- atomic_load
//    never auto-purges; if both slots are occupied it rejects the whole batch
//    instead. Reference: `code_server.erl::do_finish_loading/2`.
proptest! {
    #[test]
    fn atomic_load_all_or_nothing(
        // Seed each fixed module with an optional pre-state so both-slots-occupied
        // states arise and exercise the `NotPurged` rollback arm.
        seed_foo in proptest::option::of(arb_pre_state()),
        seed_bar in proptest::option::of(arb_pre_state()),
        seed_baz in proptest::option::of(arb_pre_state()),
        // Generate 1-3 (module, version) pairs from the fixed module set.
        module_versions in proptest::collection::vec(
            (proptest::sample::select(fixed_modules()), arb_version()),
            1..4usize,
        ),
    ) {
        let mut modules = BTreeMap::new();
        for (name, seed) in fixed_modules().into_iter().zip([seed_foo, seed_bar, seed_baz]) {
            if let Some((current, old, holders)) = seed {
                modules.insert(
                    name,
                    ModuleState {
                        current,
                        old,
                        holders_of_old: holders,
                    },
                );
            }
        }
        let snap = Snapshot { modules };
        prop_assert!(
            snap.validate().is_ok(),
            "generated pre-state must satisfy validate(), got {:?}",
            snap.validate()
        );

        let ops: Vec<(Atom, ModuleVersion)> = module_versions;
        let mut seen = BTreeSet::new();
        let mut expected_dups = BTreeSet::new();
        for (module, _) in &ops {
            if !seen.insert(module.clone()) {
                expected_dups.insert(module.clone());
            }
        }
        let expected_not_purged: BTreeSet<Atom> = ops
            .iter()
            .filter_map(|(module, _)| {
                let s = snap.modules.get(module)?;
                (s.current.is_some() && s.old.is_some()).then(|| module.clone())
            })
            .collect();

        let (new_snap, outcome) = would_atomic_load(&snap, &ops);

        if !expected_dups.is_empty() {
            prop_assert_eq!(
                outcome,
                AtomicLoadOutcome::Duplicated {
                    modules: expected_dups
                }
            );
            prop_assert_eq!(
                new_snap,
                snap,
                "Duplicated: snapshot must be identical to input (no partial application)"
            );
        } else if !expected_not_purged.is_empty() {
            prop_assert_eq!(
                outcome,
                AtomicLoadOutcome::NotPurged {
                    modules: expected_not_purged
                }
            );
            prop_assert_eq!(
                new_snap,
                snap,
                "NotPurged: snapshot must be identical to input (no partial application)"
            );
        } else {
            let AtomicLoadOutcome::Loaded { outcomes } = outcome else {
                prop_assert!(false, "expected Loaded, got {outcome:?}");
                unreachable!();
            };
            prop_assert_eq!(
                outcomes.len(),
                ops.len(),
                "Loaded: one sub-outcome per admitted input, in input order"
            );
            for ((module, version), (out_module, sub)) in ops.iter().zip(&outcomes) {
                prop_assert_eq!(
                    module, out_module,
                    "Loaded: sub-outcomes must follow input order"
                );
                prop_assert!(
                    !matches!(sub, LoadOutcome::LoadedWithAutoPurge { .. }),
                    "Loaded: sub-outcome for {module:?} must not be LoadedWithAutoPurge \
                     (atomic_load never auto-purges)"
                );
                prop_assert_eq!(
                    new_snap.modules.get(module).and_then(|s| s.current.as_ref()),
                    Some(version),
                    "Loaded: {:?} must carry the applied version in the returned snapshot",
                    module
                );
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Group C: deleted-state load preserves old (real OTP fidelity)
// ---------------------------------------------------------------------------

// The property anchoring the deleted-state load fix.
//
// Loading *any* label into a module in the deleted state
// (`current=None, old=Some(v_old)`) SUCCEEDS and PRODUCES the state
// `current=Some(new), old=Some(v_old)` with `holders_of_old` carried forward
// -- exactly the shape an earlier model wrongly treated as "forbidden" or as
// a same-label no-op.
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
// Load, assert the post-condition: both slots full, the old label and its
// holders preserved exactly.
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
        prop_assert!(
            initial_snap.validate().is_ok(),
            "generated pre-state must satisfy validate(), got {:?}",
            initial_snap.validate()
        );

        let mut snap = initial_snap;

        for op in &ops {
            let prev_state = snap.modules.get(op.module()).cloned();
            let new_snap = apply_op(&snap, op);

            // The interesting case: module was in deleted state with holders,
            // and the op is a Load with any label. Assert the real OTP
            // post-state: new code occupies current, the old version and its
            // holders are preserved untouched (no purge).
            if let (Some(prev), Op::Load { version, .. }) = (&prev_state, op)
                && prev.current.is_none()
                && let Some(prev_old) = &prev.old
                && !prev.holders_of_old.is_empty()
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
// starting from `Snapshot::default()`. This exercises holder-bearing and
// deleted-state-with-holders shapes that cannot arise from an empty snapshot.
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
        prop_assert!(
            initial.validate().is_ok(),
            "generated pre-state must satisfy validate(), got {:?}",
            initial.validate()
        );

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
