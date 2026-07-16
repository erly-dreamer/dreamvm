//! Unit tests for `DreamSubstrateTx` and its `HostOp` values.
//!
//! These stay at the transmitter boundary: one operation in, one typed effect
//! out. Reply-shape assertions are anchored to OTP `gen.erl:240-282`:
//!
//! - local path: caller does `receive {Mref, Reply}` -> reply is `{Mref, Reply}`
//! - alias path (OTP 24+): caller does `receive {[alias | Mref], Reply}` ->
//!   reply is `{[alias | Mref], Reply}`

use std::sync::Arc;
use std::sync::mpsc;

use dreamvm_atom_table::AtomTable;
use dreamvm_process::PidGenerator;
use dreamvm_term::{OffHeapTerm, ReprView, Term as DreamTerm};
use erly_etf::Term as EtfTerm;
use erly_node_substrate::{
    GenCallEnvelope, GenCallTag, LinkTarget, NodeSubstrate, SendTarget, SpawnOptions,
};
use erly_symbols::{Atom, MonitorTarget, Pid, Ref};

use crate::{DreamSubstrateTx, HostMonitorTarget, HostOp, HostOpSender, SendDest, SubstrateError};

// ---------------------------------------------------------------------------
// fixtures
// ---------------------------------------------------------------------------

const NODE: &str = "dream@host";

fn atom(s: &str) -> Atom {
    Atom::from_utf8(s.as_bytes()).expect("valid atom")
}

fn off(term: DreamTerm) -> OffHeapTerm {
    OffHeapTerm::detach(&term)
}

fn test_pid(id: u32) -> Pid {
    Pid::new(atom(NODE), id, 0, 0)
}

fn test_ref(id: u32) -> Ref {
    Ref::new(atom(NODE), 0, &[id, 0, 0]).expect("valid ref")
}

/// A substrate wired to a fresh channel; returns the Tx + the drain-side
/// receiver so a test can assert on what was pushed.
fn substrate() -> (DreamSubstrateTx, mpsc::Receiver<HostOp>) {
    let (tx, rx) = mpsc::channel();
    let pid_gen = Arc::new(PidGenerator::new(atom(NODE)));
    let atom_table = Arc::new(AtomTable::new(1024));
    (
        DreamSubstrateTx::new(HostOpSender::without_wake(tx), pid_gen, atom_table),
        rx,
    )
}

// ---------------------------------------------------------------------------
// reply_gen_call -- the crux
// ---------------------------------------------------------------------------

#[test]
fn reply_gen_call_mref_builds_two_tuple_with_bare_ref() {
    // OTP local path: `receive {Mref, Reply}`. The reply term is the 2-tuple
    // `{Mref, Reply}` with the bare reference as the first element.
    let (mut sub, rx) = substrate();
    let caller = test_pid(7);
    let mref = test_ref(42);
    let envelope = GenCallEnvelope {
        from_pid: caller.clone(),
        tag: GenCallTag::Mref(mref.clone()),
        request: EtfTerm::Atom(atom("ignored")),
    };

    sub.reply_gen_call(&envelope, EtfTerm::Atom(atom("pong")))
        .expect("reply queues");

    let op = rx.try_recv().expect("a HostOp was pushed");
    let (from, to, msg) = match op {
        HostOp::Reply { from, to, msg } => (from, to, msg),
        other => panic!("expected HostOp::Reply, got {other:?}"),
    };
    assert_eq!(from, test_pid(0), "reply retains the host sender pid");
    assert_eq!(to, caller, "reply targets the caller pid");

    // {Mref, pong} -- match by reference; `Term` is `Drop`, so its `Repr`
    // cannot be moved out of (the canonical `match &term.0` destructure).
    let elems = match msg.view() {
        ReprView::Tuple(e) => e,
        other => panic!("expected a 2-tuple reply, got {other:?}"),
    };
    assert_eq!(elems.len(), 2, "reply is a 2-tuple");
    match elems[0].view() {
        ReprView::Ref(r) => assert_eq!(r.inner(), &mref, "first element is the bare Mref"),
        other => panic!("expected a bare Ref tag, got {other:?}"),
    }
    assert!(
        matches!(elems[1].view(), ReprView::Atom(_)),
        "second element is the converted reply"
    );
}

#[test]
fn reply_gen_call_local_alias_routes_to_the_alias_ref() {
    // OTP 24+ path: `receive {[alias | Mref], Reply}`. The reply term is the
    // 2-tuple whose first element is the improper list `[alias | Mref]`, not
    // the bare ref -- the caller pattern-matches the whole cons.
    //
    // A local alias tag routes to the alias ref, not the caller pid:
    // OTP `gen:reply` does `Alias ! {Tag, Reply}` regardless of caller locality,
    // so the reply must go through the alias registry (a live pid alias -> its
    // owner; a channel alias -> the off-VM caller's channel; unregistered ->
    // drop) rather than shortcutting to the caller's mailbox.
    let (mut sub, rx) = substrate();
    let caller = test_pid(9);
    let mref = test_ref(99);
    let envelope = GenCallEnvelope {
        from_pid: caller.clone(),
        tag: GenCallTag::Alias(mref.clone()),
        request: EtfTerm::Nil,
    };

    sub.reply_gen_call(&envelope, EtfTerm::SmallInteger(5))
        .expect("reply queues");

    let msg = match rx.try_recv().expect("a HostOp was pushed") {
        HostOp::Send {
            dest: SendDest::LocalAliasRef { alias_ref },
            msg,
            ..
        } => {
            assert_eq!(alias_ref, mref, "routes to the local alias ref");
            msg
        }
        other => panic!("expected HostOp::Send to a LocalAliasRef, got {other:?}"),
    };

    let elems = match msg.view() {
        ReprView::Tuple(e) => e,
        other => panic!("expected a 2-tuple reply, got {other:?}"),
    };
    assert_eq!(elems.len(), 2);

    // First element: [alias | Mref] -- an improper Cons(alias_atom, Mref).
    let (head, tail) = match elems[0].view() {
        ReprView::Cons(cell_h, cell_t) => (cell_h, cell_t),
        other => panic!("expected an improper-list (Cons) tag, got {other:?}"),
    };
    match head.view() {
        ReprView::Atom(a) => {
            assert_eq!(a.atom().as_str(), "alias", "cons head is the 'alias' atom")
        }
        other => panic!("expected the 'alias' atom as cons head, got {other:?}"),
    }
    match tail.view() {
        ReprView::Ref(r) => assert_eq!(r.inner(), &mref, "cons tail is the Mref"),
        other => panic!("expected the Mref as cons tail, got {other:?}"),
    }

    // Second element: the converted reply (the integer 5).
    assert!(
        matches!(elems[1].view(), ReprView::Int(5)),
        "second element is the converted reply"
    );
}

#[test]
fn direct_reply_term_preserves_the_complete_multi_call_alias_tag() {
    let (mut sub, rx) = substrate();
    let caller = test_pid(9);
    let alias = test_ref(99);
    let monitor = test_ref(100);
    let alias_tag = DreamTerm::cons(
        DreamTerm::atom(Atom::known("alias")),
        DreamTerm::reference(dreamvm_term::Ref::new(alias.clone())),
    );
    let full_tag = DreamTerm::cons(
        alias_tag,
        DreamTerm::reference(dreamvm_term::Ref::new(monitor)),
    );
    let from = DreamTerm::tuple2(
        DreamTerm::pid(dreamvm_term::Pid::new(caller)),
        full_tag.clone(),
    );
    let reply_to =
        dreamvm_messaging::runtime::reply_to_from_wire(&from).expect("multi_call reply tag parses");

    sub.reply_term(reply_to, DreamTerm::from(42_i64))
        .expect("direct DREAM-term reply queues");

    let msg = match rx.try_recv().expect("a HostOp was pushed") {
        HostOp::Send {
            dest: SendDest::LocalAliasRef { alias_ref },
            msg,
            ..
        } => {
            assert_eq!(alias_ref, alias, "the nested alias is the reply target");
            msg
        }
        other => panic!("expected HostOp::Send to a LocalAliasRef, got {other:?}"),
    };
    let ReprView::Tuple(elements) = msg.view() else {
        panic!("expected a two-tuple reply, got {:?}", msg.view());
    };
    assert_eq!(
        elements[0], full_tag,
        "the complete nested tag must survive"
    );
    assert!(matches!(elements[1].view(), ReprView::Int(42)));
}

/// A pid on a different node -- a remote `'$gen_call'` caller (e.g. an OTP
/// peer's `net_adm:ping` reaching the native `net_kernel` host over dist).
fn remote_pid(id: u32) -> Pid {
    Pid::new(atom("peer@host"), id, 0, 0)
}

/// A ref minted on a different node -- the alias an OTP 24+ remote `gen:call`
/// registers; `ref.node()` names the peer the reply dials.
fn remote_ref(id: u32) -> Ref {
    Ref::new(atom("peer@host"), 0, &[id, 0, 0]).expect("valid ref")
}

#[test]
fn reply_gen_call_remote_alias_routes_over_dist_as_alias_send() {
    // A remote caller cannot be answered with a local mailbox enqueue: the
    // reply must ride dist back. For an OTP 24+ alias tag, that is a
    // DOP_ALIAS_SEND to the Mref alias on the caller's node (OTP gen:reply/2).
    // Without this, an inbound `net_adm:ping` to the native net_kernel host
    // hangs forever (the bug this lane fixes).
    let (mut sub, rx) = substrate();
    let mref = remote_ref(42);
    let envelope = GenCallEnvelope {
        from_pid: remote_pid(7),
        tag: GenCallTag::Alias(mref.clone()),
        request: EtfTerm::Tuple(vec![
            EtfTerm::Atom(atom("is_auth")),
            EtfTerm::Atom(atom("n")),
        ]),
    };

    sub.reply_gen_call(&envelope, EtfTerm::Atom(atom("yes")))
        .expect("reply queues");

    match rx.try_recv().expect("a HostOp was pushed") {
        HostOp::Send {
            dest:
                SendDest::AliasRef {
                    peer_node,
                    alias_ref,
                },
            ..
        } => {
            assert_eq!(
                peer_node,
                atom("peer@host"),
                "alias send targets the peer node"
            );
            assert_eq!(alias_ref, mref, "alias is the gen:call Mref");
        }
        other => panic!("expected HostOp::Send AliasRef for a remote alias caller, got {other:?}"),
    }
}

#[test]
fn reply_gen_call_remote_mref_routes_over_dist_as_remote_pid_send() {
    // A remote caller with a bare-Mref tag (the pre-alias gen:call shape) gets
    // a DOP_SEND to the caller pid carrying `{Mref, Reply}` (OTP gen:reply/2's
    // `To ! {Tag, Reply}`).
    let (mut sub, rx) = substrate();
    let caller = remote_pid(9);
    let envelope = GenCallEnvelope {
        from_pid: caller.clone(),
        tag: GenCallTag::Mref(remote_ref(99)),
        request: EtfTerm::Atom(atom("nodename")),
    };

    sub.reply_gen_call(&envelope, EtfTerm::Atom(atom("dream@host")))
        .expect("reply queues");

    match rx.try_recv().expect("a HostOp was pushed") {
        HostOp::Send {
            dest: SendDest::RemotePid(p),
            ..
        } => assert_eq!(
            p, caller,
            "remote-mref reply targets the caller pid over dist"
        ),
        other => panic!("expected HostOp::Send RemotePid for a remote mref caller, got {other:?}"),
    }
}

// ---------------------------------------------------------------------------
// the channel push contract
// ---------------------------------------------------------------------------

#[test]
fn send_pushes_local_pid_dest() {
    let (mut sub, rx) = substrate();
    let target = test_pid(3);
    sub.send(
        SendTarget::LocalPid(target.clone()),
        EtfTerm::Atom(atom("hi")),
    )
    .expect("send queues");
    match rx.try_recv().expect("pushed") {
        HostOp::Send {
            dest: SendDest::LocalPid(p),
            ..
        } => assert_eq!(p, target),
        other => panic!("expected HostOp::Send LocalPid, got {other:?}"),
    }
}

#[test]
fn send_carries_the_host_self_pid_as_from() {
    // The I/O host replies `{io_reply, ...}` via a send, so
    // `HostOp::Send` must carry the host's own pid as the dist `From`. The Tx
    // records the host's self-pid on its first `spawn_local` (what
    // `IoHost::with_substrate` does) and stamps every subsequent `send` with it.
    let (mut sub, rx) = substrate();
    let (self_pid, _mailbox) = sub
        .spawn_local(SpawnOptions::default())
        .expect("host spawns its self-pid");

    sub.send(
        SendTarget::RemotePid(test_pid(99)),
        EtfTerm::Atom(atom("io_reply")),
    )
    .expect("send queues");

    // spawn_local pushed no HostOp (the slot wiring is the drive task's job);
    // the send is the only queued op.
    match rx.try_recv().expect("send pushed a HostOp") {
        HostOp::Send { from, .. } => assert_eq!(
            from, self_pid,
            "HostOp::Send must carry the host's own pid as the dist From"
        ),
        other => panic!("expected HostOp::Send, got {other:?}"),
    }
}

#[test]
fn exit_carries_the_host_self_pid_as_from() {
    let (mut sub, rx) = substrate();
    let (self_pid, _mailbox) = sub
        .spawn_local(SpawnOptions::default())
        .expect("host spawns its self-pid");
    let target = test_pid(99);

    sub.exit(target.clone(), EtfTerm::Atom(atom("shutdown")))
        .expect("exit queues");

    match rx.try_recv().expect("exit pushed a HostOp") {
        HostOp::Exit { from, to, .. } => {
            assert_eq!(from, self_pid, "exit signals retain their real sender");
            assert_eq!(to, target);
        }
        other => panic!("expected HostOp::Exit, got {other:?}"),
    }
}

#[test]
fn spawn_local_named_pushes_register_and_resolves_via_whereis() {
    let (mut sub, rx) = substrate();
    let name = atom("file_server_2");
    let (pid, _mailbox) = sub
        .spawn_local_named(name.clone(), SpawnOptions::default())
        .expect("spawn_local_named queues");

    // The register effect is queued for the scheduler drain.
    match rx.try_recv().expect("pushed") {
        HostOp::Register { name: n, pid: p } => {
            assert_eq!(n, name);
            assert_eq!(p, pid);
        }
        other => panic!("expected HostOp::Register, got {other:?}"),
    }

    // And whereis answers it from the push-only snapshot.
    assert_eq!(sub.whereis(&name), Some(pid));
    assert_eq!(sub.whereis(&atom("nonexistent")), None);
}

#[test]
fn register_then_unregister_updates_snapshot_and_channel() {
    let (mut sub, rx) = substrate();
    let name = atom("widget");
    let pid = test_pid(11);

    sub.register(name.clone(), pid.clone()).expect("register");
    assert_eq!(sub.whereis(&name), Some(pid.clone()));
    assert!(matches!(rx.try_recv(), Ok(HostOp::Register { .. })));

    sub.unregister(name.clone()).expect("unregister");
    assert_eq!(sub.whereis(&name), None);
    assert!(matches!(rx.try_recv(), Ok(HostOp::Unregister { .. })));
}

#[test]
fn monitor_mints_ref_and_queues_bookkeeping() {
    let (mut sub, rx) = substrate();
    let from = test_pid(1);
    let target = test_pid(2);
    let ref_ = sub
        .monitor(from.clone(), MonitorTarget::Pid(target.clone()))
        .expect("monitor");

    match rx.try_recv().expect("pushed") {
        HostOp::Monitor {
            from: f,
            target: HostMonitorTarget::Pid(t),
            ref_: r,
            deferred: false,
            ack: None,
        } => {
            assert_eq!(f, from);
            assert_eq!(t, target);
            assert_eq!(
                r, ref_,
                "the queued ref matches the one returned to the host"
            );
        }
        other => panic!("expected HostOp::Monitor, got {other:?}"),
    }
}

#[test]
fn link_flattens_target_to_pid() {
    let (mut sub, rx) = substrate();
    let from = test_pid(1);
    let to = test_pid(2);
    sub.link(from.clone(), LinkTarget::RemotePid(to.clone()))
        .expect("link");
    match rx.try_recv().expect("pushed") {
        HostOp::Link {
            from: f,
            to: t,
            deferred: false,
            ack: None,
        } => {
            assert_eq!(f, from);
            assert_eq!(t, to);
        }
        other => panic!("expected HostOp::Link, got {other:?}"),
    }
}

#[test]
fn terminate_local_drops_name_and_queues_teardown() {
    let (mut sub, rx) = substrate();
    let name = atom("ephemeral");
    let (pid, _mb) = sub
        .spawn_local_named(name.clone(), SpawnOptions::default())
        .expect("spawn");
    let _ = rx.try_recv(); // drain the Register

    sub.terminate_local(&pid);
    assert_eq!(sub.whereis(&name), None, "name dropped from snapshot");
    match rx.try_recv().expect("pushed") {
        HostOp::TerminateLocal { pid: p, reason } => {
            assert_eq!(p, pid);
            assert_eq!(
                reason, None,
                "the trait-driven terminate_local is an orderly Normal teardown"
            );
        }
        other => panic!("expected HostOp::TerminateLocal, got {other:?}"),
    }
}

#[test]
fn closed_channel_surfaces_channel_closed_error() {
    let (mut sub, rx) = substrate();
    drop(rx); // the scheduler drain went away
    let err = sub
        .send(SendTarget::LocalPid(test_pid(1)), EtfTerm::Nil)
        .expect_err("a closed channel must fail loud, not silently drop");
    assert!(matches!(err, SubstrateError::ChannelClosed));
}

// ---------------------------------------------------------------------------
// read / alloc ops answer from snapshots (no channel traffic)
// ---------------------------------------------------------------------------

#[test]
fn local_pid_and_ref_are_unique_and_node_scoped() {
    let (mut sub, _rx) = substrate();
    let p1 = sub.local_pid();
    let p2 = sub.local_pid();
    assert_ne!(p1, p2, "successive local pids are unique");
    assert_eq!(p1.node().as_str(), NODE, "pid carries the node");

    let r1 = sub.local_ref();
    let r2 = sub.local_ref();
    assert_ne!(r1, r2, "successive local refs are unique");
    assert_eq!(r1.node().as_str(), NODE, "ref carries the node");
}

#[test]
fn is_local_pid_compares_node_and_creation() {
    let (sub, _rx) = substrate();
    assert!(sub.is_local_pid(&test_pid(1)), "same-node pid is local");
    let remote = Pid::new(atom("other@host"), 1, 0, 0);
    assert!(
        !sub.is_local_pid(&remote),
        "different-node pid is not local"
    );
    // Same node name but a different creation: a stale pid from a prior
    // incarnation. OTP keys node identity on `(sysname, creation)`, so this is
    // not local even though the node atom matches.
    let stale = Pid::new(atom(NODE), 1, 0, 1);
    assert!(
        !sub.is_local_pid(&stale),
        "same-node pid with a different creation is a prior incarnation, not local"
    );
}

#[test]
fn is_process_alive_reports_remote_as_live() {
    // The owning node is authoritative for a remote pid (global:where/1
    // contract): the substrate does not claim a remote process is dead.
    let (sub, _rx) = substrate();
    let remote = Pid::new(atom("other@host"), 1, 0, 0);
    assert!(sub.is_process_alive(&remote));
}

// ---------------------------------------------------------------------------
// HostOp value behavior
// ---------------------------------------------------------------------------

#[test]
fn host_op_variants_are_clone_and_eq() {
    // The scheduler consumes these by value. Keep the enum cloneable and
    // comparable so its routing contract remains easy to test.
    let reply = HostOp::Reply {
        from: test_pid(2),
        to: test_pid(1),
        msg: off(DreamTerm::atom_indexed(dreamvm_term::AtomIndex::pack(
            atom("ok"),
            0,
            0,
        ))),
    };
    assert_eq!(reply.clone(), reply);

    let send = HostOp::Send {
        from: test_pid(5),
        dest: SendDest::RemoteName {
            node: atom("n@h"),
            name: atom("svc"),
        },
        msg: off(DreamTerm::nil()),
    };
    assert_eq!(send.clone(), send);
    assert_ne!(reply, send);
}
