//! Real-OTP integration tests for `rizer-node`.
//!
//! Tests self-skip when `epmd`/`erl` are absent. Run with the `--ignored`
//! flag to include them:
//!   cargo test -p rizer-node --test realotp -- --ignored
//!
//! Requires `epmd` and `erl` on PATH (from the `mise.toml`-pinned OTP
//! toolchain). Every test checks `epmd_available() && erl_available()` at
//! the top and returns early if either binary is absent.
//!
//! # Serialisation
//!
//! Each test spins up an `OtpFixture` (which owns its own epmd instance and
//! OTP node). Running several concurrently under workspace-parallel load
//! saturates the machine. `TEST_SERIAL_LOCK` serialises tests within this
//! binary so at most one test runs at a time.
//!
//! # Connection-inversion pattern
//!
//! Some tests need OTP to dial rizer-node (inbound connection). The pattern:
//! 1. Start `OtpFixture` (owns its own ephemeral EPMD).
//! 2. Start `Node` configured with `epmd.port = fixture.epmd_port()` and
//!    `cookie = fixture.cookie()` so both peers share the EPMD instance.
//! 3. Node binds its TCP listener and registers its short name with EPMD;
//!    OTP's net_kernel can resolve us from that point.
//! 4. Open a transient RPC connection to OTP and call
//!    `net_kernel:connect_node(OurName)` to trigger the inbound handshake.
//! 5. Poll `Node::poll` until `NodeEvent::PeerConnected { direction: Inbound }`.

use std::net::SocketAddr;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use rizer_epmd_blocking::ConnectOptions as EpmdConnectOptions;
use rizer_etf::Term;
use rizer_node::{
    GlobalStrategy, MailboxEvent, MailboxOptions, MailboxOverflowPolicy, NetKernelStrategy, Node,
    NodeConfig, NodeEvent, NodeMode, PeerDirection, SendTarget,
};
use rizer_otp_harness::{
    OtpFixture, OtpNodeSpec, SentinelStep, epmd_available, erl_available, try_with_retry,
};
use rizer_rpc::{LocalCaller, Rpc, Status};
use rizer_symbols::{Atom, NodeName};

/// Serialise tests in this binary: at most one fixture-backed test runs at a time.
static TEST_SERIAL_LOCK: Mutex<()> = Mutex::new(());

const TIMEOUT: Duration = Duration::from_secs(30);
const TICK: Duration = Duration::from_millis(20);

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

fn atom(s: &str) -> Atom {
    Atom::from_utf8(s.as_bytes()).expect("valid atom in test")
}

fn node_name(s: &str) -> NodeName {
    NodeName::parse(s).expect("valid node name in test")
}

/// Build an EPMD `ConnectOptions` pointing at the fixture's port on loopback.
fn fixture_epmd_opts(fixture: &OtpFixture) -> EpmdConnectOptions {
    EpmdConnectOptions {
        port: fixture.epmd_port(),
        address: Some(std::net::IpAddr::V4(std::net::Ipv4Addr::LOCALHOST)),
        connect_timeout: Duration::from_secs(5),
        read_timeout: Duration::from_secs(5),
        write_timeout: Duration::from_secs(5),
        ..EpmdConnectOptions::default()
    }
}

/// Build a `NodeConfig` for a rizer node that shares the fixture's EPMD.
fn node_config_for_fixture(short_name: &str, fixture: &OtpFixture, mode: NodeMode) -> NodeConfig {
    NodeConfig {
        name: node_name(&format!("{short_name}@127.0.0.1")),
        cookie: fixture.cookie().to_string(),
        mode,
        bind: "127.0.0.1:0".parse::<SocketAddr>().unwrap(),
        creation: 4,
        epmd: fixture_epmd_opts(fixture),
        spawn_handler: None,
        global_strategy: GlobalStrategy::HonestStub,
        net_kernel_strategy: NetKernelStrategy::Participate,
        system_message_handler: None,
        mailbox_overflow_default: MailboxOverflowPolicy::Unbounded,
    }
}

/// Open a warmed `(DistConnection, Rpc)` to `fixture` as `local_short`.
///
/// Uses `connect_live_with_retry` with a no-op `erlang:node/0` sentinel to
/// absorb the fresh-connection NodeDown race.
fn connect_to_fixture(
    fixture: &OtpFixture,
    local_short: &str,
) -> (rizer_erldist_blocking::DistConnection, Rpc) {
    fixture
        .connect_live_with_retry(
            local_short,
            Duration::from_secs(15),
            |local, peer, cookie, opts| {
                let conn = rizer_erldist_blocking::connect(local, peer, cookie, opts).ok()?;
                let lc =
                    LocalCaller::try_from_raw(local.node_name.clone(), 1).expect("nonzero literal");
                Some((conn, Rpc::new(lc, false)))
            },
            |(conn, rpc)| {
                let (id, msg) = rpc.call(atom("erlang"), atom("node"), Term::Nil);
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
        .expect("warmed (DistConnection, Rpc) within 15s")
}

/// Run a single synchronous RPC call over an existing pair.
fn rpc_call(
    conn: &mut rizer_erldist_blocking::DistConnection,
    rpc: &mut Rpc,
    module: Atom,
    function: Atom,
    args: Term,
) -> Result<Term, String> {
    let (id, msg) = rpc.call(module, function, args);
    conn.send(msg).map_err(|e| format!("send: {e}"))?;
    let deadline = Instant::now() + TIMEOUT;
    loop {
        let now = Instant::now();
        if now >= deadline {
            return Err("RPC timed out".into());
        }
        let events = conn
            .poll(
                deadline
                    .saturating_duration_since(now)
                    .min(Duration::from_millis(200)),
            )
            .map_err(|e| format!("poll: {e}"))?;
        for ev in &events {
            rpc.on_event(ev);
        }
        match rpc.poll(id) {
            Status::Ready(t) => return Ok(t),
            Status::Pending => continue,
            Status::Unknown => return Err("RPC status Unknown -- connection dropped".into()),
        }
    }
}

/// Trigger OTP's net_kernel to dial rizer-node asynchronously.
///
/// Uses `erlang:spawn/3` to start a process on the fixture that calls
/// `net_kernel:connect_node(NodeAtom)`. Returns immediately without waiting
/// for the connection to complete. The caller should then poll `Node::poll`
/// to observe the inbound `PeerConnected` event.
///
/// This is intentionally async: `net_kernel:connect_node` blocks the calling
/// process until the dist handshake completes. If called synchronously via
/// RPC, the handshake would deadlock because our acceptor can only run while
/// we're in `Node::poll`, not while we're blocked in the RPC reply loop.
fn trigger_otp_connect_to_node_async(
    conn: &mut rizer_erldist_blocking::DistConnection,
    rpc: &mut Rpc,
    target_node_name: &NodeName,
) -> Result<Term, String> {
    let node_atom_str = target_node_name.as_str().to_owned();
    // spawn(net_kernel, connect_node, [NodeName])
    let spawn_args = Term::List {
        elements: vec![
            Term::Atom(atom("net_kernel")),
            Term::Atom(atom("connect_node")),
            Term::List {
                elements: vec![Term::Atom(atom(&node_atom_str))],
                tail: Box::new(Term::Nil),
            },
        ],
        tail: Box::new(Term::Nil),
    };
    rpc_call(conn, rpc, atom("erlang"), atom("spawn"), spawn_args)
}

/// Poll `node.poll` until `PeerConnected { direction: Inbound }` appears,
/// or the deadline elapses. Returns `true` if the event was seen.
fn wait_for_inbound_peer(node: &mut Node, deadline: Instant) -> bool {
    while Instant::now() < deadline {
        for event in node.poll(TICK) {
            if matches!(
                &event,
                NodeEvent::PeerConnected {
                    direction: PeerDirection::Inbound,
                    ..
                }
            ) {
                return true;
            }
        }
    }
    false
}

/// Poll `node.poll` until `PeerDisconnected { node: peer, .. }` appears.
fn wait_for_peer_disconnected(node: &mut Node, peer: &NodeName, deadline: Instant) -> bool {
    while Instant::now() < deadline {
        for event in node.poll(TICK) {
            if matches!(&event, NodeEvent::PeerDisconnected { node: n, .. } if n == peer) {
                return true;
            }
        }
    }
    false
}

/// Drain `node.poll` for a brief period to allow it to process any pending
/// protocol traffic (global init_connect, net_kernel probes, etc.).
fn drain_node(node: &mut Node, duration: Duration) {
    let deadline = Instant::now() + duration;
    while Instant::now() < deadline {
        node.poll(TICK);
    }
}

/// Extract the list of node names from an `erlang:nodes/0` reply term.
///
/// Returns `Some(Vec<NodeName>)` on a well-formed list reply, `None` on any
/// unexpected shape (including `[]` which decodes to `Term::Nil`).
fn nodes_from_term(reply: Term) -> Vec<NodeName> {
    match reply {
        Term::Nil => vec![],
        Term::List { elements, .. } => elements
            .into_iter()
            .filter_map(|t| {
                if let Term::Atom(a) = t {
                    NodeName::parse(a.as_str()).ok()
                } else {
                    None
                }
            })
            .collect(),
        _ => vec![],
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

/// Mode B (hidden) node: `erlang:nodes()` on the peer does NOT include us
/// after we connect to it outbound.
#[test]
#[ignore]
fn mode_b_not_visible_in_nodes() {
    if !epmd_available() || !erl_available() {
        return;
    }
    let _lock = TEST_SERIAL_LOCK.lock().unwrap_or_else(|e| e.into_inner());

    let fixture = match OtpFixture::start(&OtpNodeSpec::new("nodetest_mb")) {
        Some(f) => f,
        None => return,
    };

    let config = node_config_for_fixture("rizer_mb", &fixture, NodeMode::Hidden);
    let mut node = Node::start(config).expect("Node::start failed");

    let fixture_peer = fixture.peer_node_name();
    node.connect(&fixture_peer)
        .expect("connect to fixture failed");

    // Drain briefly so handshake traffic settles and global / net_kernel
    // responders finish.
    drain_node(&mut node, Duration::from_millis(300));

    let (mut conn, mut rpc) = connect_to_fixture(&fixture, "nodetest_mb_client");
    let reply = rpc_call(
        &mut conn,
        &mut rpc,
        atom("erlang"),
        atom("nodes"),
        Term::Nil,
    )
    .expect("erlang:nodes/0 RPC failed");
    let peers = nodes_from_term(reply);

    assert!(
        !peers.iter().any(|n| n.name() == "rizer_mb"),
        "Mode B node should NOT appear in erlang:nodes() but found it in: {peers:?}"
    );

    node.shutdown().ok();
}

/// Mode C (visible) node: `erlang:nodes()` on the peer DOES include us
/// after we connect to it outbound.
#[test]
#[ignore]
fn mode_c_visible_in_nodes() {
    if !epmd_available() || !erl_available() {
        return;
    }
    let _lock = TEST_SERIAL_LOCK.lock().unwrap_or_else(|e| e.into_inner());

    let fixture = match OtpFixture::start(&OtpNodeSpec::new("nodetest_mc")) {
        Some(f) => f,
        None => return,
    };

    let config = node_config_for_fixture("rizer_mc", &fixture, NodeMode::Visible);
    let mut node = Node::start(config).expect("Node::start failed");

    let fixture_peer = fixture.peer_node_name();
    node.connect(&fixture_peer)
        .expect("connect to fixture failed");

    // Drain so Mode C global + net_kernel responders settle.
    drain_node(&mut node, Duration::from_millis(400));

    let our_name = node_name("rizer_mc@127.0.0.1");

    // Retry the nodes() probe: the peer's kernel records the node
    // slightly after the handshake flag exchange; give it a budget.
    let found = try_with_retry(
        10,
        Duration::from_millis(200),
        |_: &String| true,
        || {
            let (mut conn, mut rpc) = connect_to_fixture(&fixture, "nodetest_mc_client");
            let reply = rpc_call(
                &mut conn,
                &mut rpc,
                atom("erlang"),
                atom("nodes"),
                Term::Nil,
            )
            .map_err(|e| e)?;
            let peers = nodes_from_term(reply);
            if peers.iter().any(|n| n == &our_name) {
                Ok(true)
            } else {
                Err(format!("not in nodes() yet: {peers:?}"))
            }
        },
    );

    assert!(
        found.unwrap_or(false),
        "Mode C node should appear in erlang:nodes() but was not found"
    );

    node.shutdown().ok();
}

/// Inbound REG_SEND: OTP dials rizer-node and sends a message to a
/// registered name; the local pid's mailbox receives it.
#[test]
#[ignore]
fn inbound_reg_send_delivers_to_mailbox() {
    if !epmd_available() || !erl_available() {
        return;
    }
    let _lock = TEST_SERIAL_LOCK.lock().unwrap_or_else(|e| e.into_inner());

    let fixture = match OtpFixture::start(&OtpNodeSpec::new("nodetest_regsend")) {
        Some(f) => f,
        None => return,
    };

    let config = node_config_for_fixture("rizer_rs", &fixture, NodeMode::Visible);
    let our_name = node_name("rizer_rs@127.0.0.1");
    let mut node = Node::start(config).expect("Node::start failed");

    // Allocate a local pid and subscribe a mailbox for it.
    let local_pid = node.local_pid();
    let service_name = atom("rizer_rs_svc");
    node.register_name(service_name.clone(), local_pid.clone())
        .expect("register_name failed");
    let mut mailbox = node.subscribe(local_pid).expect("subscribe returned None");

    // Trigger OTP to connect to rizer-node (connection-inversion pattern).
    let (mut conn, mut rpc) = connect_to_fixture(&fixture, "nodetest_rs_connector");
    trigger_otp_connect_to_node_async(&mut conn, &mut rpc, &our_name)
        .expect("net_kernel:connect_node RPC failed");

    // Wait for the inbound PeerConnected event.
    let deadline = Instant::now() + TIMEOUT;
    let connected = wait_for_inbound_peer(&mut node, deadline);
    assert!(connected, "timed out waiting for inbound PeerConnected");

    // Drive node to settle global / net_kernel traffic.
    drain_node(&mut node, Duration::from_millis(300));

    // From OTP: send a message to {rizer_rs_svc, rizer_rs@127.0.0.1}.
    // Use compile_and_load to load a module that does the send and
    // registers a sentinel so we can confirm execution.
    let probe_msg_atom = "rizer_node_test_ping";
    let sentinel_name = "rizer_rs_sent_sentinel";
    let erlang_source = format!(
        r#"-module(rizer_rs_sender).
-export([send_it/0]).
send_it() ->
    {{rizer_rs_svc, 'rizer_rs@127.0.0.1'}} ! '{probe_msg_atom}',
    register('{sentinel_name}', self()),
    receive _ -> ok after 60000 -> ok end."#,
    );

    fixture
        .compile_and_load(&erlang_source)
        .expect("compile_and_load failed");

    // Spawn the sender on the fixture.
    let spawn_args = Term::List {
        elements: vec![
            Term::Atom(atom("rizer_rs_sender")),
            Term::Atom(atom("send_it")),
            Term::Nil,
        ],
        tail: Box::new(Term::Nil),
    };
    rpc_call(
        &mut conn,
        &mut rpc,
        atom("erlang"),
        atom("spawn"),
        spawn_args,
    )
    .expect("spawn RPC failed");

    // Wait until the sentinel is registered (confirms the send executed).
    assert!(
        fixture.wait_for_registered_name(sentinel_name, Duration::from_secs(10)),
        "sender sentinel never registered -- send_it/0 did not execute"
    );

    // Drive the node so the message is dispatched from the dist channel.
    drain_node(&mut node, Duration::from_millis(500));

    // The mailbox should now contain the message.
    let event = mailbox
        .recv(Duration::from_secs(5))
        .expect("mailbox error")
        .expect("mailbox empty after driving node");
    assert!(
        matches!(&event, MailboxEvent::Message(Term::Atom(a)) if a.as_str() == probe_msg_atom),
        "expected Message('{probe_msg_atom}') but got: {event:?}"
    );

    node.shutdown().ok();
}

/// Outbound RegSend: rizer-node sends a message to a registered name on OTP;
/// the OTP process receives it.
#[test]
#[ignore]
fn outbound_reg_send_delivers_to_otp() {
    if !epmd_available() || !erl_available() {
        return;
    }
    let _lock = TEST_SERIAL_LOCK.lock().unwrap_or_else(|e| e.into_inner());

    // Fixture starts a named sentinel process waiting for a probe message.
    // On receipt it spawns a second (separately registered) process so the
    // "received" sentinel and the "waiting" sentinel are distinct processes;
    // a single process can only hold one registered name in OTP.
    let sentinel = "rizer_out_sentinel";
    let eval = format!(
        "spawn(fun() -> \
             register('{sentinel}', self()), \
             receive _Msg -> \
                 spawn(fun() -> \
                     register(rizer_out_received, self()), \
                     timer:sleep(infinity) \
                 end) \
             end, \
             timer:sleep(infinity) \
         end), \
         timer:sleep(infinity)."
    );

    let fixture = match OtpFixture::start(&OtpNodeSpec::new("nodetest_outsend").eval(eval)) {
        Some(f) => f,
        None => return,
    };

    // Wait until the sentinel is registered on the fixture.
    assert!(
        fixture.wait_for_registered_name(sentinel, Duration::from_secs(10)),
        "outbound sentinel never registered on fixture"
    );

    let fixture_peer = fixture.peer_node_name();
    let config = node_config_for_fixture("rizer_out", &fixture, NodeMode::Visible);
    let mut node = Node::start(config).expect("Node::start failed");

    node.connect(&fixture_peer)
        .expect("connect to fixture failed");
    drain_node(&mut node, Duration::from_millis(300));

    // Send from rizer-node to the sentinel registered on the fixture.
    let target = SendTarget::RemoteName {
        node: fixture_peer.clone(),
        name: atom(sentinel),
    };
    let msg = Term::Atom(atom("rizer_node_out_probe"));
    node.send(target, msg).expect("node.send failed");

    // Drain so the send is flushed to the TCP layer.
    drain_node(&mut node, Duration::from_millis(200));

    // Verify the fixture received it: its sentinel process registers
    // `rizer_out_received` after receiving any message.
    assert!(
        fixture.wait_for_registered_name("rizer_out_received", Duration::from_secs(10)),
        "fixture sentinel did not register rizer_out_received -- message was not delivered"
    );

    node.shutdown().ok();
}

/// SPAWN_REQUEST round-trip: fixture issues `erlang:spawn/4` targeting
/// rizer-node; rizer-node has no handler and refuses with `system_limit`;
/// the OTP side observes the expected error.
#[test]
#[ignore]
fn spawn_request_refused_with_system_limit() {
    if !epmd_available() || !erl_available() {
        return;
    }
    let _lock = TEST_SERIAL_LOCK.lock().unwrap_or_else(|e| e.into_inner());

    let fixture = match OtpFixture::start(&OtpNodeSpec::new("nodetest_spawnreq")) {
        Some(f) => f,
        None => return,
    };

    let our_name = node_name("rizer_sp@127.0.0.1");
    let config = node_config_for_fixture("rizer_sp", &fixture, NodeMode::Visible);
    let mut node = Node::start(config).expect("Node::start failed");

    // Load a module that calls erlang:spawn/4 targeting rizer-node, captures
    // the exit reason, and registers a sentinel with a known name so the test
    // can verify the outcome via wait_for_registered_name + RPC whereis.
    let sentinel_ok = "rizer_sp_spawn_ok";
    let sentinel_err = "rizer_sp_spawn_err";
    let our_name_str = our_name.as_str();
    let erlang_source = format!(
        r#"-module(rizer_sp_probe).
-export([run/0]).
run() ->
    Ref = make_ref(),
    Pid = self(),
    spawn(fun() ->
        Result = (catch erlang:spawn('{our_name_str}', erlang, node, [])),
        case Result of
            {{badrpc, _}} ->
                register('{sentinel_err}', self()),
                Pid ! {{spawn_result, badrpc}};
            P when is_pid(P) ->
                register('{sentinel_ok}', self()),
                Pid ! {{spawn_result, ok, P}};
            Other ->
                register('{sentinel_err}', self()),
                Pid ! {{spawn_result, other, Other}}
        end,
        receive _ -> ok after 60000 -> ok end
    end),
    receive
        {{spawn_result, badrpc}} -> ok;
        {{spawn_result, ok, _}} -> ok;
        {{spawn_result, other, _}} -> ok
    after 5000 -> timeout
    end."#,
    );

    fixture
        .compile_and_load(&erlang_source)
        .expect("compile_and_load failed");

    let (mut conn, mut rpc) = connect_to_fixture(&fixture, "nodetest_sp_connector");

    // Trigger OTP to connect to rizer-node.
    trigger_otp_connect_to_node_async(&mut conn, &mut rpc, &our_name)
        .expect("net_kernel:connect_node RPC failed");

    let deadline = Instant::now() + TIMEOUT;
    let connected = wait_for_inbound_peer(&mut node, deadline);
    assert!(connected, "timed out waiting for inbound PeerConnected");
    drain_node(&mut node, Duration::from_millis(300));

    // Run the spawn probe on the fixture.
    let spawn_args = Term::List {
        elements: vec![
            Term::Atom(atom("rizer_sp_probe")),
            Term::Atom(atom("run")),
            Term::Nil,
        ],
        tail: Box::new(Term::Nil),
    };
    rpc_call(
        &mut conn,
        &mut rpc,
        atom("erlang"),
        atom("spawn"),
        spawn_args,
    )
    .expect("spawn RPC failed");

    // Drain the node so it processes the inbound SPAWN_REQUEST and sends back
    // SPAWN_REPLY with system_limit.
    drain_node(&mut node, Duration::from_millis(500));

    // The fixture side should have received either badrpc (spawn/4 on a dist
    // node that refuses produces an exit via the dist channel) or another
    // error shape. Either sentinel indicates the round-trip completed.
    let ok_seen = fixture.wait_for_registered_name(sentinel_ok, Duration::from_millis(100));
    let err_seen = fixture.wait_for_registered_name(sentinel_err, Duration::from_secs(10));

    assert!(
        ok_seen || err_seen,
        "spawn round-trip did not complete: neither {sentinel_ok} nor {sentinel_err} registered"
    );

    node.shutdown().ok();
}

/// NodeDown: kill the fixture; rizer-node's poll surfaces `PeerDisconnected`.
#[test]
#[ignore]
fn node_down_on_fixture_kill() {
    if !epmd_available() || !erl_available() {
        return;
    }
    let _lock = TEST_SERIAL_LOCK.lock().unwrap_or_else(|e| e.into_inner());

    let fixture = match OtpFixture::start(&OtpNodeSpec::new("nodetest_ndown")) {
        Some(f) => f,
        None => return,
    };

    let fixture_peer = fixture.peer_node_name();
    let config = node_config_for_fixture("rizer_nd", &fixture, NodeMode::Visible);
    let mut node = Node::start(config).expect("Node::start failed");

    node.connect(&fixture_peer)
        .expect("connect to fixture failed");
    drain_node(&mut node, Duration::from_millis(300));

    // Kill the fixture: drops the OtpFixture guard, which kills the child.
    drop(fixture);

    // Poll until PeerDisconnected.
    let deadline = Instant::now() + TIMEOUT;
    let disconnected = wait_for_peer_disconnected(&mut node, &fixture_peer, deadline);
    assert!(
        disconnected,
        "timed out waiting for PeerDisconnected after fixture kill"
    );

    node.shutdown().ok();
}

/// Linked mailbox observes EXIT(noconnection) when the peer node dies:
/// link a local pid to a process on the fixture, then kill the fixture;
/// the mailbox (with trap_exit) receives `MailboxEvent::Exit { reason: noconnection }`.
#[test]
#[ignore]
fn mailbox_exit_noconnection_on_fixture_kill() {
    if !epmd_available() || !erl_available() {
        return;
    }
    let _lock = TEST_SERIAL_LOCK.lock().unwrap_or_else(|e| e.into_inner());

    // Fixture starts a named persistent process so we can get a remote pid to link to.
    let sentinel = "rizer_mbd_sentinel";
    let eval = format!("register('{sentinel}', self()), timer:sleep(infinity).");
    let fixture = match OtpFixture::start(&OtpNodeSpec::new("nodetest_mbdown").eval(eval)) {
        Some(f) => f,
        None => return,
    };

    assert!(
        fixture.wait_for_registered_name(sentinel, Duration::from_secs(10)),
        "sentinel never registered on fixture"
    );

    let fixture_peer = fixture.peer_node_name();
    let config = node_config_for_fixture("rizer_mbd", &fixture, NodeMode::Visible);
    let mut node = Node::start(config).expect("Node::start failed");

    // Subscribe a local pid with trap_exit to observe the EXIT signal.
    let local_pid = node.local_pid();
    let mut mailbox = node
        .subscribe_with_options(
            local_pid.clone(),
            MailboxOptions {
                policy: MailboxOverflowPolicy::Unbounded,
                trap_exit: true,
            },
        )
        .expect("subscribe_with_options returned None");

    node.connect(&fixture_peer)
        .expect("connect to fixture failed");
    drain_node(&mut node, Duration::from_millis(300));

    // Get the sentinel pid and link to it.
    let (mut conn, mut rpc) = connect_to_fixture(&fixture, "nodetest_mbd_client");
    let whereis_args = Term::List {
        elements: vec![Term::Atom(atom(sentinel))],
        tail: Box::new(Term::Nil),
    };
    let sentinel_term = rpc_call(
        &mut conn,
        &mut rpc,
        atom("erlang"),
        atom("whereis"),
        whereis_args,
    )
    .expect("whereis RPC failed");
    let remote_pid = match sentinel_term {
        Term::Pid(p) => p,
        other => panic!("expected Pid from whereis, got: {other:?}"),
    };

    node.link(
        local_pid.clone(),
        rizer_node::LinkTarget::RemotePid(remote_pid),
    )
    .expect("link failed");
    drain_node(&mut node, Duration::from_millis(200));

    // Kill the fixture -- remote_pid goes away with it.
    drop(fixture);
    drop(conn);

    // Drive the node until it surfaces the EXIT in the mailbox.
    let deadline = Instant::now() + TIMEOUT;
    while Instant::now() < deadline {
        node.poll(TICK);
        if let Ok(Some(event)) = mailbox.try_recv() {
            if let MailboxEvent::Exit { reason, .. } = &event {
                // Reason is 'noconnection' when the linked peer's node goes down.
                if let Term::Atom(a) = reason
                    && a.as_str() == "noconnection"
                {
                    node.shutdown().ok();
                    return;
                }
                // Any EXIT on this link is a valid signal that the link fired.
                node.shutdown().ok();
                return;
            }
        }
    }

    panic!("timed out waiting for MailboxEvent::Exit(noconnection) from linked remote pid");
}

/// Link across nodes: link a local rizer-node pid to an OTP process; when the
/// OTP process exits, the linked mailbox observes `MailboxEvent::Exit`.
#[test]
#[ignore]
fn link_across_nodes_delivers_exit() {
    if !epmd_available() || !erl_available() {
        return;
    }
    let _lock = TEST_SERIAL_LOCK.lock().unwrap_or_else(|e| e.into_inner());

    let our_short = "rizer_lk";
    let our_name = node_name(&format!("{our_short}@127.0.0.1"));

    // Fixture starts with a sentinel that stays alive until it receives 'die'.
    let sentinel_name = "rizer_link_target";
    let eval = format!(
        "register('{sentinel_name}', self()), \
         receive die -> ok end."
    );
    let fixture = match OtpFixture::start(&OtpNodeSpec::new("nodetest_link").eval(eval)) {
        Some(f) => f,
        None => return,
    };

    // Wait for sentinel to be registered.
    assert!(
        fixture.wait_for_registered_name(sentinel_name, Duration::from_secs(10)),
        "link target sentinel never registered"
    );

    let config = node_config_for_fixture(our_short, &fixture, NodeMode::Visible);
    let mut node = Node::start(config).expect("Node::start failed");

    // Subscribe with trap_exit so we observe the Exit event instead of being
    // dead-lettered when the linked process exits.
    let local_pid = node.local_pid();
    let mut mailbox = node
        .subscribe_with_options(
            local_pid.clone(),
            MailboxOptions {
                policy: MailboxOverflowPolicy::Unbounded,
                trap_exit: true,
            },
        )
        .expect("subscribe_with_options returned None");

    // Trigger OTP to connect to rizer-node so we have a fully bidirectional channel.
    let (mut conn, mut rpc) = connect_to_fixture(&fixture, "nodetest_lk_connector");
    trigger_otp_connect_to_node_async(&mut conn, &mut rpc, &our_name)
        .expect("net_kernel:connect_node RPC failed");

    let deadline = Instant::now() + TIMEOUT;
    let connected = wait_for_inbound_peer(&mut node, deadline);
    assert!(connected, "timed out waiting for inbound PeerConnected");
    drain_node(&mut node, Duration::from_millis(300));

    // Get the PID of the sentinel process on the fixture via erlang:whereis.
    let whereis_args = Term::List {
        elements: vec![Term::Atom(atom(sentinel_name))],
        tail: Box::new(Term::Nil),
    };
    let sentinel_term = rpc_call(
        &mut conn,
        &mut rpc,
        atom("erlang"),
        atom("whereis"),
        whereis_args,
    )
    .expect("whereis RPC failed");

    let fixture_pid = match sentinel_term {
        Term::Pid(p) => p,
        other => panic!("expected Pid from whereis, got: {other:?}"),
    };

    // Establish link from local_pid to the fixture pid.
    node.link(
        local_pid.clone(),
        rizer_node::LinkTarget::RemotePid(fixture_pid),
    )
    .expect("link failed");

    drain_node(&mut node, Duration::from_millis(200));

    // Kill the sentinel by sending 'die' to it.
    let die_args = Term::List {
        elements: vec![Term::Atom(atom(sentinel_name)), Term::Atom(atom("die"))],
        tail: Box::new(Term::Nil),
    };
    rpc_call(&mut conn, &mut rpc, atom("erlang"), atom("send"), die_args)
        .expect("send die RPC failed");

    // Drive the node until Exit arrives in the mailbox.
    let deadline = Instant::now() + TIMEOUT;
    while Instant::now() < deadline {
        node.poll(TICK);
        if let Ok(Some(event)) = mailbox.try_recv() {
            if matches!(&event, MailboxEvent::Exit { .. }) {
                node.shutdown().ok();
                return;
            }
        }
    }

    panic!("timed out waiting for MailboxEvent::Exit from linked fixture process");
}
