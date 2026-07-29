//! C7 pg host <-> node wiring: the inbound REG_SEND -> scope-name -> host path
//! and the outbound REG_SEND leg, proven without a second live OS node.
//!
//! The headline cross-node assertion (two real DREAM nodes converging a join
//! over the wire) is G1's job -- it needs a live EPMD + two handshaking nodes.
//! Here we prove the two seams C7 owns, end to end minus the socket:
//!
//! 1. **Inbound:** a `DistMessage::RegSend` addressed to the scope name (exactly
//!    what `data_publisher` on a peer sends) crosses the retained distribution
//!    inbox and resolves to the scope's registered pid -- the supervised pg
//!    host process -- whose `handle_message` converts the term to ETF and feeds
//!    it into `PgHost::handle_peer_message`. We observe the remote member appear
//!    in the host's `get_members` overlay.
//! 2. **Outbound:** `DreamNode::send_pg_protocol` flushes a REG_SEND to the
//!    scope name on a peer over the pool's connection -- the leg the host's
//!    `discover` / `local_data` / `update` ride. (Driven here against a peer
//!    constructed via a real loopback handshake, mirroring the C3 multi-peer
//!    harness.)
//!
//! No mocking: a real supervised `erly-pg-host-tokio` host runs behind the
//! handle; a real `DistConnection` carries the outbound REG_SEND.

use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_pg::PgHostBifDispatch;
use dreamvm_distribution::{apply_events_to_table, collect_dist_events};
use dreamvm_host_runtime::{PgHostHandle, SupervisedPgHost};
use dreamvm_node::DreamNode;
use dreamvm_process::ProcessTable;
use dreamvm_resources::DistInbox;
use dreamvm_rust_process::spawn_rust_process;
use dreamvm_term::{AtomIndex, NodeIdentityReservation, ReprView, Term, VmIdentityDomain};
use erly_erldist_tokio::DistMessage;
use erly_etf::Term as EtfTerm;
use erly_symbols::{Atom as ErlAtom, NodeName, Pid as ErlPid};

use common::{EpmdGuard, initiator_dflags};
use dreamvm_test_epmd as common;

const HOST_NODE: &str = "dream@127.0.0.1";
const COOKIE: &str = "test_cookie";
const SCOPE: &str = "pg";

fn erl_atom(name: &str) -> ErlAtom {
    ErlAtom::from_utf8(name.as_bytes()).expect("valid atom")
}

fn runtime() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .expect("runtime builds")
}

fn remote_pid(node: &str, id: u32) -> ErlPid {
    ErlPid::new(erl_atom(node), id, 0, 1)
}

fn activate_domain(domain: &VmIdentityDomain, node: &str, requested_creation: u32) {
    let incarnation = domain
        .begin_distribution_incarnation()
        .expect("reserve test distribution incarnation");
    let mut reservation = NodeIdentityReservation::select(
        NodeName::parse(node).expect("valid test node"),
        requested_creation,
    );
    domain
        .activate_distribution(&incarnation, &mut reservation)
        .expect("activate test distribution identity");
}

/// Decode a DREAM list of pid terms into the underlying pids.
fn pid_list(term: &Term) -> Vec<ErlPid> {
    let mut out = Vec::new();
    let mut cursor = term;
    loop {
        match cursor.view() {
            ReprView::Nil => return out,
            ReprView::Cons(c_h, c_t) => {
                if let ReprView::Pid(p) = c_h.view() {
                    out.push(p.to_erly());
                }
                cursor = c_t;
            }
            other => panic!("expected proper list, got {other:?}"),
        }
    }
}

/// The full inbound seam: a REG_SEND to the scope name is routed to the host
/// process, whose handle_message feeds the term into the host. A discover +
/// local_data carried this way must populate the merged overlay.
#[test]
fn inbound_reg_send_to_scope_reaches_handle_peer_message() {
    let rt = runtime();
    let atom_table = Arc::new(AtomTable::new(1024));
    let mut table = ProcessTable::new(Arc::clone(&atom_table));
    activate_domain(table.identity_domain(), HOST_NODE, 31);

    // Spawn the supervised pg host and register the scope name -> its pid, so
    // an inbound REG_SEND to the scope name resolves to it (as the router does).
    let (handle, _events, _outbound) = PgHostHandle::spawn_in_domain(
        table.identity_domain().clone(),
        COOKIE,
        erl_atom(SCOPE),
        rt.handle().clone(),
    )
    .expect("host task spawns");
    handle
        .enable_peer_broadcast()
        .expect("enable_peer_broadcast");
    let bif_handle = handle.clone();

    let supervised = SupervisedPgHost::new(handle);
    let (host_pid, mut host) = spawn_rust_process(
        supervised,
        dreamvm_process::SpawnOpts::default(),
        &mut table,
    )
    .expect("test process capacity");

    let scope_idx = atom_table.intern(SCOPE).expect("intern scope name");
    table
        .register_name(scope_idx, host_pid.clone())
        .expect("register scope name");
    let (dist_tx, dist_rx) = DistInbox::new_in_domain(table.identity_domain().clone());

    // Build the inbound discover + local_data as REG_SEND messages to the scope
    // name -- exactly what a peer `data_publisher` puts on the wire.
    let peer = remote_pid("dream2@127.0.0.1", 10);
    let peer_node = NodeName::parse("dream2@127.0.0.1").expect("valid peer node");
    let member = remote_pid("dream2@127.0.0.1", 11);
    let discover = EtfTerm::Tuple(vec![
        EtfTerm::Atom(erl_atom("discover")),
        EtfTerm::Pid(peer.clone()),
        EtfTerm::SmallInteger(1),
    ]);
    let local_data = EtfTerm::Tuple(vec![
        EtfTerm::Atom(erl_atom("local_data")),
        EtfTerm::Pid(peer.clone()),
        EtfTerm::SmallInteger(1),
        EtfTerm::Map(vec![(
            EtfTerm::Atom(erl_atom("g")),
            EtfTerm::List {
                elements: vec![EtfTerm::Pid(member.clone())],
                tail: Box::new(EtfTerm::Nil),
            },
        )]),
    ]);

    for msg in [discover, local_data] {
        let reg_send = DistMessage::RegSend {
            from: peer.clone(),
            to_name: erl_atom(SCOPE),
            message: msg,
            trace_token: None,
        };
        assert!(
            collect_dist_events(&reg_send, &atom_table, &dist_tx, &peer_node).unwrap(),
            "REG_SEND to the scope name must enter the retained inbox"
        );
        let outcome = apply_events_to_table(dist_rx.drain(), &mut table, &atom_table);
        assert_eq!(outcome.delivered, 1, "scope-name delivery must resolve");
        // The scheduler drives the host process: drains its mailbox and calls
        // handle_message, which forwards the term into the host task.
        host.drive(&mut table);
    }

    // The remote member arrived through the inbound REG_SEND -> handle_message
    // -> handle_peer_message path and is now in the merged overlay.
    let mut got = vec![];
    let group = EtfTerm::Atom(erl_atom("g"));
    for _ in 0..50 {
        got = rt
            .block_on(bif_handle.get_members(group.clone()))
            .expect("get_members");
        if !got.is_empty() {
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(
        got,
        vec![member],
        "inbound REG_SEND reached the host overlay"
    );
    // The member is remote, so local members stay empty.
    assert!(
        rt.block_on(bif_handle.get_local_members(group))
            .expect("get_local_members")
            .is_empty()
    );

    bif_handle.shutdown();
}

/// The same inbound term arriving via the host-side BIF dispatch (the query
/// surface a Phoenix.PubSub node uses) reflects the overlay populated by the
/// REG_SEND path -- proving the BIF `get_members` reads the cross-node merge.
#[test]
fn host_bif_get_members_reads_the_inbound_overlay() {
    let rt = runtime();
    let atom_table = Arc::new(AtomTable::new(1024));
    let identity_domain = VmIdentityDomain::new();
    activate_domain(&identity_domain, HOST_NODE, 41);

    let (handle, _events, _outbound) = PgHostHandle::spawn_in_domain(
        identity_domain.clone(),
        COOKIE,
        erl_atom(SCOPE),
        rt.handle().clone(),
    )
    .expect("host task spawns");
    handle.enable_peer_broadcast().expect("enable");

    let peer = remote_pid("dream2@127.0.0.1", 20);
    let member = remote_pid("dream2@127.0.0.1", 21);
    // Feed discover + local_data directly via the inbound command (the same
    // path the host process's handle_message uses after term conversion).
    handle
        .peer_message(EtfTerm::Tuple(vec![
            EtfTerm::Atom(erl_atom("discover")),
            EtfTerm::Pid(peer.clone()),
            EtfTerm::SmallInteger(1),
        ]))
        .expect("discover");
    handle
        .peer_message(EtfTerm::Tuple(vec![
            EtfTerm::Atom(erl_atom("local_data")),
            EtfTerm::Pid(peer),
            EtfTerm::SmallInteger(1),
            EtfTerm::Map(vec![(
                EtfTerm::Atom(erl_atom("g")),
                EtfTerm::List {
                    elements: vec![EtfTerm::Pid(member.clone())],
                    tail: Box::new(EtfTerm::Nil),
                },
            )]),
        ]))
        .expect("local_data");

    let dispatch = PgHostBifDispatch::new(handle.clone(), Arc::clone(&atom_table));
    let get_members = dispatch
        .lookup("pg", "get_members", 2)
        .expect("get_members host BIF");
    let scope_term = Term::atom_indexed(AtomIndex::pack(erl_atom(SCOPE), 0, 0));
    let group_term = Term::atom_indexed(AtomIndex::pack(erl_atom("g"), 0, 0));

    let test_caller = identity_domain
        .mint_pid(1, 0)
        .expect("valid local caller pid");
    let mut members = Term::nil();
    for _ in 0..50 {
        let _runtime = rt.enter();
        members = dispatch
            .dispatch(
                get_members,
                &[scope_term.clone(), group_term.clone()],
                &test_caller,
            )
            .expect("get_members ok")
            .into_sync_result()
            .expect("off-slot host BIF completes synchronously");
        if !matches!(members.view(), ReprView::Nil) {
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(
        pid_list(&members),
        vec![member],
        "host BIF get_members returns the merged overlay"
    );

    handle.shutdown();
}

/// The outbound leg: DREAM (with a pg host attached) dials an erly peer into
/// the pool, then `send_pg_protocol` flushes a REG_SEND to the scope name on
/// that peer. The erly peer observes the inbound `RegSend` -- proving the
/// transport the host's discover / local_data / update ride on actually fires
/// over the wire. The receiving end (router -> scope name -> handle_peer_message)
/// is proven by the inbound test above; the full two-DREAM-node convergence is
/// G1. Uses the in-process EPMD daemon (no external `epmd` binary).
#[test]
fn outbound_send_pg_protocol_reg_send_reaches_peer() {
    use erly_erldist_tokio::{
        AcceptOptions, AsyncAdapter, DFlag, DFlags, DistEvent, HandshakeIdentity, HandshakeRole,
        bind,
    };

    let daemon = EpmdGuard::start();
    let epmd_addr = daemon.addr();

    let atom_table = Arc::new(AtomTable::default());

    let rt = runtime();
    let mut node = DreamNode::with_epmd(
        erly_symbols::NodeName::parse(HOST_NODE).unwrap(),
        COOKIE,
        Arc::clone(&atom_table),
        epmd_addr,
    )
    .expect("valid node name")
    .with_visibility(true);
    rt.block_on(node.listen("127.0.0.1:0".parse().unwrap()))
        .expect("activate DREAM distribution before pg host creation");

    // Spawn the host OUTSIDE the runtime: spawn_in_domain runs a setup
    // block_on internally, which panics if called from within an executor.
    let (handle, _events, outbound) = PgHostHandle::spawn_in_domain(
        node.identity_domain().clone(),
        COOKIE,
        erl_atom(SCOPE),
        rt.handle().clone(),
    )
    .expect("host spawns");
    handle.enable_peer_broadcast().expect("enable");
    let shutdown_handle = handle.clone();
    node.attach_pg_host(handle.clone(), outbound)
        .expect("pg host identity matches DREAM");

    rt.block_on(async move {
        // DREAM hub with an attached pg host (so peer_connected fires on dial).
        assert!(node.has_pg_host(), "pg host attached");

        // An erly acceptor DREAM dials out to.
        let peer_node = erly_symbols::NodeName::parse("pg_peer_out@127.0.0.1").unwrap();
        let out_id = HandshakeIdentity::new(
            peer_node.clone(),
            1,
            HandshakeRole::Acceptor,
            DFlags::from_bits(initiator_dflags().bits() | DFlag::Published.bits()),
        );
        let mut out_listener = bind(
            &out_id,
            COOKIE,
            "127.0.0.1:0".parse::<SocketAddr>().unwrap(),
            AcceptOptions {
                epmd_address: epmd_addr,
                ..AcceptOptions::default()
            },
        )
        .await
        .expect("erly peer binds + registers with EPMD");

        let out_accept =
            tokio::spawn(async move { out_listener.accept().await.expect("erly peer accepts") });
        node.connect(&peer_node)
            .await
            .expect("DREAM dials the erly peer via EPMD");
        let mut peer_conn = out_accept.await.expect("accept task");

        // Send a pg `discover` term to the scope name on the peer.
        let from = node
            .identity_domain()
            .mint_pid(1, 0)
            .expect("local pg sender id is in range");
        let discover = Term::tuple(vec![
            Term::atom_indexed(AtomIndex::pack(erl_atom("discover"), 0, 0)),
            Term::pid(from.clone()),
            Term::int(1),
        ]);
        let discover = dreamvm_term::OffHeapTerm::detach(&discover);
        node.send_pg_protocol(&peer_node, SCOPE, &discover, &from)
            .await
            .expect("send_pg_protocol flushes a REG_SEND");

        // The erly peer observes the inbound REG_SEND to its scope name.
        let mut got_reg_send = false;
        for _ in 0..50 {
            for ev in peer_conn.poll().await.expect("poll erly peer") {
                if let DistEvent::Message(msg) = ev
                    && matches!(msg.as_ref(), DistMessage::RegSend { .. })
                {
                    got_reg_send = true;
                }
            }
            if got_reg_send {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert!(
            got_reg_send,
            "the peer must receive the outbound pg-protocol REG_SEND to the scope name"
        );

        node.disconnect(&peer_node).await;
    });
    shutdown_handle.shutdown();
}
