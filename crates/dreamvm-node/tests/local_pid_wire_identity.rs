//! Wire-observed local-pid identity resolution (v0.5 C4c, G1-blocking).
//!
//! # What this proves
//!
//! DREAM's `PidGenerator` mints locally-created pids with node `nonode@nohost`
//! and creation `0`. Once the node has registered with EPMD, a local pid DREAM
//! puts on the wire (the `From` of a cross-node REG_SEND -- the G1
//! PubSub/Presence path) MUST carry the registered node atom + the EPMD-assigned
//! creation, not the boot sentinel, or a real OTP peer mis-routes replies,
//! monitors, and links keyed on the sender pid's node.
//!
//! These tests observe the `From` pid ON THE WIRE at a real erly endpoint:
//!
//! 1. `registered_local_pid_resolves_on_wire` -- DREAM listens (adopts an
//!    EPMD-assigned creation N), an erly initiator connects in, DREAM sends a
//!    REG_SEND whose `From` is a freshly minted local pid, and the erly peer
//!    observes that `From` with node = DREAM's registered name + creation = N
//!    (NOT `nonode@nohost` / `0`).
//! 2. `pre_registration_local_pid_stays_nonode` -- a DREAM node that has NOT
//!    registered (no `listen`) dials an erly acceptor and sends a REG_SEND; the
//!    erly peer observes the `From` unchanged at `nonode@nohost` / `0`, the
//!    correct shape for a non-distributed node (OTP's `erts_this_node` init).
//!
//! Default uses the retained raw registered-send adapter. Selected originates
//! each send at a resident HostOp, claims the owned scheduler batch, and drives
//! the prepared registered-name FIFO before observing the same wire identity.
//!
//! Uses the in-process EPMD daemon (no external `epmd` binary).
//!
//! # OTP reference
//!
//! A modern internal pid stores neither node nor creation; both resolve through
//! the global `erts_this_node` at encode time (`erts/emulator/beam/external.c`
//! `enc_internal_pid` writes `erts_this_node->sysname` / `->creation`;
//! `erl_term.h` `_unchecked_internal_pid_node` -> `erts_this_node`). The node is
//! set by `net_kernel:set_node(Node, Creation)` after `erl_epmd:register_node/3`
//! (`lib/kernel/src/net_kernel.erl`). DREAM mirrors this at the dream->etf encode
//! boundary in `dreamvm-distribution::local_identity`.

use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use dreamvm_atom_table::AtomTable;
#[cfg(feature = "term-heap-kernel-migration")]
use dreamvm_bif_erlang::BifTable;
use dreamvm_node::DreamNode;
#[cfg(feature = "term-heap-kernel-migration")]
use dreamvm_node::PendingDistSendBatch;
#[cfg(feature = "term-heap-kernel-migration")]
use dreamvm_node_substrate::DreamSubstrateTx;
use dreamvm_resources::DistInbox;
#[cfg(feature = "term-heap-kernel-migration")]
use dreamvm_rust_process::RustProcess;
#[cfg(feature = "term-heap-kernel-migration")]
use dreamvm_sched::{RootRustHostConfig, RunResult, Scheduler};
#[cfg(feature = "term-heap-kernel-migration")]
use dreamvm_term::OwnedTerm;
use dreamvm_term::{Pid as DreamPid, Term, VmIdentityDomain};
use erly_erldist_tokio::{
    AcceptOptions, ConnectOptions, DFlags, DistEvent, DistMessage, HandshakeIdentity,
    HandshakeRole, bind, connect,
};
use erly_etf::Term as EtfTerm;
#[cfg(feature = "term-heap-kernel-migration")]
use erly_node_substrate::{NodeSubstrate, SendTarget};
#[cfg(feature = "term-heap-kernel-migration")]
use erly_symbols::Atom as ErlAtom;
use erly_symbols::{NodeName, Pid as ErlPid};

use common::{EpmdGuard, initiator_dflags, initiator_identity};
use dreamvm_test_epmd as common;

const COOKIE: &str = "c4cwirecookie";

#[cfg(feature = "term-heap-kernel-migration")]
struct SelectedSendOrigin;

#[cfg(feature = "term-heap-kernel-migration")]
impl RustProcess for SelectedSendOrigin {
    fn handle_message_owned(&mut self, _message: OwnedTerm) -> Vec<OwnedTerm> {
        Vec::new()
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_send_origin(scheduler: &mut Scheduler) -> (DreamPid, DreamSubstrateTx) {
    let pid = scheduler
        .admit_root_rust_host(
            SelectedSendOrigin,
            RootRustHostConfig::new(
                dreamvm_process::SpawnOpts::default(),
                "wire-identity-send-origin",
            ),
        )
        .expect("selected wire origin must be a resident Rust host");
    let substrate = DreamSubstrateTx::with_self_pid(
        scheduler.host_op_sender(),
        scheduler.arc_pid_gen(),
        scheduler.arc_atom_table(),
        pid.clone(),
    );
    (pid, substrate)
}

/// A DREAM-minted local pid as the `PidGenerator` stamps it: boot sentinel node
/// `nonode@nohost`, creation `0`.
fn local_pid(identity_domain: &VmIdentityDomain, id: u32) -> DreamPid {
    identity_domain.mint_pid(id, 0).expect("valid local pid")
}

/// A DREAM `Term` wrapping a local pid, for nesting in a payload.
#[cfg(not(feature = "term-heap-kernel-migration"))]
fn pid_term(pid: &DreamPid) -> Term {
    Term::pid(pid.clone())
}

/// An interned atom `Term` (interning so the index resolves; `dream_to_etf`
/// reads the name from the index directly per ADR 0004).
#[cfg(not(feature = "term-heap-kernel-migration"))]
fn atom_term(atom_table: &AtomTable, name: &str) -> Term {
    Term::atom_indexed(atom_table.intern(name).expect("intern atom"))
}

/// Poll an erly `DistConnection` until a REG_SEND arrives, returning its `From`
/// pid. Fails the test if none arrives within a short deadline.
async fn recv_reg_send_from(conn: &mut erly_erldist_tokio::DistConnection) -> ErlPid {
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    while std::time::Instant::now() < deadline {
        let events = conn
            .poll_with_timeout(Duration::from_millis(100))
            .await
            .expect("peer poll must not error");
        for event in events {
            if let DistEvent::Message(msg) = event
                && let DistMessage::RegSend { from, .. } = *msg
            {
                return from;
            }
        }
    }
    panic!("expected a REG_SEND to arrive at the erly peer within the deadline");
}

/// Poll an erly `DistConnection` until a REG_SEND arrives, returning its decoded
/// `message` payload term (the ETF body the peer reads off the wire).
async fn recv_reg_send_payload(conn: &mut erly_erldist_tokio::DistConnection) -> EtfTerm {
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    while std::time::Instant::now() < deadline {
        let events = conn
            .poll_with_timeout(Duration::from_millis(100))
            .await
            .expect("peer poll must not error");
        for event in events {
            if let DistEvent::Message(msg) = event
                && let DistMessage::RegSend { message, .. } = *msg
            {
                return message;
            }
        }
    }
    panic!("expected a REG_SEND to arrive at the erly peer within the deadline");
}

/// Assert an ETF pid carries DREAM's registered identity (not the boot sentinel).
fn assert_resolved(pid: &ErlPid, node_name: &str, creation: u32, where_: &str) {
    assert_eq!(
        pid.node().as_str(),
        node_name,
        "{where_}: pid must carry DREAM's registered node on the wire, not nonode@nohost"
    );
    assert_eq!(
        pid.creation(),
        creation,
        "{where_}: pid must carry DREAM's EPMD-assigned creation on the wire, not 0"
    );
}

/// Mandatory OTP-26 dflag set for the erly acceptor side (mirrors the initiator
/// set; both must advertise `SendSender` so DREAM picks a `From`-carrying op).
fn acceptor_dflags() -> DFlags {
    initiator_dflags()
}

/// Route one selected registered-name send through the resident scheduler
/// boundary and drive its exact prepared FIFO head onto the wire.
#[cfg(feature = "term-heap-kernel-migration")]
async fn send_selected_reg(
    node: &mut DreamNode,
    scheduler: &mut Scheduler,
    substrate: &mut DreamSubstrateTx,
    peer: &NodeName,
    name: &str,
    message: EtfTerm,
) {
    substrate
        .send(
            SendTarget::RemoteName {
                node: peer.clone(),
                name: ErlAtom::from_utf8(name.as_bytes()).expect("valid registered name"),
            },
            message,
        )
        .expect("resident substrate retains the selected registered-name send source");

    let mut installed = false;
    for _ in 0..50 {
        let result = scheduler.run_one();
        let batch = PendingDistSendBatch::take_from(scheduler);
        if !batch.is_empty() {
            node.flush_dist_send_batch(batch).await;
            installed = true;
            break;
        }
        if matches!(result, RunResult::Drained) {
            std::thread::yield_now();
        }
    }
    assert!(
        installed,
        "selected resident host source must reach the registered-name send outbox"
    );

    for _ in 0..50 {
        node.drive_scheduler_boot_once(scheduler)
            .await
            .expect("selected prepared registered-name FIFO drive must not error");
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

/// Registered node: a local `From` pid is resolved to the registered node atom
/// + EPMD-assigned creation on the wire.
#[tokio::test]
async fn registered_local_pid_resolves_on_wire() {
    let daemon = EpmdGuard::start();

    #[cfg(not(feature = "term-heap-kernel-migration"))]
    let atom_table = Arc::new(AtomTable::default());
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    let identity_domain = VmIdentityDomain::new();
    #[cfg(feature = "term-heap-kernel-migration")]
    let mut scheduler = Scheduler::new(AtomTable::default(), BifTable::new());
    #[cfg(feature = "term-heap-kernel-migration")]
    let atom_table = scheduler.arc_atom_table();
    #[cfg(feature = "term-heap-kernel-migration")]
    let identity_domain = scheduler.vm_identity_domain().clone();
    let node_name = "dream_c4c@127.0.0.1";

    let mut node = DreamNode::with_epmd_in_domain(
        NodeName::parse(node_name).unwrap(),
        COOKIE,
        atom_table,
        daemon.addr(),
        identity_domain.clone(),
    )
    .expect("valid node name")
    .with_visibility(true);
    node.listen("127.0.0.1:0".parse::<SocketAddr>().unwrap())
        .await
        .expect("listen must succeed");

    let creation = node.node_creation();
    assert_ne!(creation, 0, "node must adopt a non-zero EPMD creation");

    // An erly initiator discovers DREAM via EPMD and connects in.
    let initiator_epmd = daemon.addr();
    let initiator = tokio::spawn(async move {
        let id = initiator_identity("peer_c4c@127.0.0.1");
        let peer = NodeName::parse("dream_c4c@127.0.0.1").unwrap();
        let options = ConnectOptions {
            epmd_address: initiator_epmd,
            ..ConnectOptions::default()
        };
        connect(&id, &peer, COOKIE, &options)
            .await
            .expect("initiator must connect to DREAM")
    });

    let peer_key = node
        .accept_one()
        .await
        .expect("DREAM must accept the inbound peer");
    assert_eq!(peer_key.as_str(), "peer_c4c@127.0.0.1");

    let mut peer_conn = initiator.await.expect("initiator task must not panic");

    // DREAM sends a REG_SEND to a registered name on the peer; the From is a
    // freshly minted local pid (nonode@nohost / 0).
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    let from = local_pid(&identity_domain, 7);
    #[cfg(feature = "term-heap-kernel-migration")]
    let (from, mut selected_send) = selected_send_origin(&mut scheduler);
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    let msg = Term::int(4242);
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    let msg = dreamvm_term::OffHeapTerm::detach(&msg);
    #[cfg(feature = "term-heap-kernel-migration")]
    let msg = EtfTerm::Integer(4242);
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    node.send_reg(&peer_key, "peer_proc", &msg, &from, false, None)
        .await
        .expect("DREAM REG_SEND must flush");
    #[cfg(feature = "term-heap-kernel-migration")]
    send_selected_reg(
        &mut node,
        &mut scheduler,
        &mut selected_send,
        &peer_key,
        "peer_proc",
        msg,
    )
    .await;

    // The erly peer observes the From resolved to DREAM's registered identity.
    let observed = recv_reg_send_from(&mut peer_conn).await;
    assert_eq!(
        observed.node().as_str(),
        node_name,
        "the From pid must carry DREAM's registered node name on the wire, \
         not the nonode@nohost boot sentinel"
    );
    assert_eq!(
        observed.creation(),
        creation,
        "the From pid must carry DREAM's EPMD-assigned creation on the wire, \
         not 0"
    );
    // id/serial are preserved from the minted pid.
    assert_eq!(observed.id(), from.to_erly().id());
    assert_eq!(observed.serial(), from.to_erly().serial());

    let (tx, _rx) = DistInbox::new_in_domain(dreamvm_term::VmIdentityDomain::new());
    let _ = node.poll_all(&tx).await;
    let _ = peer_conn.close().await;
}

/// Registered node: local pids nested in the *payload* -- as a map value (the
/// Phoenix.Presence shape), a list element, and a tuple element -- are each
/// resolved to the registered node + creation on the wire.
///
/// This is the headline use case the fix exists to serve: Phoenix.Presence
/// publishes `{presence, #{Pid => Meta}}` cross-node, so the embedded pid must
/// arrive at the peer carrying DREAM's node, not `nonode@nohost`. It exercises
/// the `resolve()` Map / List / Tuple arms ON THE WIRE, which the scalar-body
/// test above does not reach.
#[tokio::test]
async fn registered_payload_nested_pids_resolve_on_wire() {
    let daemon = EpmdGuard::start();

    #[cfg(not(feature = "term-heap-kernel-migration"))]
    let atom_table = Arc::new(AtomTable::default());
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    let identity_domain = VmIdentityDomain::new();
    #[cfg(feature = "term-heap-kernel-migration")]
    let mut scheduler = Scheduler::new(AtomTable::default(), BifTable::new());
    #[cfg(feature = "term-heap-kernel-migration")]
    let atom_table = scheduler.arc_atom_table();
    #[cfg(feature = "term-heap-kernel-migration")]
    let identity_domain = scheduler.vm_identity_domain().clone();
    let node_name = "dream_c4c_pl@127.0.0.1";

    let mut node = DreamNode::with_epmd_in_domain(
        NodeName::parse(node_name).unwrap(),
        COOKIE,
        Arc::clone(&atom_table),
        daemon.addr(),
        identity_domain.clone(),
    )
    .expect("valid node name")
    .with_visibility(true);
    node.listen("127.0.0.1:0".parse::<SocketAddr>().unwrap())
        .await
        .expect("listen must succeed");
    let creation = node.node_creation();
    assert_ne!(creation, 0, "node must adopt a non-zero EPMD creation");

    let initiator_epmd = daemon.addr();
    let initiator = tokio::spawn(async move {
        let id = initiator_identity("peer_c4c_pl@127.0.0.1");
        let peer = NodeName::parse("dream_c4c_pl@127.0.0.1").unwrap();
        let options = ConnectOptions {
            epmd_address: initiator_epmd,
            ..ConnectOptions::default()
        };
        connect(&id, &peer, COOKIE, &options)
            .await
            .expect("initiator must connect to DREAM")
    });

    let peer_key = node
        .accept_one()
        .await
        .expect("DREAM must accept the inbound peer");
    let mut peer_conn = initiator.await.expect("initiator task must not panic");

    // Payload shaped like Phoenix.Presence's broadcast, with local pids nested
    // three ways: a MAP VALUE (the Presence shape), a LIST element, and a TUPLE
    // element. Each is a freshly minted local pid (nonode@nohost / 0).
    //   {presence, #{<map_pid> => meta}, [<list_pid>], {tag, <tuple_pid>}}
    let map_pid = local_pid(&identity_domain, 21);
    let list_pid = local_pid(&identity_domain, 22);
    let tuple_pid = local_pid(&identity_domain, 23);
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    let payload = Term::tuple(vec![
        atom_term(&atom_table, "presence"),
        Term::map_from_pairs(vec![(atom_term(&atom_table, "k"), pid_term(&map_pid))]),
        Term::cons(pid_term(&list_pid), Term::nil()),
        Term::tuple(vec![atom_term(&atom_table, "tag"), pid_term(&tuple_pid)]),
    ]);
    #[cfg(feature = "term-heap-kernel-migration")]
    let payload = EtfTerm::Tuple(vec![
        EtfTerm::Atom(ErlAtom::from_utf8(b"presence").expect("valid atom")),
        EtfTerm::Map(vec![(
            EtfTerm::Atom(ErlAtom::from_utf8(b"k").expect("valid atom")),
            EtfTerm::Pid(map_pid.to_erly()),
        )]),
        EtfTerm::List {
            elements: vec![EtfTerm::Pid(list_pid.to_erly())],
            tail: Box::new(EtfTerm::Nil),
        },
        EtfTerm::Tuple(vec![
            EtfTerm::Atom(ErlAtom::from_utf8(b"tag").expect("valid atom")),
            EtfTerm::Pid(tuple_pid.to_erly()),
        ]),
    ]);

    #[cfg(not(feature = "term-heap-kernel-migration"))]
    let from = local_pid(&identity_domain, 20);
    #[cfg(feature = "term-heap-kernel-migration")]
    let (from, mut selected_send) = selected_send_origin(&mut scheduler);
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    let payload = dreamvm_term::OffHeapTerm::detach(&payload);
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    node.send_reg(&peer_key, "peer_proc", &payload, &from, false, None)
        .await
        .expect("DREAM REG_SEND must flush");
    #[cfg(feature = "term-heap-kernel-migration")]
    send_selected_reg(
        &mut node,
        &mut scheduler,
        &mut selected_send,
        &peer_key,
        "peer_proc",
        payload,
    )
    .await;

    // Read the payload off the wire and assert every embedded pid resolved.
    let observed = recv_reg_send_payload(&mut peer_conn).await;
    let EtfTerm::Tuple(elems) = &observed else {
        panic!("expected a 4-tuple payload, got {observed:?}");
    };
    assert_eq!(elems.len(), 4);

    // [1] map value pid (the Presence shape).
    let EtfTerm::Map(pairs) = &elems[1] else {
        panic!("expected a map at position 1, got {:?}", elems[1]);
    };
    let EtfTerm::Pid(mp) = &pairs[0].1 else {
        panic!("expected a pid as the map value, got {:?}", pairs[0].1);
    };
    assert_resolved(mp, node_name, creation, "map value");
    assert_eq!(mp.id(), 21);

    // [2] list element pid.
    let EtfTerm::List { elements, .. } = &elems[2] else {
        panic!("expected a list at position 2, got {:?}", elems[2]);
    };
    let EtfTerm::Pid(lp) = &elements[0] else {
        panic!("expected a pid as the list element, got {:?}", elements[0]);
    };
    assert_resolved(lp, node_name, creation, "list element");
    assert_eq!(lp.id(), 22);

    // [3] tuple element pid.
    let EtfTerm::Tuple(inner) = &elems[3] else {
        panic!("expected a tuple at position 3, got {:?}", elems[3]);
    };
    let EtfTerm::Pid(tp) = &inner[1] else {
        panic!("expected a pid as the tuple element, got {:?}", inner[1]);
    };
    assert_resolved(tp, node_name, creation, "tuple element");
    assert_eq!(tp.id(), 23);

    let (tx, _rx) = DistInbox::new_in_domain(dreamvm_term::VmIdentityDomain::new());
    let _ = node.poll_all(&tx).await;
    let _ = peer_conn.close().await;
}

/// Pre-registration node: a local `From` pid stays `nonode@nohost` / `0` on the
/// wire -- the correct non-distributed shape.
#[tokio::test]
async fn pre_registration_local_pid_stays_nonode() {
    let daemon = EpmdGuard::start();

    // An erly acceptor registered with EPMD that DREAM will dial.
    let acceptor_epmd = daemon.addr();
    let acceptor = tokio::spawn(async move {
        let id = HandshakeIdentity::new(
            NodeName::parse("erlyacc_c4c@127.0.0.1").unwrap(),
            1,
            HandshakeRole::Acceptor,
            acceptor_dflags(),
        );
        let options = AcceptOptions {
            epmd_address: acceptor_epmd,
            ..AcceptOptions::default()
        };
        let mut listener = bind(&id, COOKIE, "127.0.0.1:0".parse().unwrap(), options)
            .await
            .expect("erly acceptor bind + EPMD register must succeed");
        listener
            .accept()
            .await
            .expect("erly acceptor must complete the handshake")
    });

    // Give the acceptor a moment to register with EPMD before DREAM dials.
    tokio::time::sleep(Duration::from_millis(100)).await;

    #[cfg(not(feature = "term-heap-kernel-migration"))]
    let atom_table = Arc::new(AtomTable::default());
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    let identity_domain = VmIdentityDomain::new();
    #[cfg(feature = "term-heap-kernel-migration")]
    let mut scheduler = Scheduler::new(AtomTable::default(), BifTable::new());
    #[cfg(feature = "term-heap-kernel-migration")]
    let atom_table = scheduler.arc_atom_table();
    #[cfg(feature = "term-heap-kernel-migration")]
    let identity_domain = scheduler.vm_identity_domain().clone();
    // DREAM does NOT listen -- it is a non-distributed (client-only) node, so it
    // has no registered identity and `local_identity()` is None.
    let mut node = DreamNode::with_epmd_in_domain(
        NodeName::parse("dream_unreg_c4c@127.0.0.1").unwrap(),
        COOKIE,
        atom_table,
        daemon.addr(),
        identity_domain.clone(),
    )
    .expect("valid node name");
    assert_eq!(
        node.node_creation(),
        0,
        "an unregistered node reports creation 0"
    );

    let peer = NodeName::parse("erlyacc_c4c@127.0.0.1").unwrap();
    node.connect(&peer)
        .await
        .expect("DREAM must dial the erly acceptor");

    let mut peer_conn = acceptor.await.expect("acceptor task must not panic");

    #[cfg(not(feature = "term-heap-kernel-migration"))]
    let from = local_pid(&identity_domain, 11);
    #[cfg(feature = "term-heap-kernel-migration")]
    let (from, mut selected_send) = selected_send_origin(&mut scheduler);
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    let msg = Term::int(99);
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    let msg = dreamvm_term::OffHeapTerm::detach(&msg);
    #[cfg(feature = "term-heap-kernel-migration")]
    let msg = EtfTerm::Integer(99);
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    node.send_reg(&peer, "peer_proc", &msg, &from, false, None)
        .await
        .expect("DREAM REG_SEND must flush");
    #[cfg(feature = "term-heap-kernel-migration")]
    send_selected_reg(
        &mut node,
        &mut scheduler,
        &mut selected_send,
        &peer,
        "peer_proc",
        msg,
    )
    .await;

    let observed = recv_reg_send_from(&mut peer_conn).await;
    assert_eq!(
        observed.node().as_str(),
        "nonode@nohost",
        "an unregistered node must leave a local From pid at the boot sentinel"
    );
    assert_eq!(
        observed.creation(),
        0,
        "an unregistered node must leave a local From pid at creation 0"
    );

    let _ = peer_conn.close().await;
}
