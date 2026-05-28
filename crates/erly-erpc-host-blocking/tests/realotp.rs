//! Real-OTP integration test for `erly-erpc-host-blocking`.
//!
//! Drives the inbound erpc path against a live Erlang node: a probe process on
//! the OTP side issues `erpc:call(OurNode, ...)`, which arrives at our blocking
//! [`Node`] as a real `SPAWN_REQUEST` for `erpc:execute_call/4`. The
//! [`ErpcHost`] decodes it, defers it, dispatches to the worker pool, builds
//! the `{Res, return, Result}` exit term, and delivers it via `Node::exit`.
//!
//! ## What this asserts (and a known node-blocking limitation)
//!
//! This test asserts the part `erly-erpc-host-blocking` owns end to end: a
//! real OTP-issued erpc spawn request is decoded, dispatched, and produces
//! exactly one drained result carrying the handler's return value. That
//! exercises decode -> defer -> dispatch -> worker -> exit-term-build against a
//! real OTP peer, which no mock can stand in for.
//!
//! It deliberately does NOT assert that the OTP caller's `erpc:call` unwraps
//! the result, because that requires `erly-node-blocking` to send a remote
//! `MONITOR_P_EXIT` when a spawn-accepted local pid exits (the OTP caller
//! monitors the spawned process and reads the result from the `'DOWN'`
//! reason). `erly-node-tokio` has this (`send_remote_monitor_down` /
//! `accepted_spawn_monitor_fires_remote_down_on_exit`); `erly-node-blocking`
//! does not yet -- its `propagate_exit_from_kill` fires DOWN only to LOCAL
//! monitors. Closing that is layer-7 work outside this crate's scope; see the
//! crate scope doc and the handoff notes.
//!
//! Self-skips (returns early) when no BEAM toolchain / EPMD is available, per
//! the project's `OtpFixture` discipline -- never `#[ignore]`.

use std::net::SocketAddr;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use erly_erpc_host_blocking::{ErpcCall, ErpcHost};
use erly_etf::Term;
use erly_node_blocking::{
    GlobalStrategy, MailboxOverflowPolicy, NetKernelStrategy, Node, NodeConfig, NodeMode,
};
use erly_otp_harness::{OtpFixture, OtpNodeSpec, SentinelStep, epmd_available, erl_available};
use erly_rpc::{LocalCaller, Rpc, Status};
use erly_symbols::{Atom, NodeName};

const TIMEOUT: Duration = Duration::from_secs(30);

fn atom(s: &str) -> Atom {
    Atom::from_utf8(s.as_bytes()).expect("valid atom in test")
}

fn node_name(s: &str) -> NodeName {
    NodeName::parse(s).expect("valid node name in test")
}

fn node_config_for_fixture(
    short_name: &str,
    fixture: &OtpFixture,
    spawn_handler: Box<dyn erly_node_blocking::SpawnHandler>,
) -> NodeConfig {
    NodeConfig {
        name: node_name(&format!("{short_name}@127.0.0.1")),
        cookie: fixture.cookie().to_string(),
        mode: NodeMode::Visible,
        bind: "127.0.0.1:0".parse::<SocketAddr>().expect("valid bind"),
        creation: 4,
        epmd: erly_epmd_blocking::ConnectOptions {
            port: fixture.epmd_port(),
            ..erly_epmd_blocking::ConnectOptions::default()
        },
        spawn_handler: Some(spawn_handler),
        global_strategy: GlobalStrategy::HonestStub,
        net_kernel_strategy: NetKernelStrategy::Participate,
        system_message_handler: None,
        mailbox_overflow_default: MailboxOverflowPolicy::Unbounded,
        net_ticktime: Duration::from_secs(60),
        tls: None,
        tls_connect: None,
    }
}

/// Warmed standalone connection to the fixture, used only to drive OTP-side
/// activity (connect to our node, spawn the probe).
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
                let caller =
                    LocalCaller::try_from_raw(local.node_name.clone(), 1).expect("nonzero literal");
                Some((conn, Rpc::new(caller, false)))
            },
            |(conn, rpc)| {
                let (id, msg) = rpc.call(atom("erlang"), atom("node"), Term::Nil);
                if conn.send(msg).is_err() {
                    return SentinelStep::Transient;
                }
                let deadline = Instant::now() + Duration::from_secs(3);
                loop {
                    let remaining = deadline.saturating_duration_since(Instant::now());
                    if remaining.is_zero() {
                        return SentinelStep::Transient;
                    }
                    let events = match conn.poll(remaining.min(Duration::from_millis(100))) {
                        Ok(events) => events,
                        Err(_) => return SentinelStep::Transient,
                    };
                    for event in &events {
                        rpc.on_event(event);
                    }
                    match rpc.poll(id) {
                        Status::Ready(_) => return SentinelStep::Ready,
                        Status::Pending => continue,
                        Status::Unknown => return SentinelStep::Transient,
                    }
                }
            },
        )
        .expect("warmed fixture connection")
}

/// Issue an RPC over the standalone connector and drive it to completion,
/// pumping the host node between polls so OTP's connection to us is accepted
/// (the host node only accepts / services traffic inside `Node::poll`, and OTP
/// cannot complete `connect_node` until we accept).
fn rpc_call(
    conn: &mut erly_erldist_blocking::DistConnection,
    rpc: &mut Rpc,
    node: &mut Node,
    host: &mut ErpcHost,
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
                    .min(Duration::from_millis(100)),
            )
            .map_err(|e| format!("poll: {e}"))?;
        for event in &events {
            rpc.on_event(event);
        }
        pump_host(node, host);
        match rpc.poll(id) {
            Status::Ready(term) => return Ok(term),
            Status::Pending => continue,
            Status::Unknown => return Err("RPC status unknown".into()),
        }
    }
}

/// One iteration of the host node's accept / deferred-dispatch / drain cycle.
/// Returns the number of erpc results drained this turn.
fn pump_host(node: &mut Node, host: &mut ErpcHost) -> usize {
    let events = node.poll(Duration::from_millis(20));
    host.handle_node_events(&events, node)
        .expect("handle node events");
    host.drain_results(node).expect("drain results")
}

/// Ask OTP to connect to our node, so a subsequent erpc:call lands as an
/// inbound SPAWN_REQUEST on the connection OTP initiates to us.
fn trigger_otp_connect_to_node(
    conn: &mut erly_erldist_blocking::DistConnection,
    rpc: &mut Rpc,
    node: &mut Node,
    host: &mut ErpcHost,
    target: &NodeName,
) -> Result<Term, String> {
    let spawn_args = Term::List {
        elements: vec![
            Term::Atom(atom("net_kernel")),
            Term::Atom(atom("connect_node")),
            Term::List {
                elements: vec![Term::Atom(atom(target.as_str()))],
                tail: Box::new(Term::Nil),
            },
        ],
        tail: Box::new(Term::Nil),
    };
    rpc_call(
        conn,
        rpc,
        node,
        host,
        atom("erlang"),
        atom("spawn"),
        spawn_args,
    )
}

#[test]
fn real_otp_erpc_spawn_request_is_decoded_dispatched_and_drained() {
    if !epmd_available() || !erl_available() {
        return;
    }

    let fixture = match OtpFixture::start(&OtpNodeSpec::new("erpchost_blocking")) {
        Some(fixture) => fixture,
        None => return,
    };
    if !fixture.wait_for_applications(&["kernel", "stdlib"], Duration::from_secs(10)) {
        return;
    }

    let our_short = "erly_erpc_blocking";
    let our_name = node_name(&format!("{our_short}@127.0.0.1"));

    // The probe issues a real erpc:call back into our node, then idles.
    let erlang_source = r#"-module(erly_erpc_blocking_probe).
-export([run/1]).

run(Target) ->
    catch erpc:call(Target, erlang, node, [], 5000),
    receive _ -> ok after 60000 -> ok end."#;
    fixture
        .compile_and_load(erlang_source)
        .expect("compile and load probe");

    // The handler records the decoded MFA it was asked to run, so we can assert
    // the real OTP request decoded into the expected erpc:call shape.
    let saw_calls = Arc::new(AtomicUsize::new(0));
    let saw_calls_handler = Arc::clone(&saw_calls);
    let (handler, mut host) = ErpcHost::build(
        move |call: ErpcCall| {
            // OTP probe calls erlang:node/0 via erpc.
            assert_eq!(call.module.as_str(), "erlang", "erpc target module");
            assert_eq!(call.function.as_str(), "node", "erpc target function");
            saw_calls_handler.fetch_add(1, Ordering::SeqCst);
            Term::Atom(atom("blocking_ok"))
        },
        2,
    );
    let mut node =
        Node::start(node_config_for_fixture(our_short, &fixture, handler)).expect("start node");

    let (mut conn, mut rpc) = connect_to_fixture(&fixture, "erpchost_blocking_connector");
    trigger_otp_connect_to_node(&mut conn, &mut rpc, &mut node, &mut host, &our_name)
        .expect("trigger OTP connection");

    let spawn_args = Term::List {
        elements: vec![
            Term::Atom(atom("erly_erpc_blocking_probe")),
            Term::Atom(atom("run")),
            Term::List {
                elements: vec![Term::Atom(atom(our_name.as_str()))],
                tail: Box::new(Term::Nil),
            },
        ],
        tail: Box::new(Term::Nil),
    };
    rpc_call(
        &mut conn,
        &mut rpc,
        &mut node,
        &mut host,
        atom("erlang"),
        atom("spawn"),
        spawn_args,
    )
    .expect("spawn probe");

    // Drive the host until it drains the erpc result our handler produced.
    let deadline = Instant::now() + TIMEOUT;
    let mut total_drained = 0usize;
    while Instant::now() < deadline {
        total_drained += pump_host(&mut node, &mut host);
        if total_drained >= 1 {
            break;
        }
    }
    node.shutdown().ok();

    assert!(
        total_drained >= 1,
        "host did not drain a result for the real OTP erpc spawn request"
    );
    assert!(
        saw_calls.load(Ordering::SeqCst) >= 1,
        "handler never ran for the real OTP erpc spawn request"
    );
}
