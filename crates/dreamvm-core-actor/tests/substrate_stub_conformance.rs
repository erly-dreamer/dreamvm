#![allow(missing_docs, clippy::missing_errors_doc, clippy::missing_panics_doc)]
#[path = "support/substrate_conformance/mod.rs"]
mod substrate_conformance;

// The [`StubSubstrate`] conforms to the [`NodeSubstrate`] identity / registry
// contract.
//
// The stub is shared, fidelity-critical test infrastructure: every host crate's
// `cross_substrate` suite proves "the same host code runs over `Node` and the
// stub," which is only as trustworthy as the stub's fidelity to the substrate
// contract. A stub that silently diverges (e.g. the `is_process_alive`
// remote-pid semantics a global-host retrofit once caught) weakens every one of
// those proofs.
//
// This runs the conformance battery's identity tier -- the same `run_identity`
// the real nodes run in their own `tests/conformance.rs` -- against the stub, so
// the stub is pinned to the *same* spec the nodes are, rather than merely to
// whatever the nodes happen to do. The signal tier is not run here: the stub's
// exit / link / monitor ops are recorded no-ops that deliver nothing, so signal
// observation is the real nodes' job.

use dreamvm_core_actor::substrate::{NodeSubstrate, SpawnOptions};
use substrate_conformance::{
    StubSubstrate, run_identity, timer_ops_report_support_consistently,
};
use erly_symbols::{Atom, MonitorTarget, Pid};

#[test]
fn stub_substrate_conforms_to_the_identity_contract() {
    let mut stub = StubSubstrate::new("conformance@stub");
    run_identity(&mut stub);
}

/// The stub is the erly-side *timer-capable* reference substrate, so it runs the
/// generic timer-contract scenario on its supported path (arm -> cancel returns
/// remaining ms; unknown ref -> None). The rich delivery / cancel-timing
/// semantics live in `tests/timer_delivery.rs`.
#[test]
fn stub_substrate_conforms_to_the_timer_contract() {
    let mut stub = StubSubstrate::new("conformance@stub");
    timer_ops_report_support_consistently(&mut stub);
}

// ---------------------------------------------------------------------------
// Monitor bookkeeping
// ---------------------------------------------------------------------------
//
// The stub delivers no DOWNs -- the signal tier is the real nodes' job -- but
// its monitor *table* is not a no-op, and every host crate's `cross_substrate`
// suite leans on it: "the host released the monitor it took" is only assertable
// at this tier if `demonitor` actually clears the row. These pin the table's
// half of the contract.

/// A fresh stub plus one live pid, the common setup below.
fn stub_with_live_pid() -> (StubSubstrate, Pid) {
    let mut stub = StubSubstrate::new("conformance@stub");
    let (pid, ()) = stub
        .spawn_local(SpawnOptions::default())
        .expect("spawn_local");
    (stub, pid)
}

/// `demonitor` releases the row: the ref stops resolving, `monitor_ref` stops
/// answering, and the count returns to zero. Before this was modelled,
/// `demonitor` was `Ok(())` and every stub-tier "the host released its monitor"
/// assertion had to be pushed up to a node-backed suite.
#[test]
fn demonitor_releases_the_monitor_row() {
    let (mut stub, target) = stub_with_live_pid();
    let (watcher, ()) = stub
        .spawn_local(SpawnOptions::default())
        .expect("spawn watcher");

    let ref_ = stub
        .monitor(watcher.clone(), MonitorTarget::Pid(target.clone()))
        .expect("monitor");
    assert!(stub.is_monitored(&ref_), "the monitor is held");
    assert_eq!(stub.monitor_ref(&target), Some(ref_.clone()));
    assert_eq!(stub.monitor_count(), 1);

    stub.demonitor(watcher, ref_.clone()).expect("demonitor");
    assert!(!stub.is_monitored(&ref_), "demonitor released the row");
    assert_eq!(
        stub.monitor_ref(&target),
        None,
        "a released monitor no longer answers monitor_ref"
    );
    assert_eq!(stub.monitor_count(), 0, "the table is empty again");
}

/// `demonitor` on a ref the stub never issued, or on one already released,
/// removes nothing and does not fail -- OTP's `demonitor/1` on a stale ref.
#[test]
fn demonitor_of_an_unknown_ref_is_a_no_op() {
    let (mut stub, target) = stub_with_live_pid();
    let (watcher, ()) = stub
        .spawn_local(SpawnOptions::default())
        .expect("spawn watcher");

    let held = stub
        .monitor(watcher.clone(), MonitorTarget::Pid(target))
        .expect("monitor");
    let never_issued = stub.local_ref();

    stub.demonitor(watcher.clone(), never_issued)
        .expect("demonitor of an unknown ref succeeds");
    assert_eq!(
        stub.monitor_count(),
        1,
        "an unknown ref must not release someone else's monitor"
    );

    stub.demonitor(watcher.clone(), held.clone())
        .expect("demonitor");
    stub.demonitor(watcher, held).expect("second demonitor");
    assert_eq!(stub.monitor_count(), 0, "double release is idempotent");
}

/// Several monitors can be outstanding on one pid at once (a pg member in two
/// groups, a global holder registered under two names). Each carries its own
/// ref, `monitor_refs` reports them in arm order, `monitor_ref` answers with
/// the most recent, and releasing one leaves the others held.
#[test]
fn a_pid_can_carry_several_monitors_at_once() {
    let (mut stub, target) = stub_with_live_pid();
    let (watcher, ()) = stub
        .spawn_local(SpawnOptions::default())
        .expect("spawn watcher");

    let first = stub
        .monitor(watcher.clone(), MonitorTarget::Pid(target.clone()))
        .expect("first monitor");
    let second = stub
        .monitor(watcher.clone(), MonitorTarget::Pid(target.clone()))
        .expect("second monitor");
    assert_ne!(first, second, "each monitor gets its own ref");
    assert_eq!(
        stub.monitor_refs(&target),
        vec![first.clone(), second.clone()],
        "monitor_refs reports every held monitor, in arm order"
    );
    assert_eq!(
        stub.monitor_ref(&target),
        Some(second.clone()),
        "monitor_ref answers with the most recent"
    );

    stub.demonitor(watcher, second).expect("release the second");
    assert_eq!(
        stub.monitor_refs(&target),
        vec![first.clone()],
        "releasing one monitor leaves its siblings held"
    );
    assert_eq!(stub.monitor_ref(&target), Some(first));
}

/// The stub records `monitor`'s `from`, so a test can assert the host took the
/// monitor from the pid it claims to own. A host monitoring from the wrong pid
/// routes its DOWNs to another mailbox -- invisible at this tier until the
/// watcher was recorded.
#[test]
fn a_monitor_records_the_watcher_it_was_taken_from() {
    let (mut stub, target) = stub_with_live_pid();
    let (watcher, ()) = stub
        .spawn_local(SpawnOptions::default())
        .expect("spawn watcher");
    let (other, ()) = stub
        .spawn_local(SpawnOptions::default())
        .expect("spawn other");

    let ref_ = stub
        .monitor(watcher.clone(), MonitorTarget::Pid(target.clone()))
        .expect("monitor");

    assert_eq!(stub.monitor_watcher(&ref_), Some(watcher));
    assert_eq!(stub.monitor_target(&ref_), Some(MonitorTarget::Pid(target)));
    assert_ne!(
        stub.monitor_watcher(&ref_),
        Some(other),
        "the recorded watcher is the caller-supplied from, not any live pid"
    );
}

/// A name-target monitor records the name the host asked for, unresolved. The
/// stub fires no DOWN, so there is nothing for pid resolution to change, and
/// keeping the caller's shape lets a test assert which form was requested.
#[test]
fn a_name_target_monitor_records_the_name() {
    let (mut stub, target) = stub_with_live_pid();
    let (watcher, ()) = stub
        .spawn_local(SpawnOptions::default())
        .expect("spawn watcher");
    let name = Atom::known("stub_named_target");
    stub.register(name.clone(), target.clone())
        .expect("register");

    let ref_ = stub
        .monitor(watcher, MonitorTarget::Name(name.clone()))
        .expect("monitor by name");

    assert_eq!(stub.monitor_target(&ref_), Some(MonitorTarget::Name(name)));
    assert_eq!(
        stub.monitor_ref(&target),
        None,
        "a name-target monitor is not indexed as a pid-target one"
    );
}

/// The stub models the `noproc` rule's bookkeeping half: a monitor on a target
/// that is already gone records nothing, so a host cannot leave one
/// permanently unfireable row behind per dead-target monitor. The delivery
/// half -- the immediate `DOWN(noproc)` -- is pinned for the real substrates by
/// the battery's signal tier, which the stub does not run.
#[test]
fn a_monitor_on_a_dead_target_records_nothing() {
    let (mut stub, terminated) = stub_with_live_pid();
    let (watcher, ()) = stub
        .spawn_local(SpawnOptions::default())
        .expect("spawn watcher");
    stub.terminate_local(&terminated);

    // Never spawned: local by identity, absent from the process table.
    let untraced = stub.local_pid();
    // This node's name, a different incarnation: no peer to route to.
    let stale = Pid::new(
        untraced.node().clone(),
        untraced.id(),
        untraced.serial(),
        untraced.creation().wrapping_add(1),
    );
    let unregistered = Atom::known("stub_no_such_name");

    for target in [
        MonitorTarget::Pid(terminated),
        MonitorTarget::Pid(untraced),
        MonitorTarget::Pid(stale),
        MonitorTarget::Name(unregistered),
    ] {
        let ref_ = stub
            .monitor(watcher.clone(), target.clone())
            .expect("monitor still hands back a ref");
        assert!(
            !stub.is_monitored(&ref_),
            "monitoring {target:?} must record nothing"
        );
    }
    assert_eq!(
        stub.monitor_count(),
        0,
        "no dead-target monitor may leave a row behind"
    );
}

/// The ref a noproc monitor rode is still reachable, so a test can synthesise
/// the `DOWN(noproc)` a real substrate would have delivered on it. Without it
/// the "host registers something already dead, the noproc frees it" paths
/// would be unassertable at this tier.
#[test]
fn a_noproc_monitor_ref_is_still_reachable() {
    let (mut stub, target) = stub_with_live_pid();
    let (watcher, ()) = stub
        .spawn_local(SpawnOptions::default())
        .expect("spawn watcher");
    stub.terminate_local(&target);

    let ref_ = stub
        .monitor(watcher.clone(), MonitorTarget::Pid(target.clone()))
        .expect("monitor a dead pid");

    assert_eq!(
        stub.noproc_monitor_ref(&target),
        Some(ref_.clone()),
        "the ref the noproc DOWN would ride is recoverable"
    );
    assert!(
        !stub.is_monitored(&ref_),
        "and it is still not a held monitor"
    );
    assert_eq!(
        stub.noproc_monitor_ref(&watcher),
        None,
        "noproc_monitor_ref is keyed by the monitored target, not the watcher"
    );
}

/// A remote pid is *not* a dead target: the owning node is authoritative for
/// remote liveness, so the monitor is recorded and would fire over the wire.
/// The stub's `is_process_alive` already reports a remote pid alive; the
/// monitor table must agree, or a cross-substrate test would read a recorded
/// remote monitor as a stub-tier bug.
#[test]
fn a_monitor_on_a_remote_pid_is_recorded() {
    let (mut stub, _live) = stub_with_live_pid();
    let (watcher, ()) = stub
        .spawn_local(SpawnOptions::default())
        .expect("spawn watcher");
    let remote = Pid::new(Atom::known("peer@elsewhere"), 7, 0, 1);

    let ref_ = stub
        .monitor(watcher, MonitorTarget::Pid(remote.clone()))
        .expect("monitor a remote pid");

    assert!(stub.is_monitored(&ref_), "a remote monitor is recorded");
    assert_eq!(stub.monitor_ref(&remote), Some(ref_));
}
