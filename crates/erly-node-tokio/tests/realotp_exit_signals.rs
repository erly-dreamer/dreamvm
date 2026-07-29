//! Regression tests for inbound exit-signal routing in `erly-node-tokio`.
//!
//! These tests verify that `PayloadMonitorPExit` (op 28), `PayloadExit` (op 24),
//! and `PayloadExit2` (op 26) -- the `DFLAG_EXIT_PAYLOAD` wire variants used by
//! every default-configured OTP peer -- are routed to local subscribed mailboxes
//! instead of being silently dropped via the old catch-all arm in `route_message`.
//!
//! Before the fix, all three ops fell into `_ => {}` in `route_message`, so
//! any `gen_server:call` across nodes that involved a monitor exit or an
//! explicit exit/2 targeting a tokio-side pid would silently fail.
//!
//! ## Test layout
//!
//! - Tests 1 and 2 (`payload_monitor_p_exit_*` and `payload_exit_*`) inject
//!   the exact wire frames from a second Rust node (Mode B, no OTP required).
//!   This is the most direct regression guard: if the arm is missing, the
//!   injected frame falls through the catch-all and the mailbox never fires.
//!
//! - Test 3 (`payload_exit2_reaches_local_tokio`) uses a real OTP fixture:
//!   `erlang:exit(LocalPid, shutdown)` emits `DOP_PAYLOAD_EXIT2` (op 26) over
//!   the live dist connection, verifying the routing works end-to-end against
//!   OTP's own wire encoding. Op 26 shares `deliver_inbound_exit` with ops 24 /
//!   3 / 8, so the OTP differential coverage is inherited across all four Exit
//!   variants.

use std::time::Duration;

use erly_erldist::{DistMessage, MonitorTarget};
use erly_etf::Term;
use erly_node_tokio::{
    MailboxEvent, MailboxOptions, MailboxOverflowPolicy, Node, NodeConfig, NodeMode,
};
use erly_otp_harness::{OtpFixture, OtpNodeSpec, epmd_available, erl_available};
use erly_symbols::{Atom, NodeName, Pid};

// Used by the real-OTP test only (test 3). The two Mode-B tests inject frames
// directly through two tokio nodes and do not need EPMD or a shared OTP
// fixture, so they intentionally skip the lock -- if you add a third Mode-B
// test, do NOT acquire this lock.
static TEST_SERIAL_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

fn test_config(name: &str) -> NodeConfig {
    NodeConfig {
        name: NodeName::parse(name).expect("valid node name"),
        cookie: "test-cookie".to_owned(),
        mode: NodeMode::Hidden,
        creation: 1,
        bind: "127.0.0.1:0".parse().expect("valid bind"),
        net_ticktime: Duration::from_secs(60),
        ..NodeConfig::default()
    }
}

fn test_pid(node: &str, id: u32) -> Pid {
    Pid::new(Atom::known(node), id, 0, 1)
}

/// Wait for a peer to appear in the node's peer list.
async fn wait_for_peer(node: &Node, peer: &NodeName) {
    for _ in 0..50 {
        if node.peers().await.iter().any(|n| n == peer) {
            return;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    panic!("timed out waiting for peer {peer}");
}

// ---------------------------------------------------------------------------
// Test 1: PayloadMonitorPExit (op 28) reaches the local watcher mailbox.
// ---------------------------------------------------------------------------

/// Injecting `DOP_PAYLOAD_MONITOR_P_EXIT` (op 28) from a peer node must
/// deliver `MailboxEvent::MonitorDown` to the local watcher. `DFlags::default()`
/// enables `DFLAG_EXIT_PAYLOAD`, so every default OTP peer uses op 28.
///
/// Regression for the silent-drop bug: before the fix, op 28 fell into
/// `_ => {}` in `route_message` and the watcher never received the DOWN.
///
/// Two Rust nodes (Mode B) are used so the test runs without OTP.
#[tokio::test]
async fn payload_monitor_p_exit_reaches_watcher_tokio() {
    // Server: the node that will receive the PayloadMonitorPExit.
    let server = Node::start_no_epmd(test_config("erly-mon-server@127.0.0.1"))
        .await
        .expect("server start");

    // Subscribe a local watcher mailbox.
    let (watcher_pid, mut mailbox) = server
        .spawn_local(MailboxOptions {
            policy: MailboxOverflowPolicy::Unbounded,
            trap_exit: false,
        })
        .await;

    // Register a monitor entry on the server so deliver_inbound_monitor_down
    // can route the incoming PayloadMonitorPExit to the watcher.
    let monitored_pid = test_pid("erly-mon-client@127.0.0.1", 42);
    let monitor_ref = server
        .monitor(
            watcher_pid.clone(),
            MonitorTarget::Pid(monitored_pid.clone()),
        )
        .await
        .expect("monitor");

    // Client: the peer that injects the PayloadMonitorPExit wire frame.
    let client = Node::new(test_config("erly-mon-client@127.0.0.1")).expect("client new");
    let server_addr = server.listen_addr().expect("server listen addr");
    let handle = client
        .connect_to_addr(server.name().clone(), server_addr)
        .await
        .expect("client connect_to_addr");
    wait_for_peer(&server, client.name()).await;

    // Inject DOP_PAYLOAD_MONITOR_P_EXIT from the peer: monitored_pid exited
    // with reason 'killed'. The server should route this to the watcher's
    // mailbox as MonitorDown.
    handle
        .send_raw(DistMessage::PayloadMonitorPExit {
            from: MonitorTarget::Pid(monitored_pid),
            to: watcher_pid.clone(),
            ref_: monitor_ref.clone(),
            reason: Term::Atom(Atom::known("killed")),
        })
        .expect("send PayloadMonitorPExit");

    let event = tokio::time::timeout(Duration::from_secs(5), mailbox.recv())
        .await
        .expect("recv timeout")
        .expect("mailbox recv");

    match event {
        MailboxEvent::MonitorDown { ref_, .. } => {
            assert_eq!(ref_, monitor_ref, "MonitorDown ref must match");
        }
        other => panic!("expected MonitorDown, got {other:?}"),
    }
}

// ---------------------------------------------------------------------------
// Test 2: PayloadExit (op 24) reaches the local linked pid.
// ---------------------------------------------------------------------------

/// Injecting `DOP_PAYLOAD_EXIT` (op 24, link-broken path) from a peer node
/// must deliver `MailboxEvent::Exit` to the local linked pid (with trap_exit).
///
/// Regression for the silent-drop bug: before the fix, op 24 fell into
/// `_ => {}` and the linked pid never received the EXIT.
///
/// Two Rust nodes (Mode B) are used so the test runs without OTP.
#[tokio::test]
async fn payload_exit_reaches_linked_pid_tokio() {
    let server = Node::start_no_epmd(test_config("erly-exit-server@127.0.0.1"))
        .await
        .expect("server start");

    // Subscribe a local pid with trap_exit so EXIT arrives as a message.
    let (local_pid, mut mailbox) = server
        .spawn_local(MailboxOptions {
            policy: MailboxOverflowPolicy::Unbounded,
            trap_exit: true,
        })
        .await;

    let client = Node::new(test_config("erly-exit-client@127.0.0.1")).expect("client new");
    let server_addr = server.listen_addr().expect("server listen addr");
    let handle = client
        .connect_to_addr(server.name().clone(), server_addr)
        .await
        .expect("client connect_to_addr");
    wait_for_peer(&server, client.name()).await;

    let from_pid = test_pid("erly-exit-client@127.0.0.1", 7);
    // Inject DOP_PAYLOAD_EXIT (op 24): the link-broken exit path.
    // With trap_exit=true the local pid gets MailboxEvent::Exit.
    handle
        .send_raw(DistMessage::PayloadExit {
            from: from_pid.clone(),
            to: local_pid.clone(),
            reason: Term::Atom(Atom::known("crash")),
            trace_token: None,
        })
        .expect("send PayloadExit");

    let event = tokio::time::timeout(Duration::from_secs(5), mailbox.recv())
        .await
        .expect("recv timeout")
        .expect("mailbox recv");

    match &event {
        MailboxEvent::Exit { from, reason } => {
            assert_eq!(from, &from_pid, "Exit must carry the wire sender pid");
            assert!(
                matches!(reason, Term::Atom(a) if a.as_str() == "crash"),
                "exit reason must be 'crash'; got {reason:?}"
            );
        }
        other => panic!("expected Exit(crash), got {other:?}"),
    }
}

// ---------------------------------------------------------------------------
// Test 3: PayloadExit2 (op 26) from real OTP reaches a local pid.
// ---------------------------------------------------------------------------

/// `erlang:exit(LocalPid, shutdown)` on a real OTP node emits
/// `DOP_PAYLOAD_EXIT2` (op 26, DFLAG_EXIT_PAYLOAD) addressed to our local
/// pid. The tokio node must deliver this as `MailboxEvent::Exit` to the pid's
/// trap_exit mailbox.
///
/// This is the real-OTP differential test: it verifies that OTP's actual wire
/// encoding of `PayloadExit2` (the `erlang:exit/2` explicit-exit path) is
/// routed correctly. Op 26 shares `deliver_inbound_exit` with ops 24 / 3 / 8,
/// so OTP differential coverage is inherited across all four Exit variants.
///
/// Regression for the silent-drop bug where op 26 fell into `_ => {}`.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn payload_exit2_reaches_local_tokio() {
    if !epmd_available() || !erl_available() {
        return;
    }
    let _lock = TEST_SERIAL_LOCK.lock().await;

    let fixture = match OtpFixture::start(&OtpNodeSpec::new("nodetest_tkpe2")) {
        Some(f) => f,
        None => return,
    };
    if !fixture.wait_for_applications(&["kernel", "stdlib"], Duration::from_secs(10)) {
        return;
    }

    let our_short = "erly_tkpe2";
    let config = NodeConfig {
        name: NodeName::parse(&format!("{our_short}@127.0.0.1")).expect("valid"),
        cookie: fixture.cookie().to_string(),
        mode: NodeMode::Visible,
        bind: "127.0.0.1:0".parse().expect("valid bind"),
        creation: 4,
        epmd_address: std::net::SocketAddr::from(([127, 0, 0, 1], fixture.epmd_port())),
        mailbox_overflow_default: MailboxOverflowPolicy::Unbounded,
        net_ticktime: Duration::from_secs(60),
        outbound_queue_capacity: 64,
        spawn_defer_timeout: None,
    };

    let node = Node::start(config).await.expect("tokio Node::start");

    // Allocate and subscribe the target pid (trap_exit so Exit arrives as a
    // MailboxEvent::Exit message, not a kill).
    let (local_pid, mut mailbox) = node
        .spawn_local(MailboxOptions {
            policy: MailboxOverflowPolicy::Unbounded,
            trap_exit: true,
        })
        .await;

    node.connect_to(fixture.peer_node_name())
        .await
        .expect("connect_to fixture");

    // Wait for the connection to OTP.
    for _ in 0..50 {
        if node
            .peers()
            .await
            .iter()
            .any(|n| n == &fixture.peer_node_name())
        {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(
        node.peers()
            .await
            .iter()
            .any(|n| n == &fixture.peer_node_name()),
        "timed out waiting for peer"
    );

    // Open a blocking dist conn for the RPC trigger.
    use erly_otp_harness::SentinelStep;
    use erly_rpc::{LocalCaller, Rpc, Status};
    use std::time::Instant;

    let (mut conn, mut rpc) = fixture
        .connect_live_with_retry(
            "erly_tkpe2_ctrl",
            Duration::from_secs(15),
            |local, peer, cookie, opts| {
                let c = erly_erldist_blocking::connect(local, peer, cookie, opts).ok()?;
                let lc =
                    LocalCaller::try_from_raw(local.node_name.clone(), 1).expect("nonzero literal");
                Some((c, Rpc::new(lc, false)))
            },
            |(conn, rpc)| {
                let (id, msg) = rpc.call(Atom::known("erlang"), Atom::known("node"), Term::Nil);
                if conn.send(msg).is_err() {
                    return SentinelStep::Transient;
                }
                let deadline = Instant::now() + Duration::from_secs(3);
                loop {
                    let rem = deadline.saturating_duration_since(Instant::now());
                    if rem.is_zero() {
                        return SentinelStep::Transient;
                    }
                    let events = match conn.poll(rem.min(Duration::from_millis(100))) {
                        Ok(e) => e,
                        Err(_) => return SentinelStep::Transient,
                    };
                    for ev in &events {
                        rpc.on_event(ev);
                    }
                    match rpc.poll(id) {
                        Status::Ready(_) => return SentinelStep::Ready,
                        Status::Pending => continue,
                        Status::Unknown => return SentinelStep::Transient,
                    }
                }
            },
        )
        .expect("warmed (DistConnection, Rpc)");

    // OTP calls `erlang:exit(LocalPid, shutdown)` which emits
    // DOP_PAYLOAD_EXIT2 (op 26) addressed to our local_pid.
    let exit_args = Term::List {
        elements: vec![
            Term::Pid(local_pid.clone()),
            Term::Atom(Atom::known("shutdown")),
        ],
        tail: Box::new(Term::Nil),
    };
    let (id, msg) = rpc.call(Atom::known("erlang"), Atom::known("exit"), exit_args);
    conn.send(msg).expect("send exit RPC");
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        let now = Instant::now();
        if now >= deadline {
            panic!("RPC timed out");
        }
        let events = conn
            .poll(
                deadline
                    .saturating_duration_since(now)
                    .min(Duration::from_millis(200)),
            )
            .expect("rpc poll");
        for ev in &events {
            rpc.on_event(ev);
        }
        match rpc.poll(id) {
            Status::Ready(_) => break,
            Status::Pending => continue,
            Status::Unknown => panic!("RPC unknown"),
        }
    }

    // Poll mailbox until Exit arrives (op 26 delivery).
    let event = tokio::time::timeout(Duration::from_secs(10), mailbox.recv())
        .await
        .expect("recv timeout")
        .expect("mailbox recv");

    match &event {
        MailboxEvent::Exit { reason, .. } => {
            assert!(
                matches!(reason, Term::Atom(a) if a.as_str() == "shutdown"),
                "exit reason must be 'shutdown'; got {reason:?}"
            );
        }
        other => panic!("expected Exit(shutdown), got {other:?}"),
    }
}
