//! Tests for task #68: ref / timer-ref node atom follows live node identity.
//!
//! The three ref-minting paths -- `make_ref/0`, `fresh_ref` (monitor refs),
//! and `TimerWheel::start` (timer refs) -- must carry `nonode@nohost` before
//! distribution is up, and the live node atom once distribution is seeded.
//!
//! # Binary isolation
//!
//! This file is a standalone test binary so the `seed_live_node` call (which
//! writes a `OnceLock` and cannot be undone within a process) does not bleed
//! into the sibling `time_bifs.rs` binary, which relies on the "no live node
//! seeded" state for its `make_ref_values_are_unique` test.
//!
//! # Pre-seed coverage
//!
//! `make_ref/0` before dist-up (i.e. `nonode@nohost` node atom) is exercised
//! by `time_bifs::make_ref_values_are_unique` in the sibling binary, which
//! never calls `seed_live_node`. Only the post-seed path is exercised here.

use std::sync::Arc;

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::{BifTable, VmRegistries, lifecycle::seed_live_node, vm_registries};
use dreamvm_error::BifReturn;
use dreamvm_process::{PidGenerator, ProcessTable, SpawnOpts};
use dreamvm_term::{OffHeapTerm, ReprView, Term};
use dreamvm_timer::{DeliveryKind, TimerWheel};
use erly_symbols::Atom;

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

fn atom(s: &str) -> Atom {
    Atom::from_utf8(s.as_bytes()).expect("valid atom")
}

/// Extract the node-atom string from a `Repr::Ref` term, panicking otherwise.
fn ref_node(t: &Term) -> String {
    match t.view() {
        ReprView::Ref(r) => r.inner().node().as_str().to_string(),
        other => panic!("expected Repr::Ref, got {other:?}"),
    }
}

/// Invoke `erlang:make_ref/0` through the `BifTable` and return the `Term`.
fn invoke_make_ref(t: &BifTable) -> Term {
    let bif_ref = t
        .lookup("erlang", "make_ref", 0)
        .expect("erlang:make_ref/0 must be in BifTable");
    match t.dispatch(bif_ref, &[]).expect("make_ref/0 must not fail") {
        BifReturn::Term(term) => term,
        other => panic!("make_ref/0 returned unexpected BifReturn variant: {other:?}"),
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

/// `TimerWheel::new()` mints timer refs with `nonode@nohost`.
#[test]
fn timer_ref_default_node_is_nonode() {
    let dest = Term::int(0); // placeholder; timer wheel doesn't validate dest type
    let mut w = TimerWheel::new();
    let r = w.start(
        0,
        1000,
        OffHeapTerm::detach(&dest),
        OffHeapTerm::detach(&dest),
        DeliveryKind::Bare,
    );
    assert_eq!(
        r.node().as_str(),
        "nonode@nohost",
        "TimerWheel::new() must mint refs with nonode@nohost"
    );
}

/// `TimerWheel::with_node(live_atom)` mints timer refs with the live atom.
#[test]
fn timer_ref_with_node_carries_live_atom() {
    let live = atom("timernode@host");
    let dest = Term::int(0);
    let mut w = TimerWheel::with_node(live);
    let r = w.start(
        0,
        1000,
        OffHeapTerm::detach(&dest),
        OffHeapTerm::detach(&dest),
        DeliveryKind::Bare,
    );
    assert_eq!(
        r.node().as_str(),
        "timernode@host",
        "TimerWheel::with_node(live) must mint refs with the live atom"
    );
}

/// `TimerWheel::set_node` updates future refs without touching already-minted ones.
#[test]
fn timer_ref_set_node_updates_future_refs() {
    let dest = Term::int(0);
    let mut w = TimerWheel::new();
    // Mint one ref with the default nonode@nohost.
    let r_before = w.start(
        0,
        1000,
        OffHeapTerm::detach(&dest),
        OffHeapTerm::detach(&dest),
        DeliveryKind::Bare,
    );
    assert_eq!(r_before.node().as_str(), "nonode@nohost");

    // Update the node atom.
    w.set_node(atom("updated@host"));

    // A newly-minted ref carries the updated atom.
    let r_after = w.start(
        0,
        1000,
        OffHeapTerm::detach(&dest),
        OffHeapTerm::detach(&dest),
        DeliveryKind::Bare,
    );
    assert_eq!(
        r_after.node().as_str(),
        "updated@host",
        "set_node must affect future timer refs"
    );
    // The already-minted ref is unchanged.
    assert_eq!(
        r_before.node().as_str(),
        "nonode@nohost",
        "set_node must not retroactively modify already-minted refs"
    );
}

/// `ProcessTable::with_pid_gen` propagates the pid-generator's node atom into
/// the `TimerWheel` it creates -- so a named scheduler's timer refs carry the
/// live node atom.
#[test]
fn process_table_with_pid_gen_seeds_timer_wheel_node() {
    let live_node = atom("sched@host");
    let pid_gen = PidGenerator::new(live_node.clone());
    let mut table = ProcessTable::with_pid_gen(pid_gen, Arc::new(AtomTable::default()));

    // Spawn a dummy process so we have a valid dest pid.
    let _dummy = table.spawn(SpawnOpts::default());

    assert_eq!(
        table.timers_mut().node_atom().as_str(),
        "sched@host",
        "ProcessTable::with_pid_gen must seed the timer wheel with the live node atom"
    );
}
