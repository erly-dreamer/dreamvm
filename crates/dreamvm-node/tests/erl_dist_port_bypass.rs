//! ERL_DIST_PORT no-EPMD bypass integration test (task #108).
//!
//! # What this proves
//!
//! When `with_erl_dist_port(Some(port))` is set on both nodes:
//!
//! 1. `listen` binds on the given address WITHOUT registering with EPMD.
//! 2. `connect` dials the peer directly at `peer_host:erl_dist_port`, bypassing
//!    the EPMD `port_please` lookup entirely.
//! 3. Two DREAM nodes connect to each other -- the full round-trip with no
//!    EPMD process running anywhere.
//!
//! Because no EPMD is involved, the main test exercises the pure
//! `ERL_DIST_PORT` bypass; the regression test below uses the in-process EPMD
//! daemon (like the `epmd_visible_node` tests) to prove the standard path still
//! works.
//!
//! A third test (`daemon_serve_loop_accepts_epmd_less_inbound_on_fixed_port`)
//! covers the *inbound* half through the exact primitive the live daemon serve
//! loop drives -- `detach_acceptor` -> `InboundAcceptor::accept` ->
//! `reattach_acceptor` -> `register_inbound_peer` -- on a caller-chosen FIXED
//! port, and routes an inbound `DOP_SEND` into a local mailbox. The other two
//! tests drive the library `accept_one`, which the daemon never uses.
//!
//! # OTP note
//!
//! `ERL_DIST_PORT` is an ADDITIVE DREAM extension, not an OTP env var (OTP 29
//! has none; `grep ERL_DIST_PORT ~/github/erlang/otp` is empty). It is DREAM's
//! fixed-port, no-EPMD container mode: bind a known port, dial peers directly.
//!
//! OTP's own sanctioned EPMD-less path is the pluggable `epmd_module`
//! (`net_kernel:epmd_module/0`, `lib/kernel/src/net_kernel.erl:2509`; default
//! `erl_epmd`, selected via `-epmd_module Mod` or `-kernel epmd_module Mod`). A
//! custom module supplies `listen_port_please/2` + `register_node/3` (the
//! listen path, `inet_tcp_dist.erl` `fam_listen`) and `address_please/3` +
//! `port_please/2,3` (the setup path, `fam_setup`), so a node resolves ports
//! from a convention with no `epmd` daemon. DREAM's `ERL_DIST_PORT` is the
//! Rust-native equivalent of configuring such a module with a fixed listen port
//! and a `port_please` that returns that same fixed port.

use std::net::SocketAddr;
use std::sync::Arc;
use std::time::{Duration, Instant};

use dreamvm_atom_table::AtomTable;
#[cfg(not(feature = "term-heap-kernel-migration"))]
use dreamvm_distribution::apply_events_to_table;
use dreamvm_node::DreamNode;
#[cfg(not(feature = "term-heap-kernel-migration"))]
use dreamvm_process::{ProcessTable, SpawnOpts};
#[cfg(feature = "term-heap-kernel-migration")]
use dreamvm_resources::DistEvent as DreamDistEvent;
use dreamvm_resources::DistInbox;
use dreamvm_term::VmIdentityDomain;
use erly_erldist_tokio::{AsyncAdapter, ConnectOptions, DistMessage, connect_at};
use erly_etf::Term as EtfTerm;
use erly_symbols::NodeName;

use dreamvm_test_epmd::initiator_identity;

const COOKIE: &str = "erldistportbypass";

fn nn(name: &str) -> NodeName {
    NodeName::parse(name).unwrap()
}

/// Two DREAM nodes connect to each other using ERL_DIST_PORT fixed-port mode,
/// with no EPMD process running.
///
/// Node A listens on an OS-assigned ephemeral port (no EPMD registration). We
/// read back the actual bound port from `listen()` and configure Node B to use
/// that same port as its `erl_dist_port`, so B dials A directly without any
/// EPMD lookup.
#[tokio::test]
async fn two_dream_nodes_connect_without_epmd() {
    let atom_table_a = Arc::new(AtomTable::default());
    let atom_table_b = Arc::new(AtomTable::default());

    // ----- Node A: listen on an ephemeral port, no EPMD -----
    // We set erl_dist_port to Some(0) here to activate the no-EPMD bind path;
    // passing port 0 in the listen address lets the OS assign the actual port.
    // IPv4 literal in the node name so the host-in-node-name resolves correctly
    // when Node B connects (the IPv6 gotcha documented in the C2 acceptor tests).
    let mut node_a = DreamNode::with_epmd(
        nn("dream_a@127.0.0.1"),
        COOKIE,
        Arc::clone(&atom_table_a),
        // epmd_addr is not used in ERL_DIST_PORT mode; placeholder is fine.
        "127.0.0.1:4369".parse().unwrap(),
    )
    .expect("valid node name")
    .with_visibility(true)
    // Set erl_dist_port to activate the no-EPMD path; the actual port is
    // determined by the OS when we pass 0 in the listen address below.
    .with_erl_dist_port(Some(0));

    // listen on port 0 -> OS assigns an ephemeral port, no EPMD registration.
    let actual_port = node_a
        .listen("127.0.0.1:0".parse().unwrap())
        .await
        .expect("node A must bind without EPMD (erl_dist_port mode)");

    assert_ne!(actual_port, 0, "OS must assign a non-zero ephemeral port");

    // ----- Node B: connect to node A directly (no EPMD) -----
    // Node B uses the actual port node A bound on.  In ERL_DIST_PORT mode
    // `connect` resolves `dream_a@127.0.0.1` to `127.0.0.1:actual_port` and
    // calls `connect_peer_at` directly, bypassing the EPMD lookup.
    let mut node_b = DreamNode::with_epmd(
        nn("dream_b@127.0.0.1"),
        COOKIE,
        Arc::clone(&atom_table_b),
        "127.0.0.1:4369".parse().unwrap(),
    )
    .expect("valid node name")
    .with_visibility(true)
    .with_erl_dist_port(Some(actual_port));

    // The dist handshake requires both sides to be active simultaneously:
    // B dials while A runs its acceptor handshake.  Run B's connect on a
    // separate task so A can `accept_one` concurrently.
    let b_connect = tokio::spawn(async move {
        node_b
            .connect(&nn("dream_a@127.0.0.1"))
            .await
            .expect("node B must connect to node A directly without EPMD");
        node_b
    });

    // Node A accepts the inbound connection from B while B is completing its
    // side of the handshake on the spawned task.
    let accepted = node_a
        .accept_one()
        .await
        .expect("node A must accept node B's connection");
    assert_eq!(
        accepted,
        nn("dream_b@127.0.0.1"),
        "node A must accept exactly node B"
    );

    // Collect node B back from the spawned task.
    let mut node_b = b_connect.await.expect("node B connect task must not panic");

    // Both pools now have one peer.
    assert_eq!(
        node_a.connection_count(),
        1,
        "node A must have one peer (node B)"
    );
    assert_eq!(
        node_b.connection_count(),
        1,
        "node B must have one peer (node A)"
    );

    // Poll once from each side to confirm the connection is alive and no
    // errors surface (the net-tick machinery fires here on a quiet link).
    let (tx_a, _rx_a) = DistInbox::new_in_domain(node_a.identity_domain().clone());
    let (tx_b, _rx_b) = DistInbox::new_in_domain(node_b.identity_domain().clone());
    node_a
        .poll_all(&tx_a)
        .await
        .expect("node A poll_all must not error after ERL_DIST_PORT connection");
    node_b
        .poll_all(&tx_b)
        .await
        .expect("node B poll_all must not error after ERL_DIST_PORT connection");
}

/// Regression: the EPMD path is not broken when ERL_DIST_PORT is NOT set.
/// Two DreamNodes connect via the standard EPMD path (same as the existing
/// `epmd_visible_node` tests), using the in-process EPMD daemon.
#[tokio::test]
async fn epmd_path_not_regressed_without_erl_dist_port() {
    use dreamvm_test_epmd::EpmdGuard;

    let daemon = EpmdGuard::start();
    let epmd_addr = daemon.addr();

    let atom_table_a = Arc::new(AtomTable::default());
    let atom_table_b = Arc::new(AtomTable::default());

    // Node A: EPMD-registered (standard mode, no with_erl_dist_port call).
    let mut node_a = DreamNode::with_epmd(
        nn("dream_epmd_reg_a@127.0.0.1"),
        "epmdregr",
        Arc::clone(&atom_table_a),
        epmd_addr,
    )
    .expect("valid node name")
    .with_visibility(true);

    node_a
        .listen("127.0.0.1:0".parse().unwrap())
        .await
        .expect("node A must register with EPMD and listen");

    // Node B: also standard; dials A via EPMD.
    let mut node_b = DreamNode::with_epmd(
        nn("dream_epmd_reg_b@127.0.0.1"),
        "epmdregr",
        Arc::clone(&atom_table_b),
        epmd_addr,
    )
    .expect("valid node name")
    .with_visibility(true);

    let b_connect = tokio::spawn(async move {
        node_b
            .connect(&nn("dream_epmd_reg_a@127.0.0.1"))
            .await
            .expect("node B must discover A via EPMD and connect");
        node_b
    });

    let accepted = node_a
        .accept_one()
        .await
        .expect("node A must accept B via EPMD path");
    assert_eq!(
        accepted,
        nn("dream_epmd_reg_b@127.0.0.1"),
        "EPMD path must still work when ERL_DIST_PORT is not set"
    );

    let node_b = b_connect.await.expect("node B connect task must not panic");

    assert_eq!(node_a.connection_count(), 1);
    assert_eq!(node_b.connection_count(), 1);
}

/// The daemon serve-loop inbound path accepts an epmd-less handshake on a FIXED
/// dist port and routes an inbound message end-to-end, with NO EPMD anywhere.
///
/// # Why this is distinct from `two_dream_nodes_connect_without_epmd`
///
/// That test drives the library `accept_one` on an OS-ephemeral port. The live
/// daemon (`dreamvm-cli`'s `run_until_signal`) never calls `accept_one`; it
/// drives the off-tick primitive -- `detach_acceptor` -> `InboundAcceptor::accept`
/// -> `reattach_acceptor` -> `register_inbound_peer` -- so a slow (TLS)
/// handshake completes off the per-tick budget. This test exercises exactly that
/// primitive chain, on a caller-chosen FIXED port (the real `ERL_DIST_PORT`
/// convention -- a container binds a known port, not an ephemeral one), and
/// proves an inbound `DOP_SEND` reaches a local process's mailbox. No `EpmdGuard`
/// is started: the whole flow must complete with no EPMD process in existence.
///
/// # OTP note
///
/// `ERL_DIST_PORT` is a DREAM fixed-port, no-EPMD container mode, not a native
/// OTP 29 env var (OTP 29.0 has no `ERL_DIST_PORT`). OTP's own EPMD-less path is
/// the pluggable `-epmd_module Mod` (`net_kernel:epmd_module/0`,
/// `lib/kernel/src/net_kernel.erl:2509`): a custom module supplies
/// `register_node/3` / `port_please/2,3` so a node can resolve peer ports from
/// a convention with no `epmd` daemon. Either way the on-the-wire dist handshake
/// an inbound peer completes is byte-identical to the EPMD-registered path; only
/// name/port resolution differs. This test uses `connect_at` (direct dial) as
/// the independent-implementation initiator.
#[tokio::test]
async fn daemon_serve_loop_accepts_epmd_less_inbound_on_fixed_port() {
    // Reserve a concrete free port up front so we bind a FIXED port (not the
    // OS-ephemeral read-back the sibling test uses).
    let fixed_port = reserve_free_port();

    let atom_table = Arc::new(AtomTable::default());
    let identity_domain = VmIdentityDomain::new();
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    let mut proc_table =
        ProcessTable::new_in_domain(Arc::clone(&atom_table), identity_domain.clone());
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    let local_target = proc_table.spawn(SpawnOpts::default());

    // DREAM hub in ERL_DIST_PORT mode: bind the fixed port, no EPMD registration.
    // The epmd_addr is a placeholder -- the no-EPMD path never contacts it.
    let mut node = DreamNode::with_epmd_in_domain(
        nn("dream_hub@127.0.0.1"),
        COOKIE,
        Arc::clone(&atom_table),
        "127.0.0.1:4369".parse().unwrap(),
        identity_domain.clone(),
    )
    .expect("valid node name")
    .with_visibility(true)
    .with_erl_dist_port(Some(fixed_port));

    let bound = node
        .listen(SocketAddr::from(([127, 0, 0, 1], fixed_port)))
        .await
        .expect("hub must bind the fixed dist port without EPMD");
    assert_eq!(
        bound, fixed_port,
        "hub must bind exactly the fixed ERL_DIST_PORT, not an ephemeral port"
    );
    #[cfg(feature = "term-heap-kernel-migration")]
    let local_target = identity_domain
        .mint_pid(7, 0)
        .expect("mint selected fixed-port destination");

    // An erly initiator dials the hub DIRECTLY at the fixed port (connect_at
    // bypasses EPMD entirely) and sends a message to the local target pid.
    let target_pid = local_target.clone();
    let initiator = tokio::spawn(async move {
        let id = initiator_identity("peer@127.0.0.1");
        let peer = NodeName::parse("dream_hub@127.0.0.1").unwrap();
        let addr = SocketAddr::from(([127, 0, 0, 1], fixed_port));
        let mut conn = connect_at(addr, &id, &peer, COOKIE, &ConnectOptions::default())
            .await
            .expect("initiator must handshake directly at the fixed port, no EPMD");
        conn.send(DistMessage::Send {
            to: target_pid.to_erly(),
            message: EtfTerm::Integer(4242),
            trace_token: None,
        })
        .await
        .expect("initiator SEND must flush");
        conn
    });

    // Drive the accept exactly as the daemon serve loop does: detach the
    // acceptor + listener, run ONE accept on this task (off the tick budget),
    // reattach, then fold the accepted peer into the pool.
    let acceptor = node
        .detach_acceptor()
        .expect("node is listening, so the acceptor detaches");
    let (acceptor, accepted) = acceptor.accept().await;
    node.reattach_acceptor(acceptor)
        .expect("acceptor returns to its source node");
    let (peer_node, conn) =
        accepted.expect("serve-loop accept must complete the epmd-less handshake");
    assert_eq!(
        peer_node,
        nn("peer@127.0.0.1"),
        "hub must accept exactly the peer"
    );
    node.register_inbound_peer(peer_node, conn)
        .await
        .expect("fold the accepted peer into the pool");
    assert_eq!(node.connection_count(), 1, "hub must hold one inbound peer");

    // Route the inbound SEND into the local target's mailbox.
    let (tx, rx) = DistInbox::new_in_domain(identity_domain);
    let start = Instant::now();
    let mut delivered = false;
    while start.elapsed() < Duration::from_secs(5) {
        node.poll_all(&tx).await.expect("poll_all must not error");
        #[cfg(not(feature = "term-heap-kernel-migration"))]
        {
            apply_events_to_table(rx.drain(), &mut proc_table, &atom_table);
            if !proc_table
                .get(&local_target)
                .expect("local target alive")
                .inbox
                .message_is_empty()
            {
                delivered = true;
                break;
            }
        }
        #[cfg(feature = "term-heap-kernel-migration")]
        {
            while let Some(event) = rx.take_front() {
                if let DreamDistEvent::Send { to, message } = event {
                    assert_eq!(to, local_target);
                    drop(message);
                    delivered = true;
                    break;
                }
            }
            if delivered {
                break;
            }
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert!(
        delivered,
        "the inbound epmd-less message must be delivered end-to-end via the serve-loop accept path"
    );

    let _ = initiator
        .await
        .expect("initiator task must not panic")
        .close()
        .await;
    node.stop_listening();
}

/// Reserve an OS-assigned free TCP port, then release it so the caller can bind
/// it as a fixed port. A tiny TOCTOU window (another process could grab it before
/// the caller binds), acceptable for a slot-distinct integration test.
fn reserve_free_port() -> u16 {
    std::net::TcpListener::bind("127.0.0.1:0")
        .expect("bind ephemeral to reserve a free port")
        .local_addr()
        .expect("read reserved local addr")
        .port()
}

/// A peer whose host does not resolve fails the connect instead of quietly
/// dialling loopback.
///
/// The fixed-port bypass has to turn `name@host` into a socket address itself.
/// Substituting `127.0.0.1` for a host that resolved to nothing would dial
/// whatever holds `erl_dist_port` on this machine and report its handshake
/// outcome as the named peer's. OTP aborts the same way: an `inet:getaddr`
/// failure in `inet_tcp_dist:fam_setup` is `?shutdown(Node)`.
#[tokio::test]
async fn unresolvable_peer_host_fails_the_connect_instead_of_dialing_loopback() {
    let mut node = DreamNode::with_epmd(
        nn("resolver_probe@127.0.0.1"),
        COOKIE,
        Arc::new(AtomTable::default()),
        "127.0.0.1:4369".parse().unwrap(),
    )
    .expect("valid node name")
    .with_erl_dist_port(Some(1));

    // `.invalid` is reserved by RFC 2606 and never resolves.
    let peer = nn("peer@nosuchhost.invalid");
    match node.connect(&peer).await {
        Err(dreamvm_node::NodeCoordError::ConnectFailed {
            peer: named,
            reason,
        }) => {
            assert_eq!(named, peer);
            assert!(
                reason.contains("nosuchhost.invalid") && reason.contains("did not resolve"),
                "the failure must name the host that did not resolve, got {reason:?}"
            );
        }
        other => panic!("expected ConnectFailed naming the unresolved host, got {other:?}"),
    }
}
