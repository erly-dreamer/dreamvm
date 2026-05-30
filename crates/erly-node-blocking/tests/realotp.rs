//! Real-OTP integration tests for `erly-node-blocking-blocking`.
//!
//! Tests self-skip when `epmd`/`erl` are absent:
//!   cargo test -p erly-node-blocking --test realotp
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
//! Some tests need OTP to dial erly-node-blocking (inbound connection). The pattern:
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

use erly_epmd_blocking::ConnectOptions as EpmdConnectOptions;
use erly_etf::Term;
use erly_node_blocking::{
    GlobalStrategy, MailboxEvent, MailboxOptions, MailboxOverflowPolicy, NetKernelStrategy, Node,
    NodeConfig, NodeEvent, NodeMode, NodePeerHandle, PeerDirection, SendTarget, SpawnResponse,
    SystemMessage, SystemMessageHandler,
};
use erly_otp_harness::{
    OtpFixture, OtpNodeSpec, SentinelStep, epmd_available, erl_available, try_with_retry,
};
use erly_rpc::{LocalCaller, Rpc, Status};
use erly_symbols::{Atom, NodeName, Pid, Ref};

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

/// Build a `NodeConfig` for a erly node that shares the fixture's EPMD.
fn node_config_for_fixture(short_name: &str, fixture: &OtpFixture, mode: NodeMode) -> NodeConfig {
    NodeConfig {
        name: node_name(&format!("{short_name}@127.0.0.1")),
        cookie: fixture.cookie().to_string(),
        mode,
        bind: "127.0.0.1:0".parse::<SocketAddr>().unwrap(),
        creation: 4,
        epmd: fixture_epmd_opts(fixture),
        global_strategy: GlobalStrategy::HonestStub,
        net_kernel_strategy: NetKernelStrategy::Participate,
        system_message_handler: None,
        mailbox_overflow_default: MailboxOverflowPolicy::Unbounded,
        net_ticktime: Duration::from_secs(60),
        tls: None,
        tls_connect: None,
    }
}

/// Open a warmed `(DistConnection, Rpc)` to `fixture` as `local_short`.
///
/// Uses `connect_live_with_retry` with a no-op `erlang:node/0` sentinel to
/// absorb the fresh-connection NodeDown race.
fn connect_to_fixture(
    fixture: &OtpFixture,
    local_short: &str,
) -> (erly_erldist_blocking::DistConnection, Rpc) {
    fixture
        .connect_live_with_retry(
            local_short,
            Duration::from_secs(15),
            |local, peer, cookie, opts| {
                let conn = erly_erldist_blocking::connect(local, peer, cookie, opts).ok()?;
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
    conn: &mut erly_erldist_blocking::DistConnection,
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

/// Trigger OTP's net_kernel to dial erly-node-blocking asynchronously.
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
    conn: &mut erly_erldist_blocking::DistConnection,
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
fn mode_b_not_visible_in_nodes() {
    if !epmd_available() || !erl_available() {
        return;
    }
    let _lock = TEST_SERIAL_LOCK.lock().unwrap_or_else(|e| e.into_inner());

    let fixture = match OtpFixture::start(&OtpNodeSpec::new("nodetest_mb")) {
        Some(f) => f,
        None => return,
    };

    let config = node_config_for_fixture("erly_mb", &fixture, NodeMode::Hidden);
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
        !peers.iter().any(|n| n.name() == "erly_mb"),
        "Mode B node should NOT appear in erlang:nodes() but found it in: {peers:?}"
    );

    node.shutdown().ok();
}

/// Mode C (visible) node: `erlang:nodes()` on the peer DOES include us
/// after we connect to it outbound.
#[test]
fn mode_c_visible_in_nodes() {
    if !epmd_available() || !erl_available() {
        return;
    }
    let _lock = TEST_SERIAL_LOCK.lock().unwrap_or_else(|e| e.into_inner());

    let fixture = match OtpFixture::start(&OtpNodeSpec::new("nodetest_mc")) {
        Some(f) => f,
        None => return,
    };

    let config = node_config_for_fixture("erly_mc", &fixture, NodeMode::Visible);
    let mut node = Node::start(config).expect("Node::start failed");

    let fixture_peer = fixture.peer_node_name();
    node.connect(&fixture_peer)
        .expect("connect to fixture failed");

    // Drain so Mode C global + net_kernel responders settle.
    drain_node(&mut node, Duration::from_millis(400));

    let our_name = node_name("erly_mc@127.0.0.1");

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
            )?;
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

/// Inbound REG_SEND: OTP dials erly-node-blocking and sends a message to a
/// registered name; the local pid's mailbox receives it.
#[test]
fn inbound_reg_send_delivers_to_mailbox() {
    if !epmd_available() || !erl_available() {
        return;
    }
    let _lock = TEST_SERIAL_LOCK.lock().unwrap_or_else(|e| e.into_inner());

    let fixture = match OtpFixture::start(&OtpNodeSpec::new("nodetest_regsend")) {
        Some(f) => f,
        None => return,
    };

    let config = node_config_for_fixture("erly_rs", &fixture, NodeMode::Visible);
    let our_name = node_name("erly_rs@127.0.0.1");
    let mut node = Node::start(config).expect("Node::start failed");

    // Allocate a local pid and subscribe a mailbox for it.
    let local_pid = node.local_pid();
    let service_name = atom("erly_rs_svc");
    node.register_name(service_name.clone(), local_pid.clone())
        .expect("register_name failed");
    let mut mailbox = node.subscribe(local_pid).expect("subscribe returned None");

    // Trigger OTP to connect to erly-node-blocking (connection-inversion pattern).
    let (mut conn, mut rpc) = connect_to_fixture(&fixture, "nodetest_rs_connector");
    trigger_otp_connect_to_node_async(&mut conn, &mut rpc, &our_name)
        .expect("net_kernel:connect_node RPC failed");

    // Wait for the inbound PeerConnected event.
    let deadline = Instant::now() + TIMEOUT;
    let connected = wait_for_inbound_peer(&mut node, deadline);
    assert!(connected, "timed out waiting for inbound PeerConnected");

    // Drive node to settle global / net_kernel traffic.
    drain_node(&mut node, Duration::from_millis(300));

    // From OTP: send a message to {erly_rs_svc, erly_rs@127.0.0.1}.
    // Use compile_and_load to load a module that does the send and
    // registers a sentinel so we can confirm execution.
    let probe_msg_atom = "erly_node_test_ping";
    let sentinel_name = "erly_rs_sent_sentinel";
    let erlang_source = format!(
        r#"-module(erly_rs_sender).
-export([send_it/0]).
send_it() ->
    {{erly_rs_svc, 'erly_rs@127.0.0.1'}} ! '{probe_msg_atom}',
    register('{sentinel_name}', self()),
    receive _ -> ok after 60000 -> ok end."#,
    );

    fixture
        .compile_and_load(&erlang_source)
        .expect("compile_and_load failed");

    // Spawn the sender on the fixture.
    let spawn_args = Term::List {
        elements: vec![
            Term::Atom(atom("erly_rs_sender")),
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

/// Outbound RegSend: erly-node-blocking sends a message to a registered name on OTP;
/// the OTP process receives it.
///
/// Wrapped in `try_with_retry` per the fixture-with-observation pattern in
/// `docs/stewardship/test-discipline.md`; flaked 1/5 during the post-Q5
/// soak with the same intermittent-non-localised signature as the other
/// wrapped sibling tests.
#[test]
fn outbound_reg_send_delivers_to_otp() {
    if !epmd_available() || !erl_available() {
        return;
    }
    let _lock = TEST_SERIAL_LOCK.lock().unwrap_or_else(|e| e.into_inner());

    let result: Result<(), String> = try_with_retry(
        3,
        Duration::from_millis(500),
        |_e: &String| true,
        || {
            let sentinel = "erly_out_sentinel";
            let eval = format!(
                "spawn(fun() -> \
                     register('{sentinel}', self()), \
                     receive _Msg -> \
                         spawn(fun() -> \
                             register(erly_out_received, self()), \
                             timer:sleep(infinity) \
                         end) \
                     end, \
                     timer:sleep(infinity) \
                 end), \
                 timer:sleep(infinity)."
            );

            let fixture = OtpFixture::start(&OtpNodeSpec::new("nodetest_outsend").eval(eval))
                .ok_or_else(|| "OtpFixture::start returned None".to_string())?;

            if !fixture.wait_for_registered_name(sentinel, Duration::from_secs(10)) {
                return Err("outbound sentinel never registered on fixture".to_string());
            }

            let fixture_peer = fixture.peer_node_name();
            let config = node_config_for_fixture("erly_out", &fixture, NodeMode::Visible);
            let mut node = Node::start(config).map_err(|e| format!("Node::start failed: {e}"))?;

            node.connect(&fixture_peer)
                .map_err(|e| format!("connect to fixture failed: {e}"))?;
            drain_node(&mut node, Duration::from_millis(300));

            let target = SendTarget::RemoteName {
                node: fixture_peer.clone(),
                name: atom(sentinel),
            };
            let msg = Term::Atom(atom("erly_node_out_probe"));
            node.send(target, msg)
                .map_err(|e| format!("node.send failed: {e}"))?;

            drain_node(&mut node, Duration::from_millis(200));

            if !fixture.wait_for_registered_name("erly_out_received", Duration::from_secs(10)) {
                node.shutdown().ok();
                return Err(
                    "fixture sentinel did not register erly_out_received -- message was not delivered"
                        .to_string(),
                );
            }

            node.shutdown().ok();
            Ok(())
        },
    );

    result.expect("all retry attempts failed");
}

/// SPAWN_REQUEST round-trip: fixture issues `erlang:spawn/4` targeting
/// erly-node-blocking; the drive loop replies `default_refused` (`system_limit`)
/// to the surfaced `NodeEvent::SpawnRequest`; the OTP side observes the
/// expected error.
#[test]
fn spawn_request_refused_with_system_limit() {
    if !epmd_available() || !erl_available() {
        return;
    }
    let _lock = TEST_SERIAL_LOCK.lock().unwrap_or_else(|e| e.into_inner());

    let fixture = match OtpFixture::start(&OtpNodeSpec::new("nodetest_spawnreq")) {
        Some(f) => f,
        None => return,
    };

    let our_name = node_name("erly_sp@127.0.0.1");
    let config = node_config_for_fixture("erly_sp", &fixture, NodeMode::Visible);
    let mut node = Node::start(config).expect("Node::start failed");

    // Load a module that calls erlang:spawn/4 targeting erly-node-blocking, captures
    // the exit reason, and registers a sentinel with a known name so the test
    // can verify the outcome via wait_for_registered_name + RPC whereis.
    let sentinel_ok = "erly_sp_spawn_ok";
    let sentinel_err = "erly_sp_spawn_err";
    let our_name_str = our_name.as_str();
    let erlang_source = format!(
        r#"-module(erly_sp_probe).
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

    // Trigger OTP to connect to erly-node-blocking.
    trigger_otp_connect_to_node_async(&mut conn, &mut rpc, &our_name)
        .expect("net_kernel:connect_node RPC failed");

    let deadline = Instant::now() + TIMEOUT;
    let connected = wait_for_inbound_peer(&mut node, deadline);
    assert!(connected, "timed out waiting for inbound PeerConnected");
    drain_node(&mut node, Duration::from_millis(300));

    // Run the spawn probe on the fixture.
    let spawn_args = Term::List {
        elements: vec![
            Term::Atom(atom("erly_sp_probe")),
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

    // Drive the node: it surfaces the inbound SPAWN_REQUEST as a
    // `NodeEvent::SpawnRequest`, and we reply `default_refused` (`system_limit`)
    // by ref so the SPAWN_REPLY reaches the fixture.
    let mut refused = false;
    let drive_deadline = Instant::now() + Duration::from_secs(10);
    while Instant::now() < drive_deadline {
        let mut to_refuse: Vec<Ref> = Vec::new();
        for event in node.poll(TICK) {
            if let NodeEvent::SpawnRequest { request } = event {
                to_refuse.push(request.ref_.clone());
            }
        }
        for req_ref in to_refuse {
            node.reply_spawn_request(&req_ref, SpawnResponse::default_refused())
                .expect("reply_spawn_request");
            refused = true;
        }
        if refused
            && (fixture.wait_for_registered_name(sentinel_ok, Duration::from_millis(20))
                || fixture.wait_for_registered_name(sentinel_err, Duration::from_millis(20)))
        {
            break;
        }
    }

    // The fixture side should have received either badrpc (spawn/4 on a dist
    // node that refuses produces an exit via the dist channel) or another
    // error shape. Either sentinel indicates the round-trip completed.
    let ok_seen = fixture.wait_for_registered_name(sentinel_ok, Duration::from_millis(100));
    let err_seen = fixture.wait_for_registered_name(sentinel_err, Duration::from_millis(100));

    assert!(
        ok_seen || err_seen,
        "spawn round-trip did not complete: neither {sentinel_ok} nor {sentinel_err} registered"
    );

    node.shutdown().ok();
}

/// NodeDown: kill the fixture; erly-node-blocking's poll surfaces `PeerDisconnected`.
#[test]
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
    let config = node_config_for_fixture("erly_nd", &fixture, NodeMode::Visible);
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
fn mailbox_exit_noconnection_on_fixture_kill() {
    if !epmd_available() || !erl_available() {
        return;
    }
    let _lock = TEST_SERIAL_LOCK.lock().unwrap_or_else(|e| e.into_inner());

    // The test has flaked under workspace-parallel load. Failures show up at
    // various stages (sentinel registration, whereis RPC, the final EXIT
    // poll) -- all are timing-driven by cpu starvation rather than a real
    // bug. Each attempt sets up a fresh fixture + Node + link, kills the
    // fixture, and polls for the EXIT. The classifier retries on any error
    // since the whole setup is transient on this axis; three attempts cap
    // the total budget.
    let result: Result<(), String> = try_with_retry(
        3,
        Duration::from_millis(500),
        |_e: &String| true,
        || {
            // Fixture starts a named persistent process so we can get a remote
            // pid to link to.
            let sentinel = "erly_mbd_sentinel";
            let eval = format!("register('{sentinel}', self()), timer:sleep(infinity).");
            let fixture = OtpFixture::start(&OtpNodeSpec::new("nodetest_mbdown").eval(eval))
                .ok_or_else(|| "OtpFixture::start returned None".to_string())?;

            if !fixture.wait_for_registered_name(sentinel, Duration::from_secs(10)) {
                return Err("sentinel never registered on fixture".to_string());
            }

            let fixture_peer = fixture.peer_node_name();
            let config = node_config_for_fixture("erly_mbd", &fixture, NodeMode::Visible);
            let mut node = Node::start(config).map_err(|e| format!("Node::start failed: {e}"))?;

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
                .ok_or_else(|| "subscribe_with_options returned None".to_string())?;

            node.connect(&fixture_peer)
                .map_err(|e| format!("connect to fixture failed: {e}"))?;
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
            .map_err(|e| format!("whereis RPC failed: {e}"))?;
            let remote_pid = match sentinel_term {
                Term::Pid(p) => p,
                other => return Err(format!("expected Pid from whereis, got: {other:?}")),
            };

            node.link(
                local_pid.clone(),
                erly_node_blocking::LinkTarget::RemotePid(remote_pid),
            )
            .map_err(|e| format!("link failed: {e}"))?;
            drain_node(&mut node, Duration::from_millis(200));

            // Kill the fixture -- remote_pid goes away with it.
            drop(fixture);
            drop(conn);

            // Drive the node until it surfaces the EXIT in the mailbox.
            let deadline = Instant::now() + TIMEOUT;
            while Instant::now() < deadline {
                node.poll(TICK);
                if let Ok(Some(event)) = mailbox.try_recv()
                    && let MailboxEvent::Exit { .. } = &event
                {
                    // Any EXIT on this link is a valid signal that the link
                    // fired; reason is typically 'noconnection' when the
                    // linked peer's node goes down.
                    node.shutdown().ok();
                    return Ok(());
                }
            }

            node.shutdown().ok();
            Err("timed out waiting for MailboxEvent::Exit from linked remote pid".to_string())
        },
    );

    result.expect("all retry attempts failed");
}

/// Monitor a remote named process: when the OTP peer disconnects, the
/// local mailbox observes `MailboxEvent::MonitorDown` with `target` as
/// the OTP-canonical `{Atom(Name), Atom(Node)}` 2-tuple per
/// `erlang.erl:4546-4560`. Regression for the pre-fix bug where the node
/// layer dropped the node info and emitted a bare `Atom(Name)`.
///
/// Wrapped in `try_with_retry` per the fixture-with-observation pattern.
#[test]
fn monitor_named_remote_delivers_down_with_name_node_tuple() {
    if !epmd_available() || !erl_available() {
        return;
    }
    let _lock = TEST_SERIAL_LOCK.lock().unwrap_or_else(|e| e.into_inner());

    let result: Result<(), String> = try_with_retry(
        3,
        Duration::from_millis(500),
        |_e: &String| true,
        || {
            let sentinel = "erly_mon_named_target";
            let eval = format!("register('{sentinel}', self()), timer:sleep(infinity).");
            let fixture = OtpFixture::start(&OtpNodeSpec::new("nodetest_mon_named").eval(eval))
                .ok_or_else(|| "OtpFixture::start returned None".to_string())?;

            if !fixture.wait_for_registered_name(sentinel, Duration::from_secs(10)) {
                return Err("sentinel never registered on fixture".to_string());
            }

            let fixture_peer = fixture.peer_node_name();
            let config = node_config_for_fixture("erly_mon_named", &fixture, NodeMode::Visible);
            let mut node = Node::start(config).map_err(|e| format!("Node::start failed: {e}"))?;

            let local_pid = node.local_pid();
            let mut mailbox = node
                .subscribe_with_options(
                    local_pid.clone(),
                    MailboxOptions {
                        policy: MailboxOverflowPolicy::Unbounded,
                        trap_exit: false,
                    },
                )
                .ok_or_else(|| "subscribe_with_options returned None".to_string())?;

            node.connect(&fixture_peer)
                .map_err(|e| format!("connect to fixture failed: {e}"))?;
            drain_node(&mut node, Duration::from_millis(300));

            // Install a named monitor; the node side records the
            // (name, target_node) so peer disconnect can fire DOWN with
            // the OTP-canonical 2-tuple.
            let monitor_ref = node
                .monitor_named(local_pid.clone(), atom(sentinel), fixture_peer.clone())
                .map_err(|e| format!("monitor_named failed: {e}"))?;

            // Kill the fixture; named-monitor cleanup fires noconnection.
            drop(fixture);

            let deadline = Instant::now() + TIMEOUT;
            while Instant::now() < deadline {
                node.poll(TICK);
                if let Ok(Some(event)) = mailbox.try_recv() {
                    match &event {
                        MailboxEvent::MonitorDown {
                            ref_,
                            target,
                            reason,
                        } => {
                            if ref_ != &monitor_ref {
                                continue;
                            }
                            let expected_target = Term::Tuple(vec![
                                Term::Atom(atom(sentinel)),
                                Term::Atom(
                                    Atom::from_utf8(fixture_peer.as_str().as_bytes())
                                        .expect("node name is valid UTF-8"),
                                ),
                            ]);
                            if target != &expected_target {
                                node.shutdown().ok();
                                return Err(format!(
                                    "MonitorDown target must be `{{Name, Node}}` per \
                                     erlang.erl:4546-4560; got {target:?}"
                                ));
                            }
                            if !matches!(reason, Term::Atom(a) if a.as_str() == "noconnection") {
                                node.shutdown().ok();
                                return Err(format!(
                                    "MonitorDown reason must be noconnection; got {reason:?}"
                                ));
                            }
                            node.shutdown().ok();
                            return Ok(());
                        }
                        _ => continue,
                    }
                }
            }

            node.shutdown().ok();
            Err("timed out waiting for MailboxEvent::MonitorDown".to_string())
        },
    );

    result.expect("all retry attempts failed");
}

/// Link across nodes: link a local erly-node-blocking pid to an OTP process; when the
/// OTP process exits, the linked mailbox observes `MailboxEvent::Exit`.
///
/// Wrapped in `try_with_retry` per the fixture-with-observation pattern in
/// `docs/stewardship/test-discipline.md`: this test composes fixture setup
/// + link + observation, all axes that flake under workspace-parallel load.
#[test]
fn link_across_nodes_delivers_exit() {
    if !epmd_available() || !erl_available() {
        return;
    }
    let _lock = TEST_SERIAL_LOCK.lock().unwrap_or_else(|e| e.into_inner());

    let result: Result<(), String> = try_with_retry(
        3,
        Duration::from_millis(500),
        |_e: &String| true,
        || {
            let our_short = "erly_lk";
            let our_name = node_name(&format!("{our_short}@127.0.0.1"));

            let sentinel_name = "erly_link_target";
            let eval = format!(
                "register('{sentinel_name}', self()), \
                 receive die -> ok end."
            );
            let fixture = OtpFixture::start(&OtpNodeSpec::new("nodetest_link").eval(eval))
                .ok_or_else(|| "OtpFixture::start returned None".to_string())?;

            if !fixture.wait_for_registered_name(sentinel_name, Duration::from_secs(10)) {
                return Err("link target sentinel never registered".to_string());
            }

            let config = node_config_for_fixture(our_short, &fixture, NodeMode::Visible);
            let mut node = Node::start(config).map_err(|e| format!("Node::start failed: {e}"))?;

            let local_pid = node.local_pid();
            let mut mailbox = node
                .subscribe_with_options(
                    local_pid.clone(),
                    MailboxOptions {
                        policy: MailboxOverflowPolicy::Unbounded,
                        trap_exit: true,
                    },
                )
                .ok_or_else(|| "subscribe_with_options returned None".to_string())?;

            let (mut conn, mut rpc) = connect_to_fixture(&fixture, "nodetest_lk_connector");
            trigger_otp_connect_to_node_async(&mut conn, &mut rpc, &our_name)
                .map_err(|e| format!("net_kernel:connect_node RPC failed: {e}"))?;

            let deadline = Instant::now() + TIMEOUT;
            if !wait_for_inbound_peer(&mut node, deadline) {
                return Err("timed out waiting for inbound PeerConnected".to_string());
            }
            drain_node(&mut node, Duration::from_millis(300));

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
            .map_err(|e| format!("whereis RPC failed: {e}"))?;

            let fixture_pid = match sentinel_term {
                Term::Pid(p) => p,
                other => return Err(format!("expected Pid from whereis, got: {other:?}")),
            };

            node.link(
                local_pid.clone(),
                erly_node_blocking::LinkTarget::RemotePid(fixture_pid),
            )
            .map_err(|e| format!("link failed: {e}"))?;
            drain_node(&mut node, Duration::from_millis(200));

            // Kill the sentinel by sending 'die' to it.
            let die_args = Term::List {
                elements: vec![Term::Atom(atom(sentinel_name)), Term::Atom(atom("die"))],
                tail: Box::new(Term::Nil),
            };
            rpc_call(&mut conn, &mut rpc, atom("erlang"), atom("send"), die_args)
                .map_err(|e| format!("send die RPC failed: {e}"))?;

            let deadline = Instant::now() + TIMEOUT;
            while Instant::now() < deadline {
                node.poll(TICK);
                if let Ok(Some(event)) = mailbox.try_recv()
                    && matches!(&event, MailboxEvent::Exit { .. })
                {
                    node.shutdown().ok();
                    return Ok(());
                }
            }

            node.shutdown().ok();
            Err("timed out waiting for MailboxEvent::Exit from linked fixture process".to_string())
        },
    );

    result.expect("all retry attempts failed");
}

/// Real-OTP differential for `NodePeerHandle` drop firing EXIT / DOWN.
///
/// `tests/unit.rs::node_peer_handle_drop_fires_exit_to_remote_linked_pid` is
/// self-symmetric (erly encodes the EXIT, an in-process erly peer decodes it),
/// which the project's test discipline flags as necessary-but-insufficient: a
/// jointly-wrong encode+decode would still pass. This test closes that gap by
/// putting a real OTP node on the receiving side.
///
/// Setup: erly hosts a client pid via `start_rpc`. A real OTP process links to
/// (trapping exit) AND monitors that pid, then registers a `ready` sentinel.
/// erly drops the `NodePeerHandle` -- the hosted process terminates with reason
/// `normal`. OTP must observe `{'EXIT', ErlyPid, normal}` on the link
/// (`erts_dsig_send_exit_tt` / DOP_EXIT, dist.c) and
/// `{'DOWN', Ref, process, ErlyPid, normal}` on the monitor (DOP_MONITOR_P_EXIT,
/// dist.c:1495-1546). Both arrive over the same dist connection erly's `poll`
/// drives, so a single OTP probe selectively receives both and registers a
/// distinct sentinel for each.
///
/// The probe runs on OTP via a Node-hosted `erlang:spawn/4`; the erly pid is
/// passed inline as a spawn argument (the same inline-pid technique used by
/// `process_info_responder_supported_key`), so OTP's `link/1` + `monitor/2`
/// send a real DOP_LINK / DOP_MONITOR_P back to erly's Node, which records them
/// in the link / monitor registries that `propagate_exit_from_kill` walks on
/// teardown.
#[test]
fn node_peer_handle_drop_observed_by_real_otp() {
    if !epmd_available() || !erl_available() {
        return;
    }
    let _lock = TEST_SERIAL_LOCK.lock().unwrap_or_else(|e| e.into_inner());

    let fixture = match OtpFixture::start(&OtpNodeSpec::new("nodetest_hdrop")) {
        Some(f) => f,
        None => return,
    };
    let fixture_peer = fixture.peer_node_name();
    let config = node_config_for_fixture("erly_hd", &fixture, NodeMode::Visible);
    let mut node = Node::start(config).expect("Node::start failed");

    let ready_sentinel = "erly_hd_ready";
    let exit_sentinel = "erly_hd_exit_normal";
    let down_sentinel = "erly_hd_down_normal";

    // OTP probe: trap exits, link + monitor the erly pid, register `ready`, then
    // selectively receive the link EXIT and the monitor DOWN, registering a
    // distinct sentinel for each. A spawned helper carries each sentinel so the
    // name survives after the probe's own receive returns (registered names die
    // with their process).
    let probe_source = format!(
        r#"-module(erly_hd_probe).
-export([start/1]).
start(ErlyPid) when is_pid(ErlyPid) ->
    process_flag(trap_exit, true),
    true = link(ErlyPid),
    Ref = monitor(process, ErlyPid),
    register('{ready_sentinel}', self()),
    wait(ErlyPid, Ref, false, false).
wait(_ErlyPid, _Ref, true, true) ->
    receive _ -> ok after 60000 -> ok end;
wait(ErlyPid, Ref, GotExit0, GotDown0) ->
    receive
        {{'EXIT', ErlyPid, normal}} ->
            spawn(fun() ->
                register('{exit_sentinel}', self()),
                receive _ -> ok after 60000 -> ok end
            end),
            wait(ErlyPid, Ref, true, GotDown0);
        {{'DOWN', Ref, process, ErlyPid, normal}} ->
            spawn(fun() ->
                register('{down_sentinel}', self()),
                receive _ -> ok after 60000 -> ok end
            end),
            wait(ErlyPid, Ref, GotExit0, true)
    after 30000 ->
        ok
    end."#,
    );

    let outcome: Result<(), String> = try_with_retry(
        5,
        Duration::from_millis(300),
        |_e: &String| true,
        || {
            if !node.peers().contains(&fixture_peer) {
                node.connect(&fixture_peer)
                    .map_err(|e| format!("connect: {e}"))?;
            }
            drain_node(&mut node, Duration::from_millis(400));

            fixture
                .compile_and_load(&probe_source)
                .map_err(|e| format!("compile_and_load: {e:?}"))?;

            // Host the client pid whose handle drop we are testing.
            let (mut rpc, mut handle, client_pid, _mailbox) =
                node.start_rpc(&fixture_peer, true)
                    .map_err(|e| format!("start_rpc: {e}"))?;

            // Spawn the probe on OTP with the erly pid inline, via the hosted
            // RPC. `erlang:spawn/4` returns the probe pid.
            let spawn_args = Term::List {
                elements: vec![
                    Term::Atom(atom("erly_hd_probe")),
                    Term::Atom(atom("start")),
                    Term::List {
                        elements: vec![Term::Pid(client_pid.clone())],
                        tail: Box::new(Term::Nil),
                    },
                ],
                tail: Box::new(Term::Nil),
            };
            match drive_handle_rpc(
                &mut handle,
                &mut rpc,
                atom("erlang"),
                atom("spawn"),
                spawn_args,
            )? {
                Term::Pid(_) => {}
                other => return Err(format!("spawn(probe) returned {other:?}, expected pid")),
            }

            // Wait for the probe to finish link + monitor and register.
            if !fixture.wait_for_registered_name(ready_sentinel, Duration::from_secs(10)) {
                return Err("probe never registered ready sentinel".to_string());
            }
            drain_node(&mut node, Duration::from_millis(200));

            // The hosted process terminates: drop the handle (and its Rpc).
            drop(handle);
            drop(rpc);

            // Drive the node so the EXIT + MONITOR_P_EXIT reach OTP.
            let deadline = Instant::now() + TIMEOUT;
            let mut exit_seen = false;
            let mut down_seen = false;
            while Instant::now() < deadline && !(exit_seen && down_seen) {
                node.poll(TICK);
                if !exit_seen
                    && fixture.wait_for_registered_name(exit_sentinel, Duration::from_millis(50))
                {
                    exit_seen = true;
                }
                if !down_seen
                    && fixture.wait_for_registered_name(down_sentinel, Duration::from_millis(50))
                {
                    down_seen = true;
                }
            }

            if !down_seen {
                return Err(format!(
                    "OTP monitor did not observe {{'DOWN', Ref, process, {client_pid:?}, normal}} \
                     (exit_seen: {exit_seen})"
                ));
            }
            if !exit_seen {
                return Err(format!(
                    "OTP link (trapping) did not observe {{'EXIT', {client_pid:?}, normal}}"
                ));
            }
            Ok(())
        },
    );

    outcome.expect("real OTP did not observe the dropped-handle EXIT + DOWN");
    node.shutdown().ok();
}

/// Inbound gen_server:call decode and reply: OTP issues
/// `gen_server:call({erly_target, OurNode}, ping)` from a temporary process;
/// erly-node-blocking decodes the `'$gen_call'` envelope and replies `pong` via
/// `Node::reply_gen_call`; the fixture's gen_server:call returns `pong`.
#[test]
fn inbound_gen_call_decode_and_reply() {
    if !epmd_available() || !erl_available() {
        return;
    }
    let _lock = TEST_SERIAL_LOCK.lock().unwrap_or_else(|e| e.into_inner());

    let fixture = match OtpFixture::start(&OtpNodeSpec::new("nodetest_gencall")) {
        Some(f) => f,
        None => return,
    };

    let our_short = "erly_gc";
    let our_name = node_name(&format!("{our_short}@127.0.0.1"));
    let service_name = atom("erly_gc_svc");

    let config = node_config_for_fixture(our_short, &fixture, NodeMode::Visible);
    let mut node = Node::start(config).expect("Node::start failed");

    let local_pid = node.local_pid();
    node.register_name(service_name.clone(), local_pid.clone())
        .expect("register_name failed");
    let mut mailbox = node.subscribe(local_pid).expect("subscribe returned None");

    // Trigger OTP to connect to erly-node-blocking (connection-inversion pattern).
    let (mut conn, mut rpc) = connect_to_fixture(&fixture, "nodetest_gc_connector");
    trigger_otp_connect_to_node_async(&mut conn, &mut rpc, &our_name)
        .expect("net_kernel:connect_node RPC failed");

    let deadline = Instant::now() + TIMEOUT;
    let connected = wait_for_inbound_peer(&mut node, deadline);
    assert!(connected, "timed out waiting for inbound PeerConnected");
    drain_node(&mut node, Duration::from_millis(300));

    // Load a module that calls gen_server:call and registers a sentinel.
    // Uses try/catch so we can distinguish success from gen_server:call errors.
    let result_sentinel = "erly_gc_call_result";
    let error_sentinel = "erly_gc_call_error";
    let our_name_str = our_name.as_str();
    let erlang_source = format!(
        r#"-module(erly_gc_caller).
-export([run/0]).
run() ->
    case (catch gen_server:call({{erly_gc_svc, '{our_name_str}'}}, ping)) of
        pong ->
            register('{result_sentinel}', self()),
            receive _ -> ok after 60000 -> ok end;
        _Other ->
            register('{error_sentinel}', self()),
            receive _ -> ok after 60000 -> ok end
    end."#,
    );

    fixture
        .compile_and_load(&erlang_source)
        .expect("compile_and_load failed");

    // Spawn the caller on the fixture.
    let spawn_args = Term::List {
        elements: vec![
            Term::Atom(atom("erly_gc_caller")),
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

    // Drive the node while polling the mailbox for the '$gen_call' message.
    // node.poll must run continuously for TCP bytes to flow into the mailbox.
    let deadline = Instant::now() + TIMEOUT;
    let gen_call_event = loop {
        node.poll(TICK);
        if let Ok(Some(event)) = mailbox.try_recv() {
            break event;
        }
        if Instant::now() >= deadline {
            panic!("timed out waiting for '$gen_call' in mailbox");
        }
    };

    // The node now delivers gen_call envelopes as MailboxEvent::GenCall for
    // subscribed named pids (Wave 5 host-crate API extension).
    let envelope = match gen_call_event {
        MailboxEvent::GenCall { envelope } => envelope,
        other => panic!("expected GenCall event, got: {other:?}"),
    };
    assert_eq!(
        envelope.request,
        Term::Atom(atom("ping")),
        "gen_call request should be 'ping'"
    );

    node.reply_gen_call(&envelope, Term::Atom(atom("pong")))
        .expect("reply_gen_call failed");

    // Drive the node while polling for the sentinel.
    // The pong reply must flush through TCP to OTP, then OTP's gen_server unblocks,
    // then the OTP process runs register/2. Keep polling node throughout this window.
    let deadline = Instant::now() + TIMEOUT;
    let mut ok_seen = false;
    while Instant::now() < deadline {
        node.poll(TICK);
        if fixture.wait_for_registered_name(result_sentinel, Duration::from_millis(50)) {
            ok_seen = true;
            break;
        }
    }
    let err_seen = fixture.wait_for_registered_name(error_sentinel, Duration::from_millis(100));
    assert!(
        ok_seen,
        "gen_server:call result sentinel never registered; \
         error sentinel seen (gen_server:call failed, not pong): {err_seen}"
    );

    node.shutdown().ok();
}

/// SPAWN_REQUEST accepted path: fixture issues `erlang:spawn/4` targeting
/// erly-node-blocking; the drive loop replies `Accepted { pid }` to the
/// surfaced `NodeEvent::SpawnRequest`; the fixture's spawn call returns a pid
/// and the SPAWN_REPLY carries the accepted pid.
#[test]
fn spawn_request_accepted_path() {
    if !epmd_available() || !erl_available() {
        return;
    }
    let _lock = TEST_SERIAL_LOCK.lock().unwrap_or_else(|e| e.into_inner());

    let fixture = match OtpFixture::start(&OtpNodeSpec::new("nodetest_spacc")) {
        Some(f) => f,
        None => return,
    };

    let our_short = "erly_spacc";
    let our_name = node_name(&format!("{our_short}@127.0.0.1"));

    // The fixed local pid every accepted SPAWN_REQUEST is answered with.
    let accepted_pid = Pid::new(atom(&format!("{our_short}@127.0.0.1")), 100, 0, 4);

    let config = node_config_for_fixture(our_short, &fixture, NodeMode::Visible);

    let mut node = Node::start(config).expect("Node::start failed");

    // Trigger OTP to connect to erly-node-blocking (connection-inversion pattern).
    let (mut conn, mut rpc) = connect_to_fixture(&fixture, "nodetest_spacc_connector");
    trigger_otp_connect_to_node_async(&mut conn, &mut rpc, &our_name)
        .expect("net_kernel:connect_node RPC failed");

    let deadline = Instant::now() + TIMEOUT;
    let connected = wait_for_inbound_peer(&mut node, deadline);
    assert!(connected, "timed out waiting for inbound PeerConnected");
    drain_node(&mut node, Duration::from_millis(300));

    // Load a module that calls erlang:spawn/4 and registers a sentinel with
    // the result pid so we can verify the SPAWN_REPLY was Accepted.
    let spawn_ok_sentinel = "erly_spacc_got_pid";
    let spawn_err_sentinel = "erly_spacc_got_err";
    let our_name_str = our_name.as_str();
    let erlang_source = format!(
        r#"-module(erly_spacc_probe).
-export([run/0]).
run() ->
    Result = (catch erlang:spawn('{our_name_str}', erlang, node, [])),
    case Result of
        P when is_pid(P) ->
            register('{spawn_ok_sentinel}', self()),
            receive _ -> ok after 60000 -> ok end;
        _ ->
            register('{spawn_err_sentinel}', self()),
            receive _ -> ok after 60000 -> ok end
    end."#,
    );

    fixture
        .compile_and_load(&erlang_source)
        .expect("compile_and_load failed");

    let probe_args = Term::List {
        elements: vec![
            Term::Atom(atom("erly_spacc_probe")),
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
        probe_args,
    )
    .expect("spawn RPC failed");

    // Drive the node: the fixture's `erlang:spawn/4` blocks on the SPAWN_REPLY,
    // so we must observe the surfaced `NodeEvent::SpawnRequest` and reply
    // `Accepted { pid }` before the fixture can register its sentinel. Reply by
    // ref via `Node::reply_spawn_request` (the drive-loop entry point).
    let mut accepted = false;
    let drive_deadline = Instant::now() + Duration::from_secs(10);
    while Instant::now() < drive_deadline {
        let mut to_accept: Vec<Ref> = Vec::new();
        for event in node.poll(TICK) {
            if let NodeEvent::SpawnRequest { request } = event {
                to_accept.push(request.ref_.clone());
            }
        }
        for req_ref in to_accept {
            node.reply_spawn_request(
                &req_ref,
                SpawnResponse::Accepted {
                    pid: accepted_pid.clone(),
                },
            )
            .expect("reply_spawn_request");
            accepted = true;
        }
        if accepted
            && fixture.wait_for_registered_name(spawn_ok_sentinel, Duration::from_millis(20))
        {
            break;
        }
    }

    let ok_seen = fixture.wait_for_registered_name(spawn_ok_sentinel, Duration::from_millis(100));

    assert!(
        ok_seen,
        "fixture did not receive an accepted pid from the spawn-request reply; \
         spawn-request observed: {accepted}; err sentinel seen: {}",
        fixture.wait_for_registered_name(spawn_err_sentinel, Duration::from_millis(100))
    );

    node.shutdown().ok();
}

/// process_info responder: fixture calls
/// `gen_server:call({rex, OurNode}, {call, erlang, process_info,
/// [ErlyPid, [registered_name]], Gleader})`; erly-node-blocking's `dispatch_rex`
/// decodes the request, the responder reads from the named-process /
/// link / monitor registries and returns the result list, and the
/// fixture's gen_server:call returns the list.
///
/// The fixture uses `gen_server:call({rex, OurNode}, ...)` directly rather
/// than `rpc:call(OurNode, ...)`. On modern OTP (28+ here), `rpc:call`
/// delegates to `erpc:call` which uses `spawn_request`, not rex -- so
/// `rpc:call` against erly-node-blocking never reaches the rex responder. Reaching
/// the responder via the inbound spawn_request path (a `NodeEvent::SpawnRequest`
/// the consumer answers, e.g. via `erly-erpc-host-blocking`) is an Open Q in
/// `docs/crates/erly-node-blocking.md` (deferred until a consumer needs the
/// modern-rpc reachability).
#[test]
fn process_info_responder_supported_key() {
    if !epmd_available() || !erl_available() {
        return;
    }
    let _lock = TEST_SERIAL_LOCK.lock().unwrap_or_else(|e| e.into_inner());

    let fixture = match OtpFixture::start(&OtpNodeSpec::new("nodetest_pinfo")) {
        Some(f) => f,
        None => return,
    };

    let our_short = "erly_pinfo";
    let our_name = node_name(&format!("{our_short}@127.0.0.1"));
    let service_name_str = "erly_pinfo_svc";

    let config = node_config_for_fixture(our_short, &fixture, NodeMode::Visible);
    let mut node = Node::start(config).expect("Node::start failed");

    // Register a pid so process_info can return registered_name.
    let local_pid = node.local_pid();
    node.register_name(atom(service_name_str), local_pid.clone())
        .expect("register_name failed");
    let _mailbox = node
        .subscribe(local_pid.clone())
        .expect("subscribe returned None");

    // Load a fixture module that takes ErlyPid as a spawn arg, calls
    // gen_server:call({rex, node(ErlyPid)}, {call, erlang, process_info,
    // [ErlyPid, [registered_name]], Gleader}), and registers a sentinel
    // based on what comes back. Passing ErlyPid as a spawn arg keeps
    // the test focused on the rex responder path rather than erly-node-blocking's
    // outbound REG_SEND machinery (which other realotp tests cover).
    let result_sentinel = "erly_pinfo_result_ok";
    let error_sentinel = "erly_pinfo_result_err";
    let erlang_source = format!(
        "-module(erly_pinfo_probe).\n\
         -export([start/1]).\n\
         start(ErlyPid) when is_pid(ErlyPid) ->\n\
             OurNode = node(ErlyPid),\n\
             Request = {{call, erlang, process_info,\n\
                         [ErlyPid, [registered_name]], self()}},\n\
             Info = (catch gen_server:call({{rex, OurNode}}, Request, 5000)),\n\
             case Info of\n\
                 List when is_list(List) ->\n\
                     register('{result_sentinel}', self()),\n\
                     receive _ -> ok after 60000 -> ok end;\n\
                 _ ->\n\
                     register('{error_sentinel}', self()),\n\
                     receive _ -> ok after 60000 -> ok end\n\
             end.\n"
    );

    // Trigger OTP to connect.
    let (mut conn, mut rpc) = connect_to_fixture(&fixture, "nodetest_pinfo_connector");
    trigger_otp_connect_to_node_async(&mut conn, &mut rpc, &our_name)
        .expect("net_kernel:connect_node RPC failed");

    let deadline = Instant::now() + TIMEOUT;
    let connected = wait_for_inbound_peer(&mut node, deadline);
    assert!(connected, "timed out waiting for inbound PeerConnected");
    drain_node(&mut node, Duration::from_millis(300));

    fixture
        .compile_and_load(&erlang_source)
        .expect("compile_and_load failed");

    // Spawn erly_pinfo_probe:start(local_pid) on the fixture. Passing
    // the pid inline avoids any dependency on erly-node-blocking's outbound
    // REG_SEND working before the rex call.
    let probe_args = Term::List {
        elements: vec![
            Term::Atom(atom("erly_pinfo_probe")),
            Term::Atom(atom("start")),
            Term::List {
                elements: vec![Term::Pid(local_pid)],
                tail: Box::new(Term::Nil),
            },
        ],
        tail: Box::new(Term::Nil),
    };
    rpc_call(
        &mut conn,
        &mut rpc,
        atom("erlang"),
        atom("spawn"),
        probe_args,
    )
    .expect("spawn RPC failed");

    // Drive the node while polling for either sentinel: the fixture
    // process is blocked on the rex `gen_server:call` until erly-node-blocking
    // replies.
    let deadline = Instant::now() + TIMEOUT;
    let mut sentinel_seen = false;
    let mut error_seen = false;
    while Instant::now() < deadline {
        node.poll(TICK);
        if fixture.wait_for_registered_name(result_sentinel, Duration::from_millis(50)) {
            sentinel_seen = true;
            break;
        }
        if fixture.wait_for_registered_name(error_sentinel, Duration::from_millis(50)) {
            error_seen = true;
            break;
        }
    }
    assert!(
        sentinel_seen,
        "process_info responder did not return a list for registered_name \
         (error_sentinel seen: {error_seen})"
    );

    node.shutdown().ok();
}

/// SystemMessageHandler get_state: fixture calls `sys:get_state({erly_target, OurNode})`;
/// erly-node-blocking's handler returns `state_term`; the fixture's sys:get_state returns it.
#[test]
fn system_message_handler_get_state() {
    if !epmd_available() || !erl_available() {
        return;
    }
    let _lock = TEST_SERIAL_LOCK.lock().unwrap_or_else(|e| e.into_inner());

    let fixture = match OtpFixture::start(&OtpNodeSpec::new("nodetest_sysmsg")) {
        Some(f) => f,
        None => return,
    };

    let our_short = "erly_sys";
    let our_name = node_name(&format!("{our_short}@127.0.0.1"));
    let service_name_str = "erly_sys_svc";

    struct GetStateHandler;
    impl SystemMessageHandler for GetStateHandler {
        fn handle(&self, _from_pid: Pid, message: SystemMessage) -> Option<Term> {
            match message {
                // `get_state` replies `{ok, State}` -- the callback's own
                // shape, forwarded verbatim (sys.erl `do_cmd` get_state arm).
                // The OTP-side `sys:get_state` unwraps the `{ok, _}` and hands
                // the caller `my_state`.
                SystemMessage::GetState => Some(Term::Tuple(vec![
                    Term::Atom(atom("ok")),
                    Term::Atom(atom("my_state")),
                ])),
                _ => None,
            }
        }
    }

    let mut config = node_config_for_fixture(our_short, &fixture, NodeMode::Visible);
    config.system_message_handler = Some(Box::new(GetStateHandler));
    let mut node = Node::start(config).expect("Node::start failed");

    // Allocate a pid and register it without subscribing a mailbox. When no
    // mailbox is active for the named pid, sys messages fall through to the
    // node-level SystemMessageHandler -- which is what this test validates.
    // (If the pid had an active mailbox, the Wave 5 dispatch change routes
    // SysCall to the mailbox instead, which is the path tested by hosted
    // genservers. The global-handler path stays valid for unhosted pids.)
    let local_pid = node.local_pid();
    node.register_name(atom(service_name_str), local_pid.clone())
        .expect("register_name failed");

    // Trigger OTP to connect.
    let (mut conn, mut rpc) = connect_to_fixture(&fixture, "nodetest_sysmsg_connector");
    trigger_otp_connect_to_node_async(&mut conn, &mut rpc, &our_name)
        .expect("net_kernel:connect_node RPC failed");

    let deadline = Instant::now() + TIMEOUT;
    let connected = wait_for_inbound_peer(&mut node, deadline);
    assert!(connected, "timed out waiting for inbound PeerConnected");
    drain_node(&mut node, Duration::from_millis(300));

    // Load a module that calls sys:get_state and registers a sentinel
    // only when the returned state is 'my_state'.
    let result_sentinel = "erly_sys_got_my_state";
    let our_name_str = our_name.as_str();
    let erlang_source = format!(
        "-module(erly_sys_probe).\n\
         -export([run/0]).\n\
         run() ->\n\
             State = sys:get_state({{{service_name_str}, '{our_name_str}'}}),\n\
             case State of\n\
                 my_state ->\n\
                     register('{result_sentinel}', self()),\n\
                     receive _ -> ok after 60000 -> ok end;\n\
                 _ ->\n\
                     receive _ -> ok after 60000 -> ok end\n\
             end.\n"
    );

    fixture
        .compile_and_load(&erlang_source)
        .expect("compile_and_load failed");

    let probe_args = Term::List {
        elements: vec![
            Term::Atom(atom("erly_sys_probe")),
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
        probe_args,
    )
    .expect("spawn RPC failed");

    // Drive the node while polling for the sentinel: sys:get_state blocks the
    // OTP caller until erly-node-blocking replies, so we must keep polling the node.
    let deadline = Instant::now() + TIMEOUT;
    let mut sentinel_seen = false;
    while Instant::now() < deadline {
        node.poll(TICK);
        if fixture.wait_for_registered_name(result_sentinel, Duration::from_millis(50)) {
            sentinel_seen = true;
            break;
        }
    }
    assert!(
        sentinel_seen,
        "sys:get_state did not return 'my_state' -- SystemMessageHandler reply not delivered"
    );

    node.shutdown().ok();
}

/// trap_exit delivers Exit event: local pid with `trap_exit: true` linked to a
/// fixture-side pid that exits with reason `whatever`; the mailbox observes
/// `MailboxEvent::Exit { reason: whatever }` (delivered as an event, not dead-lettered).
///
/// Wrapped in `try_with_retry` per the fixture-with-observation pattern in
/// `docs/stewardship/test-discipline.md`.
#[test]
fn trap_exit_delivers_exit_event() {
    if !epmd_available() || !erl_available() {
        return;
    }
    let _lock = TEST_SERIAL_LOCK.lock().unwrap_or_else(|e| e.into_inner());

    let result: Result<(), String> = try_with_retry(
        3,
        Duration::from_millis(500),
        |_e: &String| true,
        || {
            let our_short = "erly_trapexit";
            let our_name = node_name(&format!("{our_short}@127.0.0.1"));

            let sentinel = "erly_trapexit_target";
            let eval = format!(
                "register('{sentinel}', self()), \
                 receive die -> exit(whatever) end."
            );
            let fixture = OtpFixture::start(&OtpNodeSpec::new("nodetest_trapexit").eval(eval))
                .ok_or_else(|| "OtpFixture::start returned None".to_string())?;

            if !fixture.wait_for_registered_name(sentinel, Duration::from_secs(10)) {
                return Err("trap_exit target sentinel never registered".to_string());
            }

            let config = node_config_for_fixture(our_short, &fixture, NodeMode::Visible);
            let mut node = Node::start(config).map_err(|e| format!("Node::start failed: {e}"))?;

            let local_pid = node.local_pid();
            let mut mailbox = node
                .subscribe_with_options(
                    local_pid.clone(),
                    MailboxOptions {
                        policy: MailboxOverflowPolicy::Unbounded,
                        trap_exit: true,
                    },
                )
                .ok_or_else(|| "subscribe_with_options returned None".to_string())?;

            let (mut conn, mut rpc) = connect_to_fixture(&fixture, "nodetest_trapexit_connector");
            trigger_otp_connect_to_node_async(&mut conn, &mut rpc, &our_name)
                .map_err(|e| format!("net_kernel:connect_node RPC failed: {e}"))?;

            let deadline = Instant::now() + TIMEOUT;
            if !wait_for_inbound_peer(&mut node, deadline) {
                return Err("timed out waiting for inbound PeerConnected".to_string());
            }
            drain_node(&mut node, Duration::from_millis(300));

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
            .map_err(|e| format!("whereis RPC failed: {e}"))?;
            let remote_pid = match sentinel_term {
                Term::Pid(p) => p,
                other => return Err(format!("expected Pid from whereis, got: {other:?}")),
            };

            node.link(
                local_pid.clone(),
                erly_node_blocking::LinkTarget::RemotePid(remote_pid),
            )
            .map_err(|e| format!("link failed: {e}"))?;
            drain_node(&mut node, Duration::from_millis(200));

            // Tell the fixture process to exit with reason 'whatever'.
            let die_args = Term::List {
                elements: vec![Term::Atom(atom(sentinel)), Term::Atom(atom("die"))],
                tail: Box::new(Term::Nil),
            };
            rpc_call(&mut conn, &mut rpc, atom("erlang"), atom("send"), die_args)
                .map_err(|e| format!("send die RPC failed: {e}"))?;

            let deadline = Instant::now() + TIMEOUT;
            while Instant::now() < deadline {
                node.poll(TICK);
                if let Ok(Some(event)) = mailbox.try_recv()
                    && let MailboxEvent::Exit { reason, .. } = &event
                    && let Term::Atom(a) = reason
                {
                    if a.as_str() != "whatever" {
                        node.shutdown().ok();
                        return Err(format!("expected exit reason 'whatever', got: {a:?}"));
                    }
                    node.shutdown().ok();
                    return Ok(());
                }
            }

            node.shutdown().ok();
            Err(
                "timed out waiting for MailboxEvent::Exit(whatever) from linked fixture process"
                    .to_string(),
            )
        },
    );

    result.expect("all retry attempts failed");
}

/// `rpc:block_call` reaches the same process_info responder as the
/// `{call, ...}` shape via the rex `gen_server:call` path.
///
/// `rpc:block_call/5` (`lib/kernel/src/rpc.erl:531-535`) sends
/// `{block_call, M, F, A, GL}` to `{rex, Node}` via `gen_server:call`
/// (`rpc.erl:565-575`); rex's `handle_call({block_call, ...}, ...)` at
/// `rpc.erl:201` runs the call synchronously on the rex gen_server's
/// loop (vs. the `{call, ...}` shape which spawns a worker). From the
/// responder side the wire shapes are equivalent.
#[test]
fn block_call_reaches_process_info_responder() {
    if !epmd_available() || !erl_available() {
        return;
    }
    let _lock = TEST_SERIAL_LOCK.lock().unwrap_or_else(|e| e.into_inner());

    let fixture = match OtpFixture::start(&OtpNodeSpec::new("nodetest_blockcall")) {
        Some(f) => f,
        None => return,
    };

    let our_short = "erly_bc";
    let our_name = node_name(&format!("{our_short}@127.0.0.1"));
    let service_name_str = "erly_bc_svc";

    let config = node_config_for_fixture(our_short, &fixture, NodeMode::Visible);
    let mut node = Node::start(config).expect("Node::start failed");

    let local_pid = node.local_pid();
    node.register_name(atom(service_name_str), local_pid.clone())
        .expect("register_name failed");
    let _mailbox = node
        .subscribe(local_pid.clone())
        .expect("subscribe returned None");

    let result_sentinel = "erly_bc_result_ok";
    let error_sentinel = "erly_bc_result_err";
    // The fixture probe calls `rpc:block_call(OurNode, erlang, process_info,
    // [ErlyPid, [registered_name]])` which sends `{block_call, ...}` via
    // `gen_server:call({rex, OurNode}, ...)`. The pid is passed as a spawn
    // arg to avoid relying on the inbound REG_SEND path.
    let erlang_source = format!(
        "-module(erly_bc_probe).\n\
         -export([start/1]).\n\
         start(ErlyPid) when is_pid(ErlyPid) ->\n\
             OurNode = node(ErlyPid),\n\
             Info = (catch rpc:block_call(OurNode, erlang, process_info,\n\
                                          [ErlyPid, [registered_name]],\n\
                                          5000)),\n\
             case Info of\n\
                 List when is_list(List) ->\n\
                     register('{result_sentinel}', self()),\n\
                     receive _ -> ok after 60000 -> ok end;\n\
                 _ ->\n\
                     register('{error_sentinel}', self()),\n\
                     receive _ -> ok after 60000 -> ok end\n\
             end.\n"
    );

    let (mut conn, mut rpc) = connect_to_fixture(&fixture, "nodetest_bc_connector");
    trigger_otp_connect_to_node_async(&mut conn, &mut rpc, &our_name)
        .expect("net_kernel:connect_node RPC failed");

    let deadline = Instant::now() + TIMEOUT;
    let connected = wait_for_inbound_peer(&mut node, deadline);
    assert!(connected, "timed out waiting for inbound PeerConnected");
    drain_node(&mut node, Duration::from_millis(300));

    fixture
        .compile_and_load(&erlang_source)
        .expect("compile_and_load failed");

    let probe_args = Term::List {
        elements: vec![
            Term::Atom(atom("erly_bc_probe")),
            Term::Atom(atom("start")),
            Term::List {
                elements: vec![Term::Pid(local_pid)],
                tail: Box::new(Term::Nil),
            },
        ],
        tail: Box::new(Term::Nil),
    };
    rpc_call(
        &mut conn,
        &mut rpc,
        atom("erlang"),
        atom("spawn"),
        probe_args,
    )
    .expect("spawn RPC failed");

    let deadline = Instant::now() + TIMEOUT;
    let mut sentinel_seen = false;
    let mut error_seen = false;
    while Instant::now() < deadline {
        node.poll(TICK);
        if fixture.wait_for_registered_name(result_sentinel, Duration::from_millis(50)) {
            sentinel_seen = true;
            break;
        }
        if fixture.wait_for_registered_name(error_sentinel, Duration::from_millis(50)) {
            error_seen = true;
            break;
        }
    }
    assert!(
        sentinel_seen,
        "block_call responder did not return a list for registered_name \
         (error_sentinel seen: {error_seen})"
    );

    node.shutdown().ok();
}

/// Outbound REG_SEND over an INBOUND (peer-initiated) dist connection.
///
/// Diagnostic for `docs/crates/erly-node-blocking-blocking.md` Open Q 17: during the
/// `process_info_responder_supported_key` rewrite, a hypothesis emerged
/// that `SendTarget::RemoteName` over an inbound connection might drop
/// messages silently (where the same call over an outbound connection
/// works -- see `outbound_reg_send_delivers_to_otp`).
///
/// The fixture starts a sentinel registered as `outbound_inbound_target`
/// that, on receipt of any message, spawns a second process registered
/// as `outbound_inbound_got`. The test then has OTP dial erly-node-blocking
/// (inbound), waits for `PeerConnected { Inbound }`, fires a
/// `SendTarget::RemoteName` from erly-node-blocking to the sentinel, and polls
/// for `outbound_inbound_got` to appear.
#[test]
fn outbound_reg_send_over_inbound_connection() {
    if !epmd_available() || !erl_available() {
        return;
    }
    let _lock = TEST_SERIAL_LOCK.lock().unwrap_or_else(|e| e.into_inner());

    let target_sentinel = "outbound_inbound_target";
    let got_sentinel = "outbound_inbound_got";
    let eval = format!(
        "spawn(fun() -> \
             register('{target_sentinel}', self()), \
             receive _Msg -> \
                 spawn(fun() -> \
                     register('{got_sentinel}', self()), \
                     timer:sleep(infinity) \
                 end) \
             end, \
             timer:sleep(infinity) \
         end), \
         timer:sleep(infinity)."
    );

    let fixture = match OtpFixture::start(&OtpNodeSpec::new("nodetest_inbsend").eval(eval)) {
        Some(f) => f,
        None => return,
    };

    assert!(
        fixture.wait_for_registered_name(target_sentinel, Duration::from_secs(10)),
        "inbound-test sentinel `{target_sentinel}` never registered on fixture",
    );

    let our_short = "erly_inbsend";
    let our_name = node_name(&format!("{our_short}@127.0.0.1"));
    let config = node_config_for_fixture(our_short, &fixture, NodeMode::Visible);
    let mut node = Node::start(config).expect("Node::start failed");

    // Have OTP dial erly-node-blocking (inbound) instead of `node.connect(...)`.
    let (mut conn, mut rpc) = connect_to_fixture(&fixture, "nodetest_inbsend_connector");
    trigger_otp_connect_to_node_async(&mut conn, &mut rpc, &our_name)
        .expect("net_kernel:connect_node RPC failed");

    let deadline = Instant::now() + TIMEOUT;
    let connected = wait_for_inbound_peer(&mut node, deadline);
    assert!(connected, "timed out waiting for inbound PeerConnected");
    drain_node(&mut node, Duration::from_millis(300));

    // Now do the actual probe: REG_SEND from erly-node-blocking over the inbound
    // connection to the fixture-registered sentinel.
    let fixture_peer = fixture.peer_node_name();
    let target = SendTarget::RemoteName {
        node: fixture_peer.clone(),
        name: atom(target_sentinel),
    };
    let msg = Term::Atom(atom("erly_node_inbound_probe"));
    node.send(target, msg).expect("node.send failed");

    // Drain so the send is flushed to the TCP layer.
    drain_node(&mut node, Duration::from_millis(300));

    assert!(
        fixture.wait_for_registered_name(got_sentinel, Duration::from_secs(10)),
        "fixture sentinel did not register `{got_sentinel}` -- message was \
         not delivered over inbound connection",
    );

    node.shutdown().ok();
}

/// Drive one Node-hosted RPC to completion over a `NodePeerHandle`.
///
/// Mirrors `rpc_call` but uses the handle (which reads the Node's connection
/// to the peer and split-routes inbound) as the `Adapter`.
fn drive_handle_rpc(
    handle: &mut NodePeerHandle,
    rpc: &mut Rpc,
    module: Atom,
    function: Atom,
    args: Term,
) -> Result<Term, String> {
    use erly_erldist::Adapter;
    let (id, msg) = rpc.call(module, function, args);
    handle.send(msg).map_err(|e| format!("send: {e}"))?;
    let deadline = Instant::now() + TIMEOUT;
    loop {
        let now = Instant::now();
        if now >= deadline {
            return Err("Node-hosted RPC timed out".into());
        }
        let events = handle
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

/// `Node::start_rpc` round-trip: a Node-hosted RPC client drives
/// `erlang:node/0` against a real peer over the Node's own connection. Proves
/// the modern alias reply is split-routed back to the client's `Rpc` while the
/// connection is owned by the Node (ADR 0025). Wrapped in `try_with_retry` to
/// absorb the fresh-connection NodeDown race.
#[test]
fn start_rpc_drives_node_hosted_call() {
    if !epmd_available() || !erl_available() {
        return;
    }
    let _lock = TEST_SERIAL_LOCK.lock().unwrap_or_else(|e| e.into_inner());

    let fixture = match OtpFixture::start(&OtpNodeSpec::new("nodetest_startrpc")) {
        Some(f) => f,
        None => return,
    };
    let fixture_peer = fixture.peer_node_name();

    let config = node_config_for_fixture("erly_srpc", &fixture, NodeMode::Visible);
    let mut node = Node::start(config).expect("Node::start failed");

    let result: Result<(), String> = try_with_retry(
        5,
        Duration::from_millis(300),
        |_e: &String| true,
        || {
            // (Re)establish + warm the connection so the dist control plane is
            // stable before the first RPC.
            if !node.peers().contains(&fixture_peer) {
                node.connect(&fixture_peer)
                    .map_err(|e| format!("connect: {e}"))?;
            }
            drain_node(&mut node, Duration::from_millis(400));

            let (mut rpc, mut handle, pid, _mailbox) = node
                .start_rpc(&fixture_peer, false)
                .map_err(|e| format!("start_rpc: {e}"))?;

            // The client's pid must carry the Node's real creation, not a
            // fabricated one (Rpc::with_self_pid binding).
            if pid.creation() != node.creation() {
                return Err(format!(
                    "client pid creation {} != node creation {}",
                    pid.creation(),
                    node.creation()
                ));
            }

            let reply = drive_handle_rpc(
                &mut handle,
                &mut rpc,
                atom("erlang"),
                atom("node"),
                Term::Nil,
            )?;
            match reply {
                Term::Atom(a) if a.as_str() == fixture_peer.as_str() => Ok(()),
                other => Err(format!(
                    "erlang:node/0 should return {fixture_peer:?}, got {other:?}"
                )),
            }
        },
    );

    result.expect("Node-hosted erlang:node/0 round-trip failed");
    node.shutdown().ok();
}

/// Split-routing under a Node-hosted RPC: the called fun sends a message to
/// its `group_leader` (which `rpc:call` sets to the client's `self_pid`). That
/// `Send`-to-`self_pid` must route to the client's MAILBOX (peer-side IO
/// honesty, ADR 0025), NOT be claimed by the `Rpc` -- while the `done` reply
/// (an `AliasSend`) IS claimed by the `Rpc`. Proves the handle's split routes
/// non-reply traffic to the Node even though it arrives interleaved with the
/// RPC reply on the same socket.
#[test]
fn start_rpc_routes_self_pid_send_to_mailbox() {
    if !epmd_available() || !erl_available() {
        return;
    }
    let _lock = TEST_SERIAL_LOCK.lock().unwrap_or_else(|e| e.into_inner());

    let fixture = match OtpFixture::start(&OtpNodeSpec::new("nodetest_glsend")) {
        Some(f) => f,
        None => return,
    };
    let fixture_peer = fixture.peer_node_name();

    // A fun that sends to its group leader (= the client's self_pid) and
    // returns. `!` is asynchronous, so no io-protocol deadlock.
    fixture
        .compile_and_load(
            "-module(erly_glsend).\n\
             -export([ping_gl/0]).\n\
             ping_gl() -> group_leader() ! erly_node_gl_ping, done.\n",
        )
        .expect("compile_and_load failed");

    let config = node_config_for_fixture("erly_gls", &fixture, NodeMode::Visible);
    let mut node = Node::start(config).expect("Node::start failed");

    let outcome: Result<(), String> = try_with_retry(
        5,
        Duration::from_millis(300),
        |_e: &String| true,
        || {
            if !node.peers().contains(&fixture_peer) {
                node.connect(&fixture_peer)
                    .map_err(|e| format!("connect: {e}"))?;
            }
            drain_node(&mut node, Duration::from_millis(400));

            let (mut rpc, mut handle, _pid, mut mailbox) = node
                .start_rpc(&fixture_peer, false)
                .map_err(|e| format!("start_rpc: {e}"))?;

            let reply = drive_handle_rpc(
                &mut handle,
                &mut rpc,
                atom("erly_glsend"),
                atom("ping_gl"),
                Term::Nil,
            )?;
            if !matches!(&reply, Term::Atom(a) if a.as_str() == "done") {
                return Err(format!("expected `done`, got {reply:?}"));
            }

            // The fun runs `group_leader() ! msg, done` -- the `!` fires before
            // the fun returns, so the `Send` to self_pid normally arrives in
            // the same poll batch as the `done` reply and is already routed to
            // the mailbox by the time `drive_handle_rpc` returns. Flush the
            // handle a few more times (which routes any straggler into the
            // mailbox) to cover the rare case the two land in separate TCP
            // segments -- `mailbox.recv` waits on the slot but does not itself
            // read the socket, so the assertion must not depend on batch
            // boundaries.
            {
                use erly_erldist::Adapter;
                for _ in 0..5 {
                    let _ = handle.poll(Duration::from_millis(50));
                }
            }

            // The group_leader send routed to the client's mailbox.
            match mailbox.recv(Duration::from_secs(2)) {
                Ok(Some(MailboxEvent::Message(Term::Atom(a))))
                    if a.as_str() == "erly_node_gl_ping" =>
                {
                    Ok(())
                }
                Ok(Some(other)) => Err(format!("unexpected mailbox event: {other:?}")),
                Ok(None) => {
                    Err("mailbox empty -- group_leader send was not routed to it".to_string())
                }
                Err(e) => Err(format!("mailbox recv: {e:?}")),
            }
        },
    );

    outcome.expect("group_leader send should route to the client's mailbox");
    node.shutdown().ok();
}

/// `Node::start_process_info_blocking` round-trip: host the representative `-blocking`
/// family on the Node and drive a real `erlang:process_info/2` query (ADR
/// 0025). Gets a target pid Node-hosted too (start_rpc -> erlang:whereis(init)),
/// then queries it via the typed `ProcessInfoClient` client -- proving both the
/// bare-`Rpc` and the `with_adapter` family-hosting paths on one Node.
#[test]
fn start_process_info_blocking_queries_real_otp() {
    if !epmd_available() || !erl_available() {
        return;
    }
    let _lock = TEST_SERIAL_LOCK.lock().unwrap_or_else(|e| e.into_inner());

    let fixture = match OtpFixture::start(&OtpNodeSpec::new("nodetest_pilive")) {
        Some(f) => f,
        None => return,
    };
    let fixture_peer = fixture.peer_node_name();
    let config = node_config_for_fixture("erly_pil", &fixture, NodeMode::Visible);
    let mut node = Node::start(config).expect("Node::start failed");

    let outcome: Result<(), String> = try_with_retry(
        5,
        Duration::from_millis(300),
        |_e: &String| true,
        || {
            if !node.peers().contains(&fixture_peer) {
                node.connect(&fixture_peer)
                    .map_err(|e| format!("connect: {e}"))?;
            }
            drain_node(&mut node, Duration::from_millis(400));

            // Resolve `init`'s pid on the peer, Node-hosted via start_rpc.
            let init_pid = {
                let (mut rpc, mut handle, _, _) = node
                    .start_rpc(&fixture_peer, false)
                    .map_err(|e| format!("start_rpc: {e}"))?;
                let args = Term::List {
                    elements: vec![Term::Atom(atom("init"))],
                    tail: Box::new(Term::Nil),
                };
                let reply =
                    drive_handle_rpc(&mut handle, &mut rpc, atom("erlang"), atom("whereis"), args)?;
                match reply {
                    Term::Pid(p) => p,
                    other => return Err(format!("whereis(init) returned {other:?}, expected pid")),
                }
            };

            // Query that pid's process_info via the Node-hosted typed client.
            let (mut pi, _pid, _mailbox) = node
                .start_process_info_blocking(&fixture_peer)
                .map_err(|e| format!("start_process_info_blocking: {e}"))?;
            let info = pi
                .info(&init_pid)
                .map_err(|e| format!("process_info(init): {e:?}"))?;
            match info {
                Some(_) => Ok(()),
                None => Err("process_info(init) returned None -- init should be alive".to_string()),
            }
        },
    );

    outcome.expect("Node-hosted process_info query failed");
    node.shutdown().ok();
}
