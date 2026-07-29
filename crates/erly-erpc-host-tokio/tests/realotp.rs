//! Real-OTP integration tests for `erly-erpc-host-tokio`.

use std::time::{Duration, Instant};

use erly_erpc_host_tokio::{ErpcCall, ErpcHost};
use erly_etf::Term;
use erly_node_tokio::{MailboxOverflowPolicy, Node, NodeConfig, NodeMode};
use erly_otp_harness::{OtpFixture, OtpNodeSpec, SentinelStep, epmd_available, erl_available};
use erly_rpc::{LocalCaller, Rpc, Status};
use erly_symbols::{Atom, NodeName};

static TEST_SERIAL_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

const TIMEOUT: Duration = Duration::from_secs(30);

fn node_name(s: &str) -> NodeName {
    NodeName::parse(s).expect("valid node name in test")
}

fn node_config_for_fixture(short_name: &str, fixture: &OtpFixture) -> NodeConfig {
    NodeConfig {
        name: node_name(&format!("{short_name}@127.0.0.1")),
        cookie: fixture.cookie().to_string(),
        mode: NodeMode::Visible,
        bind: "127.0.0.1:0".parse().expect("valid bind"),
        creation: 4,
        epmd_address: std::net::SocketAddr::from(([127, 0, 0, 1], fixture.epmd_port())),
        mailbox_overflow_default: MailboxOverflowPolicy::Unbounded,
        net_ticktime: Duration::from_secs(60),
        outbound_queue_capacity: 64,
        spawn_defer_timeout: None,
    }
}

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
                let (id, msg) = rpc.call(Atom::known("erlang"), Atom::known("node"), Term::Nil);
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
        for event in &events {
            rpc.on_event(event);
        }
        match rpc.poll(id) {
            Status::Ready(term) => return Ok(term),
            Status::Pending => continue,
            Status::Unknown => return Err("RPC status unknown".into()),
        }
    }
}

fn trigger_otp_connect_to_node_async(
    conn: &mut erly_erldist_blocking::DistConnection,
    rpc: &mut Rpc,
    target_node_name: &NodeName,
) -> Result<Term, String> {
    let spawn_args = Term::List {
        elements: vec![
            Term::Atom(Atom::known("net_kernel")),
            Term::Atom(Atom::known("connect_node")),
            Term::List {
                elements: vec![Term::Atom(Atom::known(target_node_name.as_str()))],
                tail: Box::new(Term::Nil),
            },
        ],
        tail: Box::new(Term::Nil),
    };
    rpc_call(
        conn,
        rpc,
        Atom::known("erlang"),
        Atom::known("spawn"),
        spawn_args,
    )
}

async fn drive_host_until_registered(
    fixture: &OtpFixture,
    node: &Node,
    host: &mut ErpcHost,
    name: &str,
) -> bool {
    let deadline = Instant::now() + TIMEOUT;
    while Instant::now() < deadline {
        let events = node.take_pending_events().await;
        {
            let mut sub = node.substrate().await;
            host.handle_node_events(events, &mut sub)
                .expect("handle node events");
        }
        {
            let mut sub = node.substrate().await;
            host.drain_results(&mut sub).expect("drain results");
        }
        if fixture.wait_for_registered_name(name, Duration::from_millis(50)) {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    false
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn real_otp_erpc_call_returns_handler_result() {
    if !epmd_available() || !erl_available() {
        return;
    }
    let _lock = TEST_SERIAL_LOCK.lock().await;

    let fixture = match OtpFixture::start(&OtpNodeSpec::new("erpchost_tokio")) {
        Some(fixture) => fixture,
        None => return,
    };

    let our_short = "erly_erpc_tokio";
    let our_name = node_name(&format!("{our_short}@127.0.0.1"));
    let ok_sentinel = "erly_erpc_tokio_ok";
    let error_sentinel = "erly_erpc_tokio_error";
    let erlang_source = format!(
        r#"-module(erly_erpc_tokio_probe).
-export([run/1]).

run(Target) ->
    Result = (catch erpc:call(Target, erlang, node, [])),
    case Result of
        tokio_ok ->
            register({ok_sentinel}, self());
        _ ->
            register({error_sentinel}, self())
    end,
    receive _ -> ok after 60000 -> ok end."#,
    );
    fixture
        .compile_and_load(&erlang_source)
        .expect("compile and load probe");

    let mut host = ErpcHost::build(|_call: ErpcCall| async {
        Term::Atom(Atom::from_utf8(b"tokio_ok").expect("static atom"))
    });
    let config = node_config_for_fixture(our_short, &fixture);
    let node = Node::start(config).await.expect("start tokio node");

    let (mut conn, mut rpc) = connect_to_fixture(&fixture, "erpchost_tokio_connector");
    trigger_otp_connect_to_node_async(&mut conn, &mut rpc, &our_name)
        .expect("trigger OTP connection");

    let spawn_args = Term::List {
        elements: vec![
            Term::Atom(Atom::known("erly_erpc_tokio_probe")),
            Term::Atom(Atom::known("run")),
            Term::List {
                elements: vec![Term::Atom(Atom::known(our_name.as_str()))],
                tail: Box::new(Term::Nil),
            },
        ],
        tail: Box::new(Term::Nil),
    };
    rpc_call(
        &mut conn,
        &mut rpc,
        Atom::known("erlang"),
        Atom::known("spawn"),
        spawn_args,
    )
    .expect("spawn probe");

    assert!(
        drive_host_until_registered(&fixture, &node, &mut host, ok_sentinel).await,
        "OTP erpc:call did not observe handler result; error sentinel seen: {}",
        fixture.wait_for_registered_name(error_sentinel, Duration::from_millis(100))
    );
}
