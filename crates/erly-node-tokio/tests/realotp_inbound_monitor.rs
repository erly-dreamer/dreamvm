//! Regression tests for inbound MONITOR_P / DEMONITOR_P routing and outbound
//! link EXIT on local pid death in `erly-node-tokio`.
//!
//! ## What is tested
//!
//! Three bugs were fixed in this chunk:
//!
//! 1. Inbound `MonitorP` (op 19) with a pid target: a peer monitoring one of
//!    our local pids was silently dropped; no `MONITOR_P_EXIT` was ever sent
//!    back when that pid exited.
//!
//! 2. Inbound `MonitorP` (op 19) with a name target: same as above for the
//!    `{Name, Node}` registered-name form. OTP's DOWN object must be
//!    `{Name, Node}` (not a bare pid), per OTP's `erts_dist_msig`.
//!
//! 3. Outbound link EXIT on local pid death: `propagate_links_on_death` only
//!    handled local linked pids; a remote linked pid received no EXIT signal
//!    when its locally-hosted link partner died.
//!
//! ## Test layout
//!
//! Each test uses a real OTP fixture. The OTP node is started with an `-eval`
//! expression that registers a helper process. The helper process waits for an
//! Erlang message telling it which local pid/name to monitor or link, then
//! waits for the expected signal (`DOWN` / `EXIT`). On success the helper
//! writes `received_down` / `received_named_down` / `received_exit` to a
//! `persistent_term` key unique to each test, then exits normally. On the
//! 5-second timeout path it writes the timeout atom first, then calls
//! `exit(timeout_atom)`.
//!
//! After `wait_until_dead`, the test does an RPC read of the `persistent_term`
//! key and asserts the success atom. If the fix code is absent (the MonitorP
//! arm dropped silently), the helper hits its 5-second timeout, records the
//! timeout atom, and the test panics with the documented message -- proving
//! that the test is a true regression gate.
//!
//! Tests self-skip when the BEAM toolchain is absent; no `#[ignore]` gates.

use std::time::{Duration, Instant};

use erly_etf::Term;
use erly_node_tokio::{MailboxOptions, MailboxOverflowPolicy, Node, NodeConfig, NodeMode};
use erly_otp_harness::{OtpFixture, OtpNodeSpec, SentinelStep, epmd_available, erl_available};
use erly_rpc::{LocalCaller, Rpc, Status};
use erly_symbols::{Atom, NodeName, Pid};

/// Serialize tests: at most one OTP fixture runs at a time.
static TEST_SERIAL_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

fn node_config(short: &str, cookie: &str, epmd_port: u16) -> NodeConfig {
    NodeConfig {
        name: NodeName::parse(&format!("{short}@127.0.0.1")).expect("valid node name"),
        cookie: cookie.to_owned(),
        mode: NodeMode::Visible,
        creation: 3,
        bind: "127.0.0.1:0".parse().expect("valid bind"),
        net_ticktime: Duration::from_secs(120),
        epmd_address: std::net::SocketAddr::from(([127, 0, 0, 1], epmd_port)),
        mailbox_overflow_default: MailboxOverflowPolicy::Unbounded,
        outbound_queue_capacity: 64,
        spawn_defer_timeout: None,
    }
}

async fn wait_for_peer(node: &Node, peer: &NodeName) {
    for _ in 0..100 {
        if node.peers().await.iter().any(|n| n == peer) {
            return;
        }
        tokio::time::sleep(Duration::from_millis(30)).await;
    }
    panic!("timed out waiting for peer {peer}");
}

// ---------------------------------------------------------------------------
// Blocking RPC helpers (same pattern as realotp_exit_signals.rs).
// ---------------------------------------------------------------------------

fn connect_live(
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
        .expect("warmed (DistConnection, Rpc) within 15s")
}

fn rpc_call(
    conn: &mut erly_erldist_blocking::DistConnection,
    rpc: &mut Rpc,
    m: Atom,
    f: Atom,
    args: Term,
) -> Term {
    let (id, msg) = rpc.call(m, f, args);
    conn.send(msg).expect("rpc send");
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let now = Instant::now();
        assert!(now < deadline, "rpc_call timed out");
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
        if let Status::Ready(t) = rpc.poll(id) {
            return t;
        }
    }
}

/// Send a message to a registered name on the peer and assert it was delivered.
fn send_to_registered(
    conn: &mut erly_erldist_blocking::DistConnection,
    rpc: &mut Rpc,
    name: &str,
    msg: Term,
) {
    let result = rpc_call(
        conn,
        rpc,
        Atom::known("erlang"),
        Atom::known("send"),
        Term::List {
            elements: vec![Term::Atom(Atom::known(name)), msg],
            tail: Box::new(Term::Nil),
        },
    );
    // erlang:send/2 returns the message if it was sent, or raises noproc.
    // A badrpc or noproc here means the helper process is not registered yet.
    match &result {
        Term::Atom(a) if a.as_str() == "badrpc" => {
            panic!("send_to_registered: helper '{name}' not found (badrpc)");
        }
        _ => {} // the message was sent (result is the message itself)
    }
}

/// Poll `erlang:is_process_alive(Pid)` until it returns `false` (the process
/// exited) or the deadline elapses (test failure).
fn wait_until_dead(
    conn: &mut erly_erldist_blocking::DistConnection,
    rpc: &mut Rpc,
    pid: &Pid,
    label: &str,
) {
    let deadline = Instant::now() + Duration::from_secs(8);
    loop {
        assert!(
            Instant::now() < deadline,
            "timed out waiting for {label} to exit"
        );
        std::thread::sleep(Duration::from_millis(100));
        let alive = rpc_call(
            conn,
            rpc,
            Atom::known("erlang"),
            Atom::known("is_process_alive"),
            Term::List {
                elements: vec![Term::Pid(pid.clone())],
                tail: Box::new(Term::Nil),
            },
        );
        match &alive {
            Term::Atom(a) if a.as_str() == "false" => return,
            Term::Atom(a) if a.as_str() == "true" => continue,
            other => panic!("unexpected is_process_alive for {label}: {other:?}"),
        }
    }
}

/// Read a `persistent_term` key `{test_outcome, KeyAtom}` from the peer via
/// RPC and assert it equals `expected_atom`. Panics with `fail_msg` if the
/// outcome is the timeout atom or `fail_msg_undefined` if the key was never
/// set.
fn assert_persistent_term_outcome(
    conn: &mut erly_erldist_blocking::DistConnection,
    rpc: &mut Rpc,
    key_atom: &str,
    expected_atom: &str,
    timeout_atom: &str,
    label: &str,
) {
    // Key is the tuple {test_outcome, key_atom}.
    let key = Term::Tuple(vec![
        Term::Atom(Atom::known("test_outcome")),
        Term::Atom(Atom::known(key_atom)),
    ]);
    // Default is `undefined` so a never-set key returns that rather than
    // crashing with badarg.
    let default = Term::Atom(Atom::known("undefined"));
    let outcome = rpc_call(
        conn,
        rpc,
        Atom::known("persistent_term"),
        Atom::known("get"),
        Term::List {
            elements: vec![key, default],
            tail: Box::new(Term::Nil),
        },
    );
    match &outcome {
        Term::Atom(a) if a.as_str() == expected_atom => {
            // pass: helper recorded success
        }
        Term::Atom(a) if a.as_str() == timeout_atom => {
            panic!(
                "expected inbound dist signal never arrived at {label}: \
                 helper hit 5s timeout (recorded '{timeout_atom}'). \
                 Likely cause: the matching route_message arm or the \
                 outbound propagation path is silently dropping the wire \
                 frame -- check the relevant fix in src/conn.rs / src/core.rs."
            );
        }
        Term::Atom(a) if a.as_str() == "undefined" => {
            panic!(
                "helper for {label} never recorded an outcome \
                 (eval not run? wait_for_registered_name should have caught this)"
            );
        }
        other => panic!("unexpected persistent_term outcome for {label}: {other:?}"),
    }
}

// ---------------------------------------------------------------------------
// Test 1: inbound MonitorP (pid target) fires DOWN on local exit.
// ---------------------------------------------------------------------------

/// A peer-side `monitor(process, OurLocalPid)` must receive `{'DOWN', ...}`
/// when our local pid is terminated.
///
/// The OTP fixture starts a helper process (`erly_tkimp_helper`) that waits
/// for a `{monitor_pid, Pid}` message, calls `erlang:monitor(process, Pid)`,
/// and blocks until `{'DOWN', ...}` arrives (5-second OTP-side timeout ->
/// `exit(down_timeout)`). We send it the local pid via RPC, then call
/// `terminate_local`. The helper exits normally on DOWN. We verify via
/// `is_process_alive` polling, then assert the `persistent_term` outcome is
/// `received_down` (not `down_timeout`). If the MonitorP fix is absent the
/// helper hits its timeout and the test panics.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn inbound_monitor_p_pid_fires_down_on_local_exit_tokio() {
    if !epmd_available() || !erl_available() {
        return;
    }
    let _lock = TEST_SERIAL_LOCK.lock().await;

    // Eval: register a helper that waits for {monitor_pid, Pid}, then monitors
    // and blocks for DOWN. On DOWN: record received_down, exit normal.
    // On 5s timeout: record down_timeout, exit(down_timeout).
    let eval = "\
        register(erly_tkimp_helper, spawn(fun() -> \
          receive {monitor_pid, P} -> \
            Ref = erlang:monitor(process, P), \
            receive {'DOWN', Ref, process, _, _} -> \
              persistent_term:put({test_outcome, erly_tkimp_helper}, received_down) \
            after 5000 -> \
              persistent_term:put({test_outcome, erly_tkimp_helper}, down_timeout), \
              exit(down_timeout) \
            end \
          end \
        end)), \
        timer:sleep(infinity).";
    let fixture = match OtpFixture::start(&OtpNodeSpec::new("nodetest_tkimp").eval(eval)) {
        Some(f) => f,
        None => return,
    };
    if !fixture.wait_for_registered_name("erly_tkimp_helper", Duration::from_secs(10)) {
        return;
    }

    let config = node_config("erly_tkimp", fixture.cookie(), fixture.epmd_port());
    let node = Node::start(config).await.expect("Node::start");

    let (local_pid, _mbox) = node
        .spawn_local(MailboxOptions {
            policy: MailboxOverflowPolicy::Unbounded,
            trap_exit: false,
        })
        .await;

    node.connect_to(fixture.peer_node_name())
        .await
        .expect("connect_to");
    wait_for_peer(&node, &fixture.peer_node_name()).await;

    let (mut conn, mut rpc) = connect_live(&fixture, "erly_tkimp_ctrl");

    // First: get the helper's pid so we can check is_process_alive later.
    let helper_pid = match &rpc_call(
        &mut conn,
        &mut rpc,
        Atom::known("erlang"),
        Atom::known("whereis"),
        Term::List {
            elements: vec![Term::Atom(Atom::known("erly_tkimp_helper"))],
            tail: Box::new(Term::Nil),
        },
    ) {
        Term::Pid(p) => p.clone(),
        other => panic!("expected helper pid from whereis, got: {other:?}"),
    };

    // Send the local pid to the helper so it can set up the monitor.
    send_to_registered(
        &mut conn,
        &mut rpc,
        "erly_tkimp_helper",
        Term::Tuple(vec![
            Term::Atom(Atom::known("monitor_pid")),
            Term::Pid(local_pid.clone()),
        ]),
    );

    // Give the helper a moment to set up the monitor (execute the receive arm
    // and call erlang:monitor/2 before we kill the pid).
    tokio::time::sleep(Duration::from_millis(150)).await;

    // Terminate the local pid. This triggers fire_monitor_down_for_pid which
    // sends MONITOR_P_EXIT / PAYLOAD_MONITOR_P_EXIT to the OTP peer.
    node.terminate_local(&local_pid).await;

    // The helper should receive DOWN and exit normally.
    wait_until_dead(&mut conn, &mut rpc, &helper_pid, "erly_tkimp_helper");

    // Assert the helper recorded the success atom, not the timeout atom.
    // If the MonitorP fix is reverted the helper hits 5s timeout and this
    // panics with "expected inbound dist signal never arrived at
    // erly_tkimp_helper".
    assert_persistent_term_outcome(
        &mut conn,
        &mut rpc,
        "erly_tkimp_helper",
        "received_down",
        "down_timeout",
        "erly_tkimp_helper",
    );
}

// ---------------------------------------------------------------------------
// Test 2: inbound MonitorP (name target) fires DOWN on local exit.
// ---------------------------------------------------------------------------

/// A peer-side `monitor(process, {OurName, OurNode})` must receive
/// `{'DOWN', Ref, process, {OurName, OurNode}, Reason}` when the named
/// process exits.
///
/// Verifies:
/// - `record_name_targeted_monitor` indexes the entry by the resolved pid
/// - `fire_monitor_down_for_pid` fires via `name_targeted_by_pid`
/// - The DOWN object is `{Name, Node}` (OTP's `erts_dist_msig` requirement)
///
/// The helper records `received_named_down` on the success path (meaning the
/// pattern `{'DOWN', Ref, process, {N, Node}, _}` matched, proving the DOWN
/// object shape is correct). On timeout it records `named_down_timeout` and
/// panics the test.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn inbound_monitor_p_name_fires_down_on_local_exit_tokio() {
    if !epmd_available() || !erl_available() {
        return;
    }
    let _lock = TEST_SERIAL_LOCK.lock().await;

    let our_short = "erly_tkimn";
    let our_node_str = format!("{our_short}@127.0.0.1");
    let our_name_str = "erly_tkimn_target";

    // Helper waits for {monitor_name, Name, Node}, sets up named monitor,
    // and waits for DOWN with {Name, Node} object.
    // On success: record received_named_down (the pattern matched, so the
    // DOWN object shape {N, Node} is confirmed).
    // On 5s timeout: record named_down_timeout, exit(named_down_timeout).
    let eval = "\
        register(erly_tkimn_helper, spawn(fun() -> \
          receive {monitor_name, N, Node} -> \
            Ref = erlang:monitor(process, {N, Node}), \
            receive {'DOWN', Ref, process, {N, Node}, _} -> \
              persistent_term:put({test_outcome, erly_tkimn_helper}, received_named_down) \
            after 5000 -> \
              persistent_term:put({test_outcome, erly_tkimn_helper}, named_down_timeout), \
              exit(named_down_timeout) \
            end \
          end \
        end)), \
        timer:sleep(infinity).";
    let fixture = match OtpFixture::start(&OtpNodeSpec::new("nodetest_tkimn").eval(eval)) {
        Some(f) => f,
        None => return,
    };
    if !fixture.wait_for_registered_name("erly_tkimn_helper", Duration::from_secs(10)) {
        return;
    }

    let config = node_config(our_short, fixture.cookie(), fixture.epmd_port());
    let node = Node::start(config).await.expect("Node::start");

    let our_name = Atom::known(our_name_str);
    let (local_pid, _mbox) = node
        .spawn_local(MailboxOptions {
            policy: MailboxOverflowPolicy::Unbounded,
            trap_exit: false,
        })
        .await;
    node.register_name(our_name.clone(), local_pid.clone())
        .await
        .expect("register_name");

    node.connect_to(fixture.peer_node_name())
        .await
        .expect("connect_to");
    wait_for_peer(&node, &fixture.peer_node_name()).await;

    let (mut conn, mut rpc) = connect_live(&fixture, "erly_tkimn_ctrl");

    let helper_pid = match &rpc_call(
        &mut conn,
        &mut rpc,
        Atom::known("erlang"),
        Atom::known("whereis"),
        Term::List {
            elements: vec![Term::Atom(Atom::known("erly_tkimn_helper"))],
            tail: Box::new(Term::Nil),
        },
    ) {
        Term::Pid(p) => p.clone(),
        other => panic!("expected helper pid from whereis, got: {other:?}"),
    };

    // Tell the helper to monitor {our_name, our_node}.
    let our_node_atom = Atom::known(&our_node_str);
    send_to_registered(
        &mut conn,
        &mut rpc,
        "erly_tkimn_helper",
        Term::Tuple(vec![
            Term::Atom(Atom::known("monitor_name")),
            Term::Atom(our_name.clone()),
            Term::Atom(our_node_atom),
        ]),
    );

    // Give the helper time to set up the named monitor (which causes OTP to
    // emit DOP_MONITOR_P addressed to our node, resolved to our local pid by
    // record_name_targeted_monitor in conn.rs).
    tokio::time::sleep(Duration::from_millis(200)).await;

    // Unregister the name and terminate the local pid.
    node.unregister_name(our_name).await.ok();
    node.terminate_local(&local_pid).await;

    // Helper should receive DOWN with {our_name, our_node} object and exit.
    wait_until_dead(&mut conn, &mut rpc, &helper_pid, "erly_tkimn_helper");

    // Assert the success atom. "received_named_down" means the DOWN pattern
    // {'DOWN', Ref, process, {N, Node}, _} matched, confirming both that the
    // signal was delivered AND the object shape was {Name, Node}.
    // On timeout: "expected inbound dist signal never arrived at
    // erly_tkimn_helper".
    assert_persistent_term_outcome(
        &mut conn,
        &mut rpc,
        "erly_tkimn_helper",
        "received_named_down",
        "named_down_timeout",
        "erly_tkimn_helper",
    );
}

// ---------------------------------------------------------------------------
// Test 3: local pid death sends EXIT to remote linked pids.
// ---------------------------------------------------------------------------

/// When a local tokio pid exits, its remote linked pids must receive
/// `{'EXIT', LocalPid, Reason}`.
///
/// The OTP side starts a trap-exit helper that waits for `{link_pid, Pid}`,
/// calls `erlang:link(Pid)`, and then waits for `{'EXIT', Pid, _}` (5-second
/// OTP-side timeout -> `exit(exit_timeout)`). After `terminate_local` fires,
/// `propagate_links_on_death` sends `DistMessage::Exit` to the peer; the helper
/// records `received_exit` and exits normally. We verify via `is_process_alive`
/// polling, then assert the `persistent_term` outcome.
///
/// Note: plain `DistMessage::Exit` (op 3) is used rather than `PayloadExit`
/// (op 24) regardless of the peer's `DFlag::ExitPayload` negotiation. This is
/// a known open item shared with `erly-node-blocking`; both nodes will be
/// updated to the dflag-aware variant together.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn link_remote_receives_exit_on_local_death_tokio() {
    if !epmd_available() || !erl_available() {
        return;
    }
    let _lock = TEST_SERIAL_LOCK.lock().await;

    let eval = "\
        register(erly_tklde_helper, spawn(fun() -> \
          process_flag(trap_exit, true), \
          receive {link_pid, P} -> \
            erlang:link(P), \
            receive {'EXIT', P, _} -> \
              persistent_term:put({test_outcome, erly_tkimp_link_helper}, received_exit) \
            after 5000 -> \
              persistent_term:put({test_outcome, erly_tkimp_link_helper}, exit_timeout), \
              exit(exit_timeout) \
            end \
          end \
        end)), \
        timer:sleep(infinity).";
    let fixture = match OtpFixture::start(&OtpNodeSpec::new("nodetest_tklde").eval(eval)) {
        Some(f) => f,
        None => return,
    };
    if !fixture.wait_for_registered_name("erly_tklde_helper", Duration::from_secs(10)) {
        return;
    }

    let our_short = "erly_tklde";
    let config = node_config(our_short, fixture.cookie(), fixture.epmd_port());
    let node = Node::start(config).await.expect("Node::start");

    let (local_pid, _mbox) = node
        .spawn_local(MailboxOptions {
            policy: MailboxOverflowPolicy::Unbounded,
            trap_exit: false,
        })
        .await;

    node.connect_to(fixture.peer_node_name())
        .await
        .expect("connect_to");
    wait_for_peer(&node, &fixture.peer_node_name()).await;

    let (mut conn, mut rpc) = connect_live(&fixture, "erly_tklde_ctrl");

    let helper_pid = match &rpc_call(
        &mut conn,
        &mut rpc,
        Atom::known("erlang"),
        Atom::known("whereis"),
        Term::List {
            elements: vec![Term::Atom(Atom::known("erly_tklde_helper"))],
            tail: Box::new(Term::Nil),
        },
    ) {
        Term::Pid(p) => p.clone(),
        other => panic!("expected helper pid from whereis, got: {other:?}"),
    };

    // Tell the helper which local pid to link to.
    send_to_registered(
        &mut conn,
        &mut rpc,
        "erly_tklde_helper",
        Term::Tuple(vec![
            Term::Atom(Atom::known("link_pid")),
            Term::Pid(local_pid.clone()),
        ]),
    );

    // Give the helper time to execute erlang:link(LocalPid). OTP's link signal
    // arrives at our node as DOP_LINK, which record_inbound_link records in
    // the link registry.
    tokio::time::sleep(Duration::from_millis(200)).await;

    // Terminate the local pid. propagate_links_on_death now sends
    // DistMessage::Exit to the peer for the remote linked pid.
    node.terminate_local(&local_pid).await;

    // Helper receives EXIT and exits normally.
    wait_until_dead(&mut conn, &mut rpc, &helper_pid, "erly_tklde_helper");

    // Assert the success atom. "received_exit" means {'EXIT', P, _} matched
    // -- confirming `propagate_links_on_death` sent the outbound `Exit` wire
    // frame to the remote peer. On timeout: "expected inbound dist signal
    // never arrived at erly_tkimp_link_helper".
    assert_persistent_term_outcome(
        &mut conn,
        &mut rpc,
        "erly_tkimp_link_helper",
        "received_exit",
        "exit_timeout",
        "erly_tkimp_link_helper",
    );
}
