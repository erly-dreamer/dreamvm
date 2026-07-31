//! The global registry logic runs on a FOREIGN substrate (ADR 0034).
//!
//! The payoff of the seam for the global host: the same register / whereis /
//! send / liveness / monitor-cleanup logic the bridge crates run over a
//! concrete `erly-node-blocking` / `erly-node-tokio` `Node` runs unchanged
//! over the spike's in-memory `StubSubstrate` -- the DREAM shape in miniature.
//! No `Node`.
//!
//! This host drove a seam extension: it queries the substrate for pid
//! liveness (`is_process_alive`, the OTP `global:where/1` gate) and
//! local/remote classification (`is_local_pid`, the `send` routing). These
//! tests prove both queries behave correctly over a foreign substrate, and
//! that the monitor-driven cleanup (OTP `insert_global_name/6` /
//! `del_name/2`) works through the same seam.
//!
//! The monitor bookkeeping is observable here: `StubSubstrate` records what
//! `monitor` took (including the `from` it was taken with) and releases the
//! row on `demonitor`, so "`unregister_name` released the monitor" is a
//! stub-tier assertion rather than one that has to be made against a real
//! node. The bridge crates' `tests/registry.rs` still assert the same thing
//! through `Node::_test_monitor_registry_len`; that is a differential across
//! two independent registries, not a workaround.

use erly_etf::Term;
use erly_global_host_core::{GlobalHost, GlobalHostError};
use erly_node_substrate::{MonitorDownTarget, NodeSubstrate, SpawnOptions, SubstrateEvent};
use erly_node_substrate_conformance::{StubSubstrate, StubSubstrateOp};
use erly_symbols::{Atom, Pid, Ref};

fn name(s: &str) -> Term {
    Term::Atom(Atom::known(s))
}

fn spawn_live(stub: &mut StubSubstrate) -> Pid {
    let (pid, ()) = stub
        .spawn_local(SpawnOptions { trap_exit: false })
        .expect("stub spawn is infallible for an unnamed pid");
    pid
}

fn host(stub: &mut StubSubstrate) -> GlobalHost<()> {
    GlobalHost::with_substrate(stub).expect("stub spawn is infallible")
}

/// Synthesise the `MonitorDown` a real substrate would deliver when `pid`
/// exits, carrying the exact ref the host allocated inside `monitor`.
fn monitor_down(ref_: Ref, pid: &Pid) -> SubstrateEvent {
    SubstrateEvent::MonitorDown {
        ref_,
        target: MonitorDownTarget::Pid(pid.clone()),
        reason: Term::Atom(Atom::known("normal")),
    }
}

/// Register a live local pid, look it up, and send to it -- all over the foreign
/// substrate. The send routes through the substrate's `send`, recorded in the
/// stub op log.
#[test]
fn register_whereis_send_over_foreign_substrate() {
    let mut stub = StubSubstrate::new("global@stub");
    let mut global = host(&mut stub);

    let pid = spawn_live(&mut stub);
    global
        .register_name(&mut stub, name("svc"), pid.clone())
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
    let mut global = host(&mut stub);

    let pid = spawn_live(&mut stub);
    global
        .register_name(&mut stub, name("svc"), pid.clone())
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
        .register_name(&mut stub, name("svc"), pid2.clone())
        .expect("overwrite a name held by a dead local pid");
    assert_eq!(global.whereis_name(&stub, &name("svc")), Some(pid2));
}

/// OTP eagerly removes dead pids from `global_pid_names`, so `check_dupname`
/// no longer blocks a dead local pid from registering the same or another
/// name. A stub `terminate_local` fires no DOWN, so the entries stay until the
/// read-path gate hides them -- and the duplicate-pid gate must ignore them.
#[test]
fn dead_local_pid_does_not_trigger_duplicate_pid_gate() {
    let mut stub = StubSubstrate::new("global@stub");
    let mut global = host(&mut stub);

    let pid = spawn_live(&mut stub);
    global
        .register_name(&mut stub, name("svc"), pid.clone())
        .expect("register");

    stub.terminate_local(&pid);
    assert!(
        global.whereis_name(&stub, &name("svc")).is_none(),
        "the stale name must read as unavailable"
    );

    global
        .register_name(&mut stub, name("svc"), pid.clone())
        .expect("the dead pid may re-register the same stale name");
    global
        .register_name(&mut stub, name("other"), pid.clone())
        .expect("the dead pid may register a different name");

    assert_eq!(
        global.registered_count(),
        2,
        "an un-pumped DOWN leaves raw entries until overwritten or unregistered"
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
    let mut global = host(&mut stub);

    // A pid on a different node -- never spawned in this stub's process table.
    let remote = Pid::new(Atom::known("other@stub"), 99, 0, 1);
    global
        .register_name(&mut stub, name("remote_svc"), remote.clone())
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
    let mut global = host(&mut stub);

    let pid = spawn_live(&mut stub);
    global
        .register_name(&mut stub, name("svc"), pid.clone())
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
    let global = host(&mut stub);

    assert!(
        matches!(
            global.send(&mut stub, &name("missing"), Term::Nil),
            Err(GlobalHostError::NotRegistered { .. })
        ),
        "an absent name produces NotRegistered"
    );
}

/// OTP `global.erl:468-482` `check_dupname`: with the default host
/// (OTP `global_multi_name_action = error`), registering a pid that already
/// holds a name under a second name returns `PidAlreadyRegistered`.
#[test]
fn pid_already_registered_is_rejected_by_default() {
    let mut stub = StubSubstrate::new("global@stub");
    let mut global = host(&mut stub);

    let pid = spawn_live(&mut stub);
    global
        .register_name(&mut stub, name("first"), pid.clone())
        .expect("first registration succeeds");

    let err = global
        .register_name(&mut stub, name("second"), pid.clone())
        .expect_err("second name for the same pid is rejected by default");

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
/// `with_substrate_allowing_multi_name` permits one pid to hold multiple
/// distinct names. Both `whereis_name` and `send` work on either name.
#[test]
fn multi_name_registration_allowed_with_opt_in_constructor() {
    let mut stub = StubSubstrate::new("global@stub");
    let mut global = GlobalHost::with_substrate_allowing_multi_name(&mut stub)
        .expect("stub spawn is infallible");

    let pid = spawn_live(&mut stub);
    global
        .register_name(&mut stub, name("alpha"), pid.clone())
        .expect("first name");
    global
        .register_name(&mut stub, name("beta"), pid.clone())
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

// ---------------------------------------------------------------------------
// Monitor-based cleanup (OTP insert_global_name/6 + del_name/2)
// ---------------------------------------------------------------------------

/// OTP `insert_global_name/6` takes `erlang:monitor(process, Pid, [priority])`
/// for every registration (`global.erl:2226-2232`). A local pid must therefore
/// be monitored by the host, from the host's own pid.
#[test]
fn register_name_monitors_a_local_pid() {
    let mut stub = StubSubstrate::new("global@stub");
    let mut global = host(&mut stub);

    let pid = spawn_live(&mut stub);
    assert!(
        stub.monitor_ref(&pid).is_none(),
        "sanity: no monitor before registration"
    );

    global
        .register_name(&mut stub, name("svc"), pid.clone())
        .expect("register");

    assert!(
        stub.monitor_ref(&pid).is_some(),
        "register_name monitors the local holder (global.erl:2227)"
    );
}

/// Remote pids are monitored too. OTP's `insert_global_name/6` monitors
/// unconditionally -- `Ref = erlang:monitor(process, Pid, [priority])` at
/// `global.erl:2227`, with `save_node_resource_info(node(Pid), Ref)` on the
/// next line specifically for the remote case. Cross-node monitoring is a
/// substrate operation the host consumes through the same `MonitorDown`
/// event, so there is nothing local-only about it.
///
/// It also matters: `is_process_alive` reports a remote pid as alive
/// unconditionally, so without a monitor the duplicate gate would treat a
/// remote registration as permanently held and only an explicit
/// `unregister_name` could ever release it.
#[test]
fn register_name_monitors_a_remote_pid() {
    let mut stub = StubSubstrate::new("global@stub");
    let mut global = host(&mut stub);

    let remote = Pid::new(Atom::known("other@stub"), 99, 0, 1);
    global
        .register_name(&mut stub, name("remote_svc"), remote.clone())
        .expect("register a remote pid");

    let ref_ = stub
        .monitor_ref(&remote)
        .expect("a remote registration takes a monitor, as OTP does");

    // And the DOWN releases it -- the `noconnection` a substrate synthesises
    // when the owning node disconnects reaches the same `del_name/2` path as
    // an ordinary exit.
    global.handle_event(SubstrateEvent::MonitorDown {
        ref_,
        target: MonitorDownTarget::Pid(remote),
        reason: Term::Atom(Atom::known("noconnection")),
    });
    assert_eq!(
        global.registered_count(),
        0,
        "a remote holder's DOWN frees its name, same as a local holder's"
    );
}

/// Registering an already-dead local pid leaves no stale row. A substrate
/// answers `monitor` on a dead pid with an immediate `noproc` DOWN (OTP
/// `bif.c`'s `monitor` BIF, whose `local_process:` label calls
/// `erts_proc_sig_send_monitor_down(..., am_noproc)` when
/// `erts_proc_sig_send_monitor` fails), so the entry is deleted on the
/// driver's next turn rather than lingering in `registered_count` forever.
///
/// `StubSubstrate::monitor` models the rule's bookkeeping half -- a monitor on
/// a target that is already gone records nothing -- but delivers no signals, so
/// the DOWN a real node would send is synthesised here from
/// `noproc_monitor_ref`, the ref the host was handed. What this pins is the
/// host half: the registration is monitored (so a `noproc` has a ref to arrive
/// on), the substrate leaves no unfireable monitor row behind, and the DOWN
/// frees the entry.
#[test]
fn registering_a_dead_local_pid_is_freed_by_the_noproc_down() {
    let mut stub = StubSubstrate::new("global@stub");
    let mut global = host(&mut stub);

    let pid = spawn_live(&mut stub);
    stub.terminate_local(&pid);
    assert!(!stub.is_process_alive(&pid), "sanity: the pid is dead");

    global
        .register_name(&mut stub, name("svc"), pid.clone())
        .expect("registering a dead pid is not an error");
    assert!(
        global.whereis_name(&stub, &name("svc")).is_none(),
        "the read path hides the entry before the DOWN is pumped"
    );

    let ref_ = stub
        .noproc_monitor_ref(&pid)
        .expect("the host took a monitor; the substrate answered noproc on that ref");
    assert_eq!(
        stub.monitor_count(),
        0,
        "a noproc monitor records nothing: no unfireable row survives"
    );
    global.handle_event(SubstrateEvent::MonitorDown {
        ref_,
        target: MonitorDownTarget::Pid(pid),
        reason: Term::Atom(Atom::known("noproc")),
    });

    assert_eq!(
        global.registered_count(),
        0,
        "the noproc DOWN frees the entry; no row survives the drive-loop turn"
    );
    assert!(global.registered_names().is_empty());
}

/// OTP's DOWN handler calls `del_name/2`, which deletes the registration
/// (`global.erl:1652-1656`, `global.erl:2268-2279`). This is the leak fix: a
/// holder that dies without calling `unregister_name` frees its entry, so
/// `registered_count` / `registered_names` stop reporting it.
#[test]
fn monitor_down_deletes_the_registration() {
    let mut stub = StubSubstrate::new("global@stub");
    let mut global = host(&mut stub);

    let pid = spawn_live(&mut stub);
    global
        .register_name(&mut stub, name("svc"), pid.clone())
        .expect("register");
    let ref_ = stub.monitor_ref(&pid).expect("the host monitored the pid");

    // The holder exits without unregistering.
    stub.terminate_local(&pid);
    global.handle_event(monitor_down(ref_, &pid));

    assert_eq!(
        global.registered_count(),
        0,
        "the DOWN deleted the registration, not merely hid it"
    );
    assert!(
        global.registered_names().is_empty(),
        "registered_names no longer reports the dead holder"
    );
}

/// The reverse indexes must go with the registration. If `pid_to_names` kept
/// the row, the duplicate-pid gate would still report the dead holder as
/// registered; if `ref_to_name` kept it, a second DOWN would delete whatever
/// name later took that slot.
#[test]
fn monitor_down_frees_the_duplicate_pid_gate() {
    let mut stub = StubSubstrate::new("global@stub");
    let mut global = host(&mut stub);

    let pid = spawn_live(&mut stub);
    global
        .register_name(&mut stub, name("first"), pid.clone())
        .expect("register");
    let ref_ = stub.monitor_ref(&pid).expect("monitored");

    global.handle_event(monitor_down(ref_.clone(), &pid));

    // Same pid value, now live again in the stub's table (a fresh spawn would
    // get a different id; re-registering the same pid is the sharper test of
    // whether the gate's index row was released).
    global
        .register_name(&mut stub, name("second"), pid.clone())
        .expect("the released pid may take a new name");
    assert_eq!(global.registered_count(), 1);
    assert_eq!(
        global.whereis_name(&stub, &name("second")),
        Some(pid),
        "the new name resolves"
    );

    // A duplicate DOWN for the already-consumed ref must not delete it.
    global.handle_event(monitor_down(
        ref_,
        &Pid::new(Atom::known("global@stub"), 1, 0, 1),
    ));
    assert_eq!(
        global.registered_count(),
        1,
        "a stale DOWN ref deletes nothing (OTP del_name/2 empty-lookup branch)"
    );
}

/// `unregister_name` releases the monitor row, so a DOWN that overtakes it
/// finds nothing to delete -- OTP's `del_name/2` `[]` branch
/// (`global.erl:2276-2278`), and OTP's `delete_global_name2/4` calls
/// `erlang:demonitor(Ref, [flush])` on the way out
/// (`global.erl:2298-2300`), so the substrate-side row goes too.
#[test]
fn down_after_unregister_is_ignored() {
    let mut stub = StubSubstrate::new("global@stub");
    let mut global = host(&mut stub);

    let holder = spawn_live(&mut stub);
    global
        .register_name(&mut stub, name("svc"), holder.clone())
        .expect("register");
    let ref_ = stub.monitor_ref(&holder).expect("monitored");

    global.unregister_name(&mut stub, &name("svc"));
    assert!(
        !stub.is_monitored(&ref_),
        "unregister_name released the substrate-side monitor row too \
         (OTP delete_global_name2/4's demonitor)"
    );
    assert_eq!(
        stub.monitor_count(),
        0,
        "no monitor outlives the registration it was taken for"
    );

    let other = spawn_live(&mut stub);
    global
        .register_name(&mut stub, name("svc"), other.clone())
        .expect("a new holder takes the freed name");

    // The old holder's DOWN arrives late; it must not evict the new holder.
    global.handle_event(monitor_down(ref_, &holder));

    assert_eq!(
        global.whereis_name(&stub, &name("svc")),
        Some(other),
        "a late DOWN for a released ref leaves the new registration alone"
    );
}

/// Overwriting a name whose holder is dead re-points the monitor row at the
/// new holder. The stale ref must no longer resolve to the name, or the dead
/// holder's DOWN would evict the live one.
#[test]
fn overwrite_repoints_the_monitor_row() {
    let mut stub = StubSubstrate::new("global@stub");
    let mut global = host(&mut stub);

    let dead = spawn_live(&mut stub);
    global
        .register_name(&mut stub, name("svc"), dead.clone())
        .expect("register");
    let stale_ref = stub.monitor_ref(&dead).expect("monitored");
    stub.terminate_local(&dead);

    let live = spawn_live(&mut stub);
    global
        .register_name(&mut stub, name("svc"), live.clone())
        .expect("overwrite the stale entry");

    assert!(
        !stub.is_monitored(&stale_ref),
        "the overwrite released the old holder's monitor"
    );
    assert_eq!(
        stub.monitor_refs(&live).len(),
        1,
        "and took exactly one for the new holder"
    );

    global.handle_event(monitor_down(stale_ref, &dead));

    assert_eq!(
        global.whereis_name(&stub, &name("svc")),
        Some(live),
        "the dead holder's DOWN did not evict the live registration"
    );
}

/// Every other `SubstrateEvent` variant is inert: this host runs no protocol
/// of its own (the cluster-wide `global` lock-set is out of scope), so a
/// driver may feed it whatever the mailbox produced.
#[test]
fn non_monitor_events_are_ignored() {
    let mut stub = StubSubstrate::new("global@stub");
    let mut global = host(&mut stub);

    let pid = spawn_live(&mut stub);
    global
        .register_name(&mut stub, name("svc"), pid.clone())
        .expect("register");

    global.handle_event(SubstrateEvent::Message(name("hello")));
    global.handle_event(SubstrateEvent::Cast { msg: name("hello") });
    global.handle_event(SubstrateEvent::Exit {
        from: pid.clone(),
        reason: Term::Atom(Atom::known("killed")),
    });

    assert_eq!(
        global.whereis_name(&stub, &name("svc")),
        Some(pid),
        "unrelated events leave the registry untouched"
    );
}

/// The host owns a real local pid with a subscribed mailbox: that is what the
/// monitors it takes are addressed from, and where their DOWNs land.
#[test]
fn host_owns_a_live_local_pid() {
    let mut stub = StubSubstrate::new("global@stub");
    let mut global = host(&mut stub);

    let self_pid = global.self_pid().clone();
    assert!(stub.is_local_pid(&self_pid), "the host's pid is local");
    assert!(
        stub.is_process_alive(&self_pid),
        "the host's pid has a subscribed mailbox"
    );
    let _mailbox: &mut () = global.mailbox();
}

// ---------------------------------------------------------------------------
// Caller-supplied identity (`with_pid`)
// ---------------------------------------------------------------------------

/// `with_pid` binds the host to the caller's own process rather than minting
/// a new one. A substrate whose `spawn_local` only allocates an identity --
/// no process slot, no mailbox -- would otherwise hand the host a phantom pid
/// that no `DOWN` can ever reach.
#[test]
fn with_pid_binds_the_caller_supplied_identity() {
    let mut stub = StubSubstrate::new("global@stub");
    let caller = spawn_live(&mut stub);
    let live_before = stub.live_count();

    let mut global: GlobalHost<()> = GlobalHost::with_pid(caller.clone(), ());

    assert_eq!(
        global.self_pid(),
        &caller,
        "the host binds the caller's pid, not a fresh one"
    );
    assert_eq!(
        stub.live_count(),
        live_before,
        "with_pid spawns nothing -- that is the whole difference from with_substrate"
    );

    // And the binding is load-bearing, not decorative: the monitors the host
    // takes are addressed *from* the caller's pid, so their DOWNs land in the
    // caller's mailbox. A host that monitored from some other identity would
    // pass every registry assertion and never see a holder die.
    let holder = spawn_live(&mut stub);
    global
        .register_name(&mut stub, name("svc"), holder.clone())
        .expect("register over the caller-supplied identity");
    let ref_ = stub.monitor_ref(&holder).expect("the holder is monitored");
    assert_eq!(
        stub.monitor_watcher(&ref_),
        Some(caller),
        "the monitor's `from` is the caller-supplied pid"
    );
}

/// The monitor bookkeeping does not care which constructor was used: a
/// registration made by a `with_pid` host is deleted by its `MonitorDown`,
/// exactly as OTP's `del_name/2` does (`global.erl:1652-1656`,
/// `global.erl:2268-2279`). Without this, a caller on `with_pid` gets the
/// read-side `where/1` gate and nothing else, and dead registrations
/// accumulate for the host's lifetime.
#[test]
fn with_pid_monitor_down_deletes_the_registration() {
    let mut stub = StubSubstrate::new("global@stub");
    let caller = spawn_live(&mut stub);
    let mut global: GlobalHost<()> = GlobalHost::with_pid(caller, ());

    let holder = spawn_live(&mut stub);
    global
        .register_name(&mut stub, name("svc"), holder.clone())
        .expect("register over the caller-supplied identity");
    let ref_ = stub
        .monitor_ref(&holder)
        .expect("a with_pid host monitors its local holders too");

    // The holder exits without unregistering.
    stub.terminate_local(&holder);
    global.handle_event(monitor_down(ref_, &holder));

    assert_eq!(
        global.registered_count(),
        0,
        "the DOWN deleted the registration on the with_pid path"
    );
    assert!(
        global.registered_names().is_empty(),
        "registered_names no longer reports the dead holder"
    );

    // The reverse-index rows went with it: re-registering the same pid under a
    // new name succeeds, which the duplicate-pid gate would reject if
    // `pid_to_names` had kept its row. (The pid is genuinely dead now, so the
    // read-side `where/1` gate still hides the new entry -- `registered_count`
    // is the raw view that shows it landed.)
    global
        .register_name(&mut stub, name("svc2"), holder)
        .expect("the released pid may take a new name");
    assert_eq!(global.registered_count(), 1);
}

/// The multi-name escape hatch is symmetric across the two construction
/// paths: `with_pid_allowing_multi_name` is to `with_pid` what
/// `with_substrate_allowing_multi_name` is to `with_substrate`
/// (`global.erl:468-482`).
#[test]
fn with_pid_allowing_multi_name_skips_the_dup_gate() {
    let mut stub = StubSubstrate::new("global@stub");
    let caller = spawn_live(&mut stub);
    let mut strict: GlobalHost<()> = GlobalHost::with_pid(caller.clone(), ());
    let mut lenient: GlobalHost<()> = GlobalHost::with_pid_allowing_multi_name(caller, ());

    let pid = spawn_live(&mut stub);
    strict
        .register_name(&mut stub, name("alpha"), pid.clone())
        .expect("first name");
    assert!(
        matches!(
            strict.register_name(&mut stub, name("beta"), pid.clone()),
            Err(GlobalHostError::PidAlreadyRegistered { .. })
        ),
        "with_pid keeps OTP's default global_multi_name_action = error"
    );

    lenient
        .register_name(&mut stub, name("alpha"), pid.clone())
        .expect("first name");
    lenient
        .register_name(&mut stub, name("beta"), pid.clone())
        .expect("second name for the same pid is allowed");
    assert_eq!(lenient.whereis_name(&stub, &name("beta")), Some(pid));
}
