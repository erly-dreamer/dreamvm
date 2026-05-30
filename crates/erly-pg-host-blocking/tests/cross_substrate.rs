//! The pg membership logic runs on a FOREIGN substrate (ADR 0034).
//!
//! The payoff of the seam for the pg host: the same join / leave / monitor-based
//! departure logic the blocking driver runs over a concrete `erly-node-blocking`
//! `Node` runs unchanged over the spike's in-memory `StubSubstrate` -- the DREAM
//! shape in miniature. No `Node`, no real mailbox.
//!
//! pg has no blocking-wait of its own (it reacts only to monitor DOWNs), so the
//! foreign driver's job is simply to feed the `MonitorDown` `SubstrateEvent`s
//! the host's `handle_event` consumes -- here synthesised from the stub's
//! recorded monitor ref, in place of the blocking driver's `Mailbox::recv`.

use erly_etf::Term;
use erly_node_substrate::{NodeSubstrate, SubstrateEvent};
use erly_node_substrate_conformance::StubSubstrate;
use erly_pg_host_blocking::{PgHost, PgHostError};
use erly_symbols::{Atom, Pid};

fn atom(s: &str) -> Atom {
    Atom::from_utf8(s.as_bytes()).expect("valid atom")
}

/// A monitored member that exits without leaving is removed from every group it
/// joined -- driven purely by feeding the awaited `MonitorDown` over the foreign
/// substrate.
#[test]
fn monitor_down_removes_member_over_foreign_substrate() {
    let mut stub = StubSubstrate::new("pg@stub");
    let mut pg = PgHost::with_substrate(&mut stub, atom("test_scope"))
        .expect("pg host spawns on the foreign substrate");

    // Members are allocated from the stub's own process table; they share the
    // host's node, so local-pid enforcement accepts them.
    let pid = stub.local_pid();
    pg.join(&mut stub, atom("alpha"), pid.clone())
        .expect("join alpha");
    pg.join(&mut stub, atom("beta"), pid.clone())
        .expect("join beta");

    assert_eq!(pg.get_local_members(&atom("alpha")), vec![pid.clone()]);
    assert_eq!(pg.get_local_members(&atom("beta")), vec![pid.clone()]);

    // The host established a monitor on first join; the stub recorded the ref it
    // handed back. The foreign driver feeds the precise DOWN for that ref --
    // standing in for the blocking driver's mailbox `recv`.
    let mon_ref = stub
        .monitor_ref(&pid)
        .expect("the host monitored the joined member over the substrate");
    pg.handle_event(SubstrateEvent::MonitorDown {
        ref_: mon_ref,
        target: Term::Pid(pid.clone()),
        reason: Term::Atom(atom("killed")),
    })
    .expect("handle the member's DOWN");

    assert!(
        pg.get_local_members(&atom("alpha")).is_empty(),
        "alpha emptied after the member's DOWN over the foreign substrate"
    );
    assert!(
        pg.get_local_members(&atom("beta")).is_empty(),
        "beta emptied after the member's DOWN over the foreign substrate"
    );
    assert!(
        pg.which_groups().is_empty(),
        "both now-empty groups pruned over the foreign substrate"
    );
}

/// Local-pid enforcement holds over the foreign substrate: the host compares an
/// incoming pid's node against its own substrate-allocated pid's node, so a pid
/// minted under a different node is rejected with no node-name accessor on the
/// trait.
#[test]
fn local_pid_enforcement_over_foreign_substrate() {
    let mut stub = StubSubstrate::new("pg@stub");
    let mut pg = PgHost::with_substrate(&mut stub, atom("test_scope"))
        .expect("pg host spawns on the foreign substrate");

    // A pid fabricated under a different node atom is not local to this host.
    let remote = Pid::new(atom("other@stub"), 42, 0, 1);
    assert!(
        matches!(
            pg.join(&mut stub, atom("workers"), remote),
            Err(PgHostError::PidNotLocal)
        ),
        "a pid from another node is rejected over the foreign substrate"
    );
}

/// A stale `MonitorDown` (a ref the host never issued) is silently ignored over
/// the foreign substrate, exactly as on the concrete `Node`.
#[test]
fn stale_monitor_down_ignored_over_foreign_substrate() {
    let mut stub = StubSubstrate::new("pg@stub");
    let mut pg = PgHost::with_substrate(&mut stub, atom("test_scope"))
        .expect("pg host spawns on the foreign substrate");

    let stale = stub.local_ref();
    pg.handle_event(SubstrateEvent::MonitorDown {
        ref_: stale,
        target: Term::Nil,
        reason: Term::Atom(atom("noproc")),
    })
    .expect("a stale DOWN is a no-op, not an error");
}
