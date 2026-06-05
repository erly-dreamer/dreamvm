//! Real-OTP integration test for `erly-erpc-host-blocking`.
//!
//! Drives the inbound erpc path against a live Erlang node: a probe process on
//! the OTP side issues `erpc:call(OurNode, ...)`, which arrives at our blocking
//! [`Node`] as a real `SPAWN_REQUEST` for `erpc:execute_call/4`. The
//! [`ErpcHost`] decodes it, defers it, dispatches to the worker pool, builds
//! the `{Res, return, Result}` exit term, and delivers it via `Node::exit`.
//!
//! ## What this asserts
//!
//! This test asserts the full erpc round-trip end to end: a real OTP-issued
//! `erpc:call/4` lands as a `SPAWN_REQUEST`, is decoded, deferred, dispatched
//! to the worker pool, and delivered back via `Node::exit`; and the OTP
//! caller actually OBSERVES the handler's return value. The probe compares the
//! `erpc:call` result against the handler's return and registers an `ok`
//! sentinel only on a match -- so a green test proves the OTP caller unwrapped
//! the result from the spawned process's `'DOWN'` reason
//! (erpc.erl:305-310). That relies on `erly-node-blocking` emitting a remote
//! `MONITOR_P_EXIT` when a spawn-accepted local pid exits, which it now does
//! (`send_remote_monitor_down`, mirroring `erly-node-tokio`).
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

fn node_config_for_fixture(short_name: &str, fixture: &OtpFixture) -> NodeConfig {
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
        global_strategy: GlobalStrategy::HonestStub,
        net_kernel_strategy: NetKernelStrategy::Participate,
        system_message_handler: None,
        mailbox_overflow_default: MailboxOverflowPolicy::Unbounded,
        net_ticktime: Duration::from_secs(60),
        tls: None,
        tls_connect: None,
        spawn_defer_timeout: None,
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
#[allow(clippy::too_many_arguments)]
fn rpc_call(
    conn: &mut erly_erldist_blocking::DistConnection,
    rpc: &mut Rpc,
    node: &mut Node,
    host: &mut ErpcHost,
    drained: &AtomicUsize,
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
        drained.fetch_add(pump_host(node, host), Ordering::SeqCst);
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
    drained: &AtomicUsize,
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
        drained,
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
    let ok_sentinel = "erly_erpc_blocking_ok";
    let error_sentinel = "erly_erpc_blocking_error";

    // The probe issues a real erpc:call back into our node and registers the
    // ok sentinel ONLY if the call returns the handler's value -- proving the
    // OTP caller observed the result via the spawned pid's 'DOWN' reason.
    let erlang_source = format!(
        r#"-module(erly_erpc_blocking_probe).
-export([run/1]).

run(Target) ->
    Result = (catch erpc:call(Target, erlang, node, [], 5000)),
    case Result of
        blocking_ok ->
            register({ok_sentinel}, self());
        _ ->
            register({error_sentinel}, self())
    end,
    receive _ -> ok after 60000 -> ok end."#,
    );
    fixture
        .compile_and_load(&erlang_source)
        .expect("compile and load probe");

    // The handler records the decoded MFA it was asked to run, so we can assert
    // the real OTP request decoded into the expected erpc:call shape.
    let saw_calls = Arc::new(AtomicUsize::new(0));
    let saw_calls_handler = Arc::clone(&saw_calls);
    let mut host = ErpcHost::build(
        move |call: ErpcCall| {
            // OTP probe calls erlang:node/0 via erpc.
            assert_eq!(call.module.as_str(), "erlang", "erpc target module");
            assert_eq!(call.function.as_str(), "node", "erpc target function");
            saw_calls_handler.fetch_add(1, Ordering::SeqCst);
            Term::Atom(atom("blocking_ok"))
        },
        2,
    );
    let mut node = Node::start(node_config_for_fixture(our_short, &fixture)).expect("start node");

    // Results may drain during any host pump -- including the ones inside
    // `rpc_call` (the event model dispatches + replies during the same pump that
    // received the SPAWN_REQUEST). Accumulate across every pump, not just the
    // final loop, so the count reflects reality.
    let drained = AtomicUsize::new(0);

    let (mut conn, mut rpc) = connect_to_fixture(&fixture, "erpchost_blocking_connector");
    trigger_otp_connect_to_node(
        &mut conn, &mut rpc, &mut node, &mut host, &drained, &our_name,
    )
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
        &drained,
        atom("erlang"),
        atom("spawn"),
        spawn_args,
    )
    .expect("spawn probe");

    // Drive the host until the OTP probe registers its ok sentinel -- which it
    // does only when `erpc:call` returns the handler's value, proving the OTP
    // caller observed the result through the spawned pid's MONITOR_P_EXIT
    // 'DOWN' reason. The host must keep being pumped after the result drains so
    // `Node::exit` fires the remote monitor-down to the waiting OTP caller.
    let deadline = Instant::now() + TIMEOUT;
    let mut ok_seen = false;
    while Instant::now() < deadline {
        drained.fetch_add(pump_host(&mut node, &mut host), Ordering::SeqCst);
        if fixture.wait_for_registered_name(ok_sentinel, Duration::from_millis(50)) {
            ok_seen = true;
            break;
        }
    }
    let error_seen = fixture.wait_for_registered_name(error_sentinel, Duration::from_millis(100));
    node.shutdown().ok();

    assert!(
        drained.load(Ordering::SeqCst) >= 1,
        "host did not drain a result for the real OTP erpc spawn request"
    );
    assert!(
        saw_calls.load(Ordering::SeqCst) >= 1,
        "handler never ran for the real OTP erpc spawn request"
    );
    assert!(
        ok_seen,
        "OTP erpc:call did not observe handler result; error sentinel seen: {error_seen}"
    );
}
