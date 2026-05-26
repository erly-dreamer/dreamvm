//! Property tests for the code-server-model state machine.
//!
//! Four properties hold after any sequence of `would_*` operations applied
//! to a snapshot that starts from `Snapshot::default()`:
//!
//!   1. Two-version invariant: no module has more than one current plus one old
//!      version (guaranteed by construction, but verified explicitly).
//!   2. Holders-without-old invariant: `holders_of_old` non-empty implies
//!      `old` is `Some`.
//!   3. validate() is Ok(()) after every operation.
//!   4. When a load forces an auto-purge, the `killed` set equals the
//!      `holders_of_old` of the old version that was purged.

use std::collections::{BTreeMap, BTreeSet};

use erly_symbols::{Atom, Pid};
use proptest::prelude::*;

use erly_code_server_model::{
    LoadOutcome, ModuleState, ModuleVersion, Snapshot, would_delete, would_load, would_purge,
    would_soft_purge,
};

// ---------------------------------------------------------------------------
// Arbitrary atoms, pids, versions
// ---------------------------------------------------------------------------

fn arb_atom_name() -> impl Strategy<Value = String> {
    "[a-z]{1,8}"
}

fn arb_atom() -> impl Strategy<Value = Atom> {
    arb_atom_name().prop_map(|s| Atom::from_utf8(s.as_bytes()).expect("valid atom"))
}

fn arb_version() -> impl Strategy<Value = ModuleVersion> {
    (0u32..5u32).prop_map(|n| ModuleVersion(std::borrow::Cow::Owned(format!("{n}.0.0"))))
}

fn arb_pid() -> impl Strategy<Value = Pid> {
    (arb_atom(), 1u32..100u32, 0u32..10u32)
        .prop_map(|(node, id, serial)| Pid::new(node, id, serial, 1))
}

// ---------------------------------------------------------------------------
// Arbitrary operations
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

fn arb_module_set() -> impl Strategy<Value = Vec<Atom>> {
    Just(vec![
        Atom::from_utf8(b"foo").unwrap(),
        Atom::from_utf8(b"bar").unwrap(),
        Atom::from_utf8(b"baz").unwrap(),
    ])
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

// ---------------------------------------------------------------------------
// Property 1 + 2 + 3: invariants hold after every operation
// ---------------------------------------------------------------------------

proptest! {
    #[test]
    fn invariants_hold_after_any_sequence(
        ops in arb_module_set().prop_flat_map(arb_op_sequence),
    ) {
        let mut snap = Snapshot::default();

        for op in &ops {
            let new_snap = match op {
                Op::Load { module, version } => would_load(&snap, module, version.clone()).0,
                Op::Purge { module } => would_purge(&snap, module).0,
                Op::SoftPurge { module } => would_soft_purge(&snap, module).0,
                Op::Delete { module } => would_delete(&snap, module).0,
            };

            for state in new_snap.modules.values() {
                if !state.holders_of_old.is_empty() {
                    prop_assert!(
                        state.old.is_some(),
                        "holders_of_old non-empty but old is None after op {op:?}"
                    );
                }
            }

            prop_assert!(
                new_snap.validate().is_ok(),
                "validate failed after op {op:?}: {:?}",
                new_snap.validate().unwrap_err()
            );

            snap = new_snap;
        }
    }
}

// ---------------------------------------------------------------------------
// Property 4: auto-purge killed set equals previous holders_of_old
// ---------------------------------------------------------------------------

proptest! {
    #[test]
    fn auto_purge_killed_equals_previous_holders(
        v1 in arb_version(),
        v2 in arb_version(),
        v3 in arb_version(),
        pids in proptest::collection::vec(arb_pid(), 0..5usize),
    ) {
        // Build a snapshot where a module has current=v1, old=v2, with the
        // generated pids as holders. Then load v3 (different from v1) and
        // verify the killed set matches the holders.
        //
        // If v1 == v2 the snapshot would be invalid (CurrentEqualsOld);
        // if v3 == v1 the outcome would be AlreadyCurrent (no auto-purge).
        // Skip those cases.
        prop_assume!(v1 != v2);
        prop_assume!(v3 != v1);

        let module = Atom::from_utf8(b"mymod").unwrap();
        let mut holders: BTreeSet<Pid> = BTreeSet::new();
        for p in &pids {
            holders.insert(p.clone());
        }

        let state = ModuleState {
            current: Some(v1.clone()),
            old: Some(v2.clone()),
            holders_of_old: holders.clone(),
        };
        let mut modules = BTreeMap::new();
        modules.insert(module.clone(), state);
        let snap = Snapshot { modules };

        prop_assert!(snap.validate().is_ok());

        let (_new_snap, outcome) = would_load(&snap, &module, v3.clone());

        match outcome {
            LoadOutcome::LoadedWithAutoPurge { killed } => {
                prop_assert_eq!(killed, holders,
                    "killed set does not match previous holders_of_old");
            }
            other => {
                prop_assert!(false, "expected LoadedWithAutoPurge but got {other:?}");
            }
        }
    }
}
