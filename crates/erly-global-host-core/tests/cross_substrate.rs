//! The global registry logic runs on a FOREIGN substrate (ADR 0034).
//!
//! The payoff of the seam for the global host: the same register / whereis /
//! send / liveness logic the bridge crates run over a concrete
//! `erly-node-blocking` / `erly-node-tokio` `Node` runs unchanged over the
//! spike's in-memory `StubSubstrate` -- the DREAM shape in miniature. No
//! `Node`.
//!
//! This host drove a seam extension: it queries the substrate for pid
//! liveness (`is_process_alive`, the OTP `global:where/1` gate) and
//! local/remote classification (`is_local_pid`, the `send` routing). These
//! tests prove both queries behave correctly over a foreign substrate.

use erly_etf::Term;
use erly_global_host_core::{GlobalHost, GlobalHostError};
use erly_node_substrate::{NodeSubstrate, SpawnOptions};
use erly_node_substrate_conformance::{StubSubstrate, StubSubstrateOp};
use erly_symbols::{Atom, Pid};

fn name(s: &str) -> Term {
    Term::Atom(Atom::known(s))
}

fn spawn_live(stub: &mut StubSubstrate) -> Pid {
    let (pid, ()) = stub
        .spawn_local(SpawnOptions { trap_exit: false })
        .expect("stub spawn is infallible for an unnamed pid");
    pid
}

/// Register a live local pid, look it up, and send to it -- all over the foreign
/// substrate. The send routes through the substrate's `send`, recorded in the
/// stub op log.
#[test]
fn register_whereis_send_over_foreign_substrate() {
    let mut stub = StubSubstrate::new("global@stub");
    let mut global = GlobalHost::new();

    let pid = spawn_live(&mut stub);
    global
        .register_name(name("svc"), pid.clone(), &stub)
        .expect("register over the foreign substrate");

    assert_eq!(
        global.whereis_name(&stub, &name("svc")),
        Some(pid.clone()),
        "a live local pid is returned by whereis over the foreign substrate"
    );

    global
        .send(&mut stub, &name("svc"), name("ping"))
        .expect("send to the registered local pid");

    assert!(
        stub.ops().iter().any(|op| matches!(
            op,
            StubSubstrateOp::Send { target, .. } if target.starts_with("local_pid:")
        )),
        "send routed the local pid via SendTarget::LocalPid over the substrate"
    );
}

/// The OTP `where/1` liveness gate holds over the foreign substrate: a name
/// whose local pid has died reads as free -- whereis returns `None`, and a fresh
/// registration overwrites the stale entry.
#[test]
fn dead_local_pid_is_free_over_foreign_substrate() {
    let mut stub = StubSubstrate::new("global@stub");
    let mut global = GlobalHost::new();

    let pid = spawn_live(&mut stub);
    global
        .register_name(name("svc"), pid.clone(), &stub)
        .expect("register");

    // The pid dies: terminate_local frees its slot, so is_process_alive is false.
    stub.terminate_local(&pid);
    assert!(
        global.whereis_name(&stub, &name("svc")).is_none(),
        "a dead local pid is not returned by whereis"
    );

    // The name is free: a fresh live pid overwrites the stale entry rather than
    // colliding with AlreadyRegistered.
    let pid2 = spawn_live(&mut stub);
    global
        .register_name(name("svc"), pid2.clone(), &stub)
        .expect("overwrite a name held by a dead local pid");
    assert_eq!(global.whereis_name(&stub, &name("svc")), Some(pid2));
}

/// OTP eagerly removes dead pids from `global_pid_names`, so `check_dupname`
/// no longer blocks a dead local pid from registering the same or another
/// name. This host keeps stale entries lazily, but the duplicate-pid gate must
/// still ignore those dead local entries.
#[test]
fn dead_local_pid_does_not_trigger_duplicate_pid_gate() {
    let mut stub = StubSubstrate::new("global@stub");
    let mut global = GlobalHost::new();

    let pid = spawn_live(&mut stub);
    global
        .register_name(name("svc"), pid.clone(), &stub)
        .expect("register");

    stub.terminate_local(&pid);
    assert!(
        global.whereis_name(&stub, &name("svc")).is_none(),
        "the stale name must read as unavailable"
    );

    global
        .register_name(name("svc"), pid.clone(), &stub)
        .expect("the dead pid may re-register the same stale name");
    global
        .register_name(name("other"), pid.clone(), &stub)
        .expect("the dead pid may register a different name");

    assert_eq!(
        global.registered_count(),
        2,
        "lazy cleanup leaves raw stale entries until overwritten or unregistered"
    );
    assert!(
        global.whereis_name(&stub, &name("other")).is_none(),
        "the new dead-pid registration is also hidden by liveness checks"
    );
}

/// A non-local (remote) pid is returned by whereis WITHOUT a local liveness
/// check -- proving the `is_local_pid` / `is_process_alive` interplay over the
/// foreign substrate (the owning node is authoritative for remote liveness, so
/// `is_process_alive` returns `true` for a pid the stub never spawned).
#[test]
fn remote_pid_skips_liveness_gate_over_foreign_substrate() {
    let mut stub = StubSubstrate::new("global@stub");
    let mut global = GlobalHost::new();

    // A pid on a different node -- never spawned in this stub's process table.
    let remote = Pid::new(Atom::known("other@stub"), 99, 0, 1);
    global
        .register_name(name("remote_svc"), remote.clone(), &stub)
        .expect("register a remote pid");

    assert_eq!(
        global.whereis_name(&stub, &name("remote_svc")),
        Some(remote.clone()),
        "a remote pid is returned as-is (no local liveness check)"
    );

    // Send routes it as RemotePid (the `is_local_pid` branch): the stub records
    // the distinct remote-target rendering, proving the routing, not merely that
    // a send happened.
    global
        .send(&mut stub, &name("remote_svc"), name("ping"))
        .expect("send to the remote-registered pid");
    assert!(
        stub.ops().iter().any(|op| matches!(
            op,
            StubSubstrateOp::Send { target, .. } if target.starts_with("remote_pid:")
        )),
        "send routed the remote pid via SendTarget::RemotePid over the substrate"
    );
}

/// OTP `global:send/2` returns the pid it delivered to (`global.erl:362-373`:
/// `Pid ! Msg, Pid`), never `ok`. The host returns the same pid it resolved, so
/// a caller does not have to re-run `whereis_name` after the send to learn who
/// received the message.
#[test]
fn send_returns_the_resolved_pid() {
    let mut stub = StubSubstrate::new("global@stub");
    let mut global = GlobalHost::new();

    let pid = spawn_live(&mut stub);
    global
        .register_name(name("svc"), pid.clone(), &stub)
        .expect("register over the foreign substrate");

    assert_eq!(
        global
            .send(&mut stub, &name("svc"), name("ping"))
            .expect("send to the registered local pid"),
        pid,
        "send returns the pid it resolved, matching OTP global:send/2"
    );
}

/// `send` to an unknown name surfaces `NotRegistered` over the foreign substrate,
/// exactly as on the concrete `Node`.
#[test]
fn send_unknown_name_over_foreign_substrate() {
    let mut stub = StubSubstrate::new("global@stub");
    let global = GlobalHost::new();

    assert!(
        matches!(
            global.send(&mut stub, &name("missing"), Term::Nil),
            Err(GlobalHostError::NotRegistered { .. })
        ),
        "an absent name produces NotRegistered"
    );
}

/// OTP `global.erl:468-482` `check_dupname`: with the default `new()` host
/// (OTP `global_multi_name_action = error`), registering a pid that already
/// holds a name under a second name returns `PidAlreadyRegistered`.
#[test]
fn pid_already_registered_is_rejected_by_default() {
    let mut stub = StubSubstrate::new("global@stub");
    let mut global = GlobalHost::new();

    let pid = spawn_live(&mut stub);
    global
        .register_name(name("first"), pid.clone(), &stub)
        .expect("first registration succeeds");

    let err = global
        .register_name(name("second"), pid.clone(), &stub)
        .expect_err("second name for the same pid is rejected under new()");

    assert!(
        matches!(
            err,
            GlobalHostError::PidAlreadyRegistered { existing_name: ref held, .. } if **held == name("first")
        ),
        "error carries the already-held name; got: {:?}",
        err
    );
}

/// OTP `global_multi_name_action = allow` escape hatch: a host built with
/// `new_allowing_multi_name()` permits one pid to hold multiple distinct names.
/// Both `whereis_name` and `send` work on either name.
#[test]
fn multi_name_registration_allowed_with_new_allowing_multi_name() {
    let mut stub = StubSubstrate::new("global@stub");
    let mut global = GlobalHost::new_allowing_multi_name();

    let pid = spawn_live(&mut stub);
    global
        .register_name(name("alpha"), pid.clone(), &stub)
        .expect("first name");
    global
        .register_name(name("beta"), pid.clone(), &stub)
        .expect("second name for the same pid is allowed");

    assert_eq!(
        global.whereis_name(&stub, &name("alpha")),
        Some(pid.clone()),
        "alpha resolves to the pid"
    );
    assert_eq!(
        global.whereis_name(&stub, &name("beta")),
        Some(pid.clone()),
        "beta resolves to the same pid"
    );

    global
        .send(&mut stub, &name("alpha"), name("ping"))
        .expect("send via alpha");
    global
        .send(&mut stub, &name("beta"), name("pong"))
        .expect("send via beta");
}
