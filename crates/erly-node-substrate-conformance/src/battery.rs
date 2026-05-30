//! The cross-substrate conformance battery: the executable spec of
//! [`NodeSubstrate`](erly_node_substrate::NodeSubstrate).
//!
//! Each scenario drives a fixed op sequence through a [`ConformanceSubject`] and
//! asserts the OTP-faithful observable outcome. Running the *same* battery
//! against every substrate is what guards the independently-implemented OTP
//! process semantics against drift (`erly-node-blocking`, `erly-node-tokio`, and
//! -- post-v0.5 -- DREAM each hand-roll the rules; the rules cannot be shared,
//! see `docs/by-design.md`). Because each scenario pins the OTP-correct value
//! (cited to OTP source) rather than merely asserting two substrates *agree*, a
//! shared regression fails the battery too, not only a divergence.
//!
//! The battery is split into two tiers:
//!
//! - [`run_identity`] -- identity / liveness / registry ops, observed through
//!   return values. Every substrate runs it, including the no-delivery
//!   [`StubSubstrate`](crate::StubSubstrate).
//! - the signal tier (exit / link / monitor / terminate), observed through
//!   mailbox delivery -- real substrates only.

use erly_node_substrate::{NodeSubstrate, SpawnOptions};
use erly_symbols::{Atom, Pid};

use crate::ConformanceSubject;

pub(crate) fn atom(s: &str) -> Atom {
    Atom::from_utf8(s.as_bytes()).expect("valid atom")
}

/// Identity / liveness / registry conformance.
///
/// These scenarios observe through the substrate's *return values*
/// (`is_local_pid`, `is_process_alive`, `whereis`), never through mailbox
/// delivery, so every `NodeSubstrate` impl runs them -- including the
/// [`StubSubstrate`](crate::StubSubstrate), whose signal ops are recorded
/// no-ops but whose identity / registry table is faithful.
pub fn run_identity<C: ConformanceSubject>(subject: &mut C) {
    let s = subject.substrate();

    // A freshly spawned local pid classifies as local and reads as alive.
    let (pid, _mb) = s.spawn_local(SpawnOptions::default()).expect("spawn_local");
    assert!(
        s.is_local_pid(&pid),
        "a freshly spawned pid must classify as local"
    );
    assert!(
        s.is_process_alive(&pid),
        "a freshly spawned pid must be alive"
    );

    // Derive this substrate's own (node, creation) identity from the pid it just
    // minted -- the trait exposes no node-name accessor, but a spawned pid
    // carries it.
    let own_node = pid.node().clone();
    let own_creation = pid.creation();

    // A pid on a deliberately-different node: not local, but reads as alive --
    // the owning node is authoritative for remote liveness, so the substrate
    // does not claim a remote process is dead (matching `global:where/1`).
    let remote = Pid::new(atom("remote_peer@elsewhere"), 1, 0, own_creation);
    assert!(
        !s.is_local_pid(&remote),
        "a different-node pid must not be local"
    );
    assert!(
        s.is_process_alive(&remote),
        "a remote pid reads as alive (owning node authoritative)"
    );

    // Same node atom, different incarnation (creation): a stale-incarnation pid
    // is not local (OTP `node(Pid) =:= node()` plus the creation check).
    let stale = Pid::new(own_node, 7, 0, own_creation.wrapping_add(1));
    assert!(
        !s.is_local_pid(&stale),
        "a same-node-name pid from a different incarnation must not be local"
    );

    // register / whereis / unregister, keyed on the live spawned pid.
    let reg = atom("conformance_registered");
    s.register(reg.clone(), pid.clone())
        .expect("register the live pid");
    assert_eq!(
        s.whereis(&reg),
        Some(pid.clone()),
        "register + whereis must resolve the registered pid"
    );
    s.unregister(reg.clone()).expect("unregister");
    assert!(
        s.whereis(&reg).is_none(),
        "whereis must return None after unregister"
    );

    // Terminate the spawned pid: it frees the process slot, so the pid is no
    // longer alive.
    s.terminate_local(&pid);
    assert!(
        !s.is_process_alive(&pid),
        "a terminated local pid must no longer be alive"
    );

    // An atomic named spawn registers the name, resolvable via whereis.
    let named = atom("conformance_named");
    let (named_pid, _mb2) = s
        .spawn_local_named(named.clone(), SpawnOptions::default())
        .expect("spawn_local_named");
    assert_eq!(
        s.whereis(&named),
        Some(named_pid),
        "spawn_local_named must atomically register the name"
    );
}
