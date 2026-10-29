#![cfg(feature = "beam")]

//! Per-scheduler async-BIF owner attribution (K-A chunk 5g).
//!
//! The current-slot pid that socket/TLS BIFs read via
//! `async_bif::owning_pid_attribution()` -- to attribute a newly-created or
//! transferred socket to its owner, and to gate
//! `gen_tcp:controlling_process/2` (`{connected, Pid} when Pid =/= self() ->
//! {error, not_owner}`) -- is inherently a PER-SCHEDULER fact: "which process
//! is running on MY slot right now". `AsyncBifVmState`'s own module doc states
//! the cross-VM isolation contract: "two Schedulers in the same process each
//! carry their own `Arc<AsyncBifVmState>` ... an `owning_pid_attribution()`
//! read inside a slot always returns the pid the Scheduler that owns *that*
//! slot stamped, never a pid from a sibling VM."
//!
//! The wiring violated that contract: the slot was held on the shared
//! `Environment` (one `Arc<AsyncBifVmState>` cloned into every sibling), so the
//! N slot threads raced one `current_pid` cell. At N>1 a `controlling_process/2`
//! owner-gate evaluated on scheduler A read scheduler B's running pid as the
//! caller and spuriously returned `{error, not_owner}` -- the ssh known_hosts
//! reverify flake (`dream_ssh_tunnel_hostkey_diff` at `+S N`).
//!
//! These tests pin the per-scheduler invariant at the Scheduler boundary (the
//! prior `two_async_bif_vm_states_isolate` test only exercised two raw
//! `AsyncBifVmState` instances, never the sibling wiring that actually shared
//! one). Both are RED on the shared-`Environment` wiring and GREEN once each
//! sibling owns a distinct `AsyncBifVmState`.

use std::sync::Arc;

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::BifTable;
use dreamvm_sched::{Scheduler, SchedulerSet};

/// Two sibling schedulers (built from one primary via `SchedulerSet`, sharing
/// one `Arc<Environment>`) must hold DISTINCT `AsyncBifVmState` arcs. On the
/// shared-`Environment` wiring both cloned the same `Arc`, so `ptr_eq` was true
/// (RED); each sibling owning its own instance makes them distinct (GREEN).
#[test]
fn sibling_schedulers_have_distinct_attribution_slots() {
    const N: usize = 4;
    let primary =
        Scheduler::new(AtomTable::default(), BifTable::new()).expect("qualified test VM clock");
    let set = SchedulerSet::build(primary, N);
    let scheds = set.into_schedulers();
    assert_eq!(scheds.len(), N);

    // Every pair of siblings must have a distinct attribution slot.
    for i in 0..N {
        for j in (i + 1)..N {
            let a = scheds[i].async_bif_vm_state();
            let b = scheds[j].async_bif_vm_state();
            assert!(
                !Arc::ptr_eq(&a, &b),
                "sibling schedulers {i} and {j} must own DISTINCT \
                 AsyncBifVmState arcs (a shared slot races current_pid across \
                 the N slot threads and mis-resolves the controlling_process/2 \
                 owner-gate -> spurious {{error, not_owner}} at N>1)"
            );
        }
    }
}

/// The behavioural consequence: stamping the current-slot pid on one sibling's
/// attribution slot must NOT be observable through another sibling's slot. With
/// a shared cell, sibling B's `current_pid()` returns whatever sibling A
/// stamped last (RED); with per-scheduler slots, B reads only its own (GREEN).
///
/// This is exactly the `controlling_process/2` owner-gate read: the gate
/// compares the socket's recorded `owner` against
/// `owning_pid_attribution()` == the running scheduler's `current_pid`. If a
/// sibling's stamp bleeds through, the legitimate owner reads as a non-owner.
#[test]
fn sibling_pid_stamp_does_not_bleed_across_schedulers() {
    const N: usize = 2;
    let primary =
        Scheduler::new(AtomTable::default(), BifTable::new()).expect("qualified test VM clock");
    let set = SchedulerSet::build(primary, N);
    let scheds = set.into_schedulers();

    let slot_a = scheds[0].async_bif_vm_state();
    let slot_b = scheds[1].async_bif_vm_state();
    let domain = scheds[0].vm_identity_domain();
    let pid_100 = domain.mint_pid(100, 0).expect("valid scheduler pid");
    let pid_200 = domain.mint_pid(200, 0).expect("valid scheduler pid");

    // Scheduler 0 is driving process 100; scheduler 1 is driving process 200.
    slot_a.set_current_pid(pid_100.clone());
    slot_b.set_current_pid(pid_200.clone());

    // Each slot reports only the pid ITS scheduler stamped. A shared cell would
    // make both report 200 (the last writer) -- the cross-scheduler owner-check
    // would then see the wrong caller.
    assert_eq!(
        slot_a.current_pid(),
        Some(pid_100),
        "scheduler 0's attribution slot must report the pid IT is driving \
         (100), not sibling scheduler 1's (200)"
    );
    assert_eq!(
        slot_b.current_pid(),
        Some(pid_200.clone()),
        "scheduler 1's attribution slot must report the pid IT is driving (200)"
    );

    // Clearing one (its slot ends) must not disturb the other's live stamp.
    slot_a.clear_current_pid();
    assert_eq!(slot_a.current_pid(), None);
    assert_eq!(
        slot_b.current_pid(),
        Some(pid_200),
        "clearing scheduler 0's slot must not bleed into scheduler 1's"
    );
}
