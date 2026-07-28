//! Reference node identity across BIF, monitor, and timer minting.
//!
//! Refs minted before distribution use `nonode@nohost`. A VM constructed with
//! a node name uses that identity for refs minted by its process table.
//!
//! # Binary isolation
//!
//! This is a standalone test binary because `seed_live_node` writes a
//! process-wide `OnceLock`. Keeping it isolated preserves the unseeded clock
//! and identity assumptions in `time_bifs.rs`.

use std::sync::Arc;

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::{BifTable, VmRegistries, lifecycle::seed_live_node, vm_registries};
use dreamvm_error::NativeOutcome;
use dreamvm_process::ProcessTable;
use dreamvm_term::{
    NodeIdentityReservation, NodeName, OffHeapTerm, ReprView, Term, VmIdentityDomain,
};
use dreamvm_timer::{DeliveryKind, TimerWheel};

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

/// Extract the node-atom string from a `Repr::Ref` term, panicking otherwise.
fn ref_node(t: &Term) -> String {
    match t.view() {
        ReprView::Ref(r) => r.to_erly().node().as_str().to_string(),
        other => panic!("expected Repr::Ref, got {other:?}"),
    }
}

/// Invoke `erlang:make_ref/0` through the `BifTable` and return the `Term`.
fn invoke_make_ref(t: &BifTable) -> Term {
    let bif_ref = t
        .lookup("erlang", "make_ref", 0)
        .expect("erlang:make_ref/0 must be in BifTable");
    match t.dispatch(bif_ref, &[]) {
        NativeOutcome::Return(term) => term,
        other => panic!("make_ref/0 returned unexpected NativeOutcome variant: {other:?}"),
    }
}

// ---------------------------------------------------------------------------
// make_ref/0 -- uses LIVE_NODE_ATOM global (post-seed only in this binary)
// ---------------------------------------------------------------------------

/// After `seed_live_node`, `make_ref/0` carries the live node atom.
///
/// The pre-seed path (nonode@nohost) is covered by `time_bifs.rs` which never
/// seeds the live node atom.
#[test]
fn make_ref_carries_live_node_after_dist_up() {
    // Install a fresh per-VM registry into the slot-scoped thread-local
    // so the seed lands somewhere `make_ref/0`'s read path will see.
    // Standalone-test-binary isolation means no other test in this
    // process touches the same Arc.
    let vm = Arc::new(VmRegistries::new());
    vm_registries::set_current_vm(Arc::clone(&vm));
    seed_live_node(&vm, "testnode@127.0.0.1");
    let t = BifTable::new();
    let term = invoke_make_ref(&t);
    assert_eq!(
        ref_node(&term),
        "testnode@127.0.0.1",
        "make_ref/0 after dist-up must carry the live node atom"
    );
}

// ---------------------------------------------------------------------------
// TimerWheel -- per-instance node atom (no global state involved)
// ---------------------------------------------------------------------------

/// A timer wheel bound to a non-distributed VM mints `nonode@nohost` refs.
#[test]
fn timer_ref_default_node_is_nonode() {
    let dest = Term::int(0); // placeholder; timer wheel doesn't validate dest type
    let mut w = TimerWheel::new_in_domain(VmIdentityDomain::new());
    let r = w.start(
        0,
        1000,
        OffHeapTerm::detach(&dest),
        OffHeapTerm::detach(&dest),
        DeliveryKind::Bare,
    );
    assert_eq!(
        r.node_atom().as_str(),
        "nonode@nohost",
        "a non-distributed VM domain must mint refs with nonode@nohost"
    );
}

/// A timer wheel shares the live identity published through its VM domain.
#[test]
fn timer_ref_in_distributed_domain_carries_live_atom() {
    let domain = VmIdentityDomain::new();
    let token = domain
        .begin_distribution_incarnation()
        .expect("begin timer test incarnation");
    let mut reservation =
        NodeIdentityReservation::exact(NodeName::parse("timernode@host").unwrap(), 1)
            .expect("reserve timer test identity");
    domain
        .activate_distribution(&token, &mut reservation)
        .expect("activate timer test identity");
    let dest = Term::int(0);
    let mut w = TimerWheel::new_in_domain(domain);
    let r = w.start(
        0,
        1000,
        OffHeapTerm::detach(&dest),
        OffHeapTerm::detach(&dest),
        DeliveryKind::Bare,
    );
    assert_eq!(
        r.node_atom().as_str(),
        "timernode@host",
        "a timer wheel must mint refs through its VM's live identity"
    );
}

/// `ProcessTable::new_in_domain` shares its live VM identity with the
/// `TimerWheel` it creates, so a distributed scheduler's timer refs carry the
/// current node atom.
#[test]
fn process_table_domain_seeds_timer_wheel_node() {
    let domain = VmIdentityDomain::new();
    let owner = domain
        .begin_distribution_incarnation()
        .expect("fresh scheduler test domain");
    let mut reservation = NodeIdentityReservation::exact(NodeName::parse("sched@host").unwrap(), 1)
        .expect("reserve scheduler test identity");
    domain
        .activate_distribution(&owner, &mut reservation)
        .expect("activate scheduler test identity");
    let mut table = ProcessTable::new_in_domain(Arc::new(AtomTable::default()), domain);

    let value = Term::int(0);
    let timer_ref = table.timers_mut().start(
        0,
        1_000,
        OffHeapTerm::detach(&value),
        OffHeapTerm::detach(&value),
        DeliveryKind::Bare,
    );
    assert_eq!(
        timer_ref.node_atom().as_str(),
        "sched@host",
        "ProcessTable's VM domain must seed the timer wheel with the live node atom"
    );
}
