//! Cross-node error_logger / logger / SASL report routing (2-node) differential
//! test against OTP 29.0.1 (#195 / #130).
//!
//! # What OTP 29 actually does (probed, not assumed)
//!
//! logger / error_logger / SASL reports are NOT auto-broadcast to remote
//! handlers. Logging is node-local by default. The ONE automatic cross-node
//! path is that `logger` FOLLOWS THE GROUP LEADER: a log event issued by a
//! process whose `group_leader` resides on a remote node is forwarded to that
//! node's `logger` (and handled by that node's handlers) -- while still being
//! handled locally too. OTP source authority:
//!
//!   lib/kernel/src/logger.erl:1897  log_allowed/4:
//!       case node(maps:get(gl,Meta)) of
//!           Node when Node =/= node() -> log_remote(Node, ...);
//!           _ -> ok
//!       end
//!   lib/kernel/src/logger.erl:1953  log_remote/2 -> logger_proxy:log({remote,Node,Req})
//!   lib/kernel/src/logger_proxy.erl:122  handle_load({remote,Node,Log}) ->
//!       erlang:send({logger_proxy,Node}, Log, [nosuspend])
//!
//! So the routing rides entirely on standard dist primitives DREAM already
//! carries: a remote `group_leader` pid, `node/1` on a remote pid, and a
//! registered-name send to the peer's real OTP `logger_proxy`. This test drives
//! that path end to end and asserts DREAM matches OTP.
//!
//! # The differential oracle (recorded from the pinned mise `erl`)
//!
//! Two OTP peer nodes, A = emitter / B = observer, driven with the SAME
//! `sasl_route_driver` this test uses:
//!
//!   proxy_alive on A and B         -> proxy_alive
//!   install on B                   -> {installed, B}
//!   emit_remote_gl(B) on A         -> {emitted_remote, A, B}   (GL node = B)
//!   seen_remote on B               -> remote_event_seen        (ROUTED to B)
//!   emit_local_gl on A             -> {emitted_local, A, A}    (GL node = A)
//!   seen_local on B                -> local_event_absent       (STAYED on A)
//!
//! The `local_event_absent` leg is the discriminator: it proves the routing is
//! group-leader-directed, not a blind broadcast.
//!
//! Self-skips green (like `mnesia_dist` / `cluster_lab_smoke`) when the mise OTP
//! toolchain or the `dreamvm-cli` binary is absent, or the cluster never forms
//! (sandboxed loopback). A formed cluster with a wrong result FAILS -- that is
//! the point of the oracle. Run explicitly with
//! `cargo test -p dreamvm-acceptance --test sasl_multinode_route -- --ignored --nocapture`.

mod harness;

use std::path::PathBuf;
use std::time::{Duration, Instant};

use harness::cluster_lab::{self, ClusterLab, NodeSpec};

// Slot-distinct node names so this lane never collides with a sibling cluster
// test on the shared box.
const A: &str = "slr1@127.0.0.1"; // emitter (report generated here)
const B: &str = "slr2@127.0.0.1"; // observer (capturing handler installed here)

/// Poll until both daemons answer `cluster ping` with `pong`, or the deadline
/// passes. Returns `(a_up, b_up)`.
fn await_both_up(lab: &ClusterLab, timeout: Duration) -> (bool, bool) {
    let deadline = Instant::now() + timeout;
    let (mut a, mut b) = (false, false);
    while Instant::now() < deadline {
        a = lab.ping(A);
        b = lab.ping(B);
        if a && b {
            break;
        }
        std::thread::sleep(Duration::from_millis(500));
    }
    (a, b)
}

/// Poll the daemons' own `erlang:nodes()` until each lists the other (the dist
/// mesh, distinct from EPMD registration). Returns whether the mesh formed.
fn await_mesh(lab: &ClusterLab, timeout: Duration) -> bool {
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        let v1 = lab.rpc(A, "erlang", "nodes", &[]).unwrap_or_default();
        let v2 = lab.rpc(B, "erlang", "nodes", &[]).unwrap_or_default();
        if v1.contains(B) && v2.contains(A) {
            return true;
        }
        std::thread::sleep(Duration::from_millis(500));
    }
    false
}

/// Drive `sasl_route_driver:Fun(Args)` on `node`, retrying only a transport
/// `Err` (a stalled / failed one-shot prober dial under parallel load), never a
/// value -- exactly the mnesia_dist rationale. A genuinely wedged daemon fails
/// every attempt and still aborts loud after the budget.
fn drive(lab: &ClusterLab, node: &str, fun: &str, args: &[&str]) -> String {
    const MAX_ATTEMPTS: u32 = 6;
    let mut last_err = String::new();
    for attempt in 1..=MAX_ATTEMPTS {
        match lab.rpc(node, "sasl_route_driver", fun, args) {
            Ok(reply) => return reply,
            Err(e) => {
                last_err = e;
                if attempt < MAX_ATTEMPTS {
                    std::thread::sleep(Duration::from_millis(500 * u64::from(attempt)));
                }
            }
        }
    }
    panic!("sasl_route_driver:{fun} on {node} never returned: {last_err}");
}

/// Re-drive `fun` on `node` until its reply contains `needle`, or the deadline
/// passes. Cross-node routing is asynchronous (the `logger_proxy` forward is a
/// `nosuspend` send), so the observer may not have captured the event on the
/// first query. Returns the last reply seen.
fn await_reply_contains(
    lab: &ClusterLab,
    node: &str,
    fun: &str,
    needle: &str,
    timeout: Duration,
) -> String {
    let deadline = Instant::now() + timeout;
    loop {
        let last = drive(lab, node, fun, &[]);
        if last.contains(needle) || Instant::now() >= deadline {
            return last;
        }
        std::thread::sleep(Duration::from_millis(300));
    }
}

#[test]
#[ignore = "2-node cluster daemon-spawn; flakes under parallel cargo load; run via `cargo test -- --ignored` or `just acceptance`"]
fn cross_node_report_follows_group_leader_matching_otp() {
    // Materialise the driver onto a temp ebin via the pinned erlc.
    let src = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/sasl_route/sasl_route_driver.erl");
    let scratch = std::env::temp_dir().join(format!("sasl-route-{}", std::process::id()));
    let ebin = scratch.join("ebin");

    let Some(driver_ebin) = cluster_lab::compile_fixture(&src, &ebin) else {
        // compile_fixture printed the skip reason (no mise erlc).
        return;
    };

    // Both nodes get the driver ebin on their code path.
    let spec = |name: &str| NodeSpec::dream(name).extra_ebins([driver_ebin.clone()]);

    let Some(lab) = ClusterLab::boot(&[spec(A), spec(B)]) else {
        // boot() printed the skip reason (no mise OTP / no cli binary).
        let _ = std::fs::remove_dir_all(&scratch);
        return;
    };

    // Generous boot + mesh budgets: only a daemon that NEVER comes up fails.
    let (a_up, b_up) = await_both_up(&lab, Duration::from_secs(120));
    if !a_up && !b_up {
        eprintln!(
            "SKIP sasl_multinode_route: neither daemon answered `cluster ping` \
             (cluster did not form -- likely a sandboxed-loopback environment)."
        );
        let _ = std::fs::remove_dir_all(&scratch);
        return;
    }
    assert!(a_up, "emitter node A must answer `cluster ping` with pong");
    assert!(b_up, "observer node B must answer `cluster ping` with pong");
    assert!(
        await_mesh(&lab, Duration::from_secs(60)),
        "the dist mesh must form (each daemon's erlang:nodes() lists the other) \
         before driving cross-node routing"
    );

    // --- Preconditions: the real OTP logger_proxy runs on both daemons -------
    // It is the registered-name send target the routing depends on.
    let proxy_b = drive(&lab, B, "proxy_alive", &[]);
    assert!(
        proxy_b.contains("proxy_alive"),
        "OTP logger_proxy must be running on observer B (got {proxy_b:?}); \
         without it there is no cross-node forward target"
    );

    // --- Install the capturing handler + collector on the OBSERVER (B) -------
    let installed = drive(&lab, B, "install", &[]);
    assert!(
        installed.contains("installed"),
        "install on B must start the collector + add the logger handler (got {installed:?})"
    );

    // --- POSITIVE: report on A whose group_leader is on B routes to B --------
    // OTP oracle: emit_remote_gl(B) -> {emitted_remote, A, B}; seen_remote on B
    // -> remote_event_seen.
    let emitted = drive(&lab, A, "emit_remote_gl", &[B]);
    assert!(
        emitted.contains("emitted_remote"),
        "emit_remote_gl on A must resolve B's collector + emit with GL on B \
         (got {emitted:?})"
    );
    let seen_remote = await_reply_contains(
        &lab,
        B,
        "seen_remote",
        "remote_event_seen",
        Duration::from_secs(20),
    );
    assert!(
        seen_remote.contains("remote_event_seen"),
        "OTP parity: a report generated on A by a process whose group_leader is \
         on B MUST route to B's logger handler (OTP oracle: remote_event_seen), \
         got {seen_remote:?}. If this is remote_event_absent, DREAM's dist \
         substrate is not carrying the logger_proxy group-leader forward \
         (logger.erl:1897 -> logger_proxy erlang:send to the peer logger_proxy)."
    );

    // --- NEGATIVE (discriminator): report on A with a LOCAL group_leader ------
    // stays on A; B must NOT see it. OTP oracle: seen_local -> local_event_absent.
    let emitted_local = drive(&lab, A, "emit_local_gl", &[]);
    assert!(
        emitted_local.contains("emitted_local"),
        "emit_local_gl on A must emit with a node-local group_leader (got {emitted_local:?})"
    );
    // Give any (erroneous) broadcast the same async budget the positive leg got
    // before asserting absence, so this is not a race that passes by being fast.
    std::thread::sleep(Duration::from_secs(2));
    let seen_local = drive(&lab, B, "seen_local", &[]);
    assert!(
        seen_local.contains("local_event_absent"),
        "OTP parity: a report generated on A with a node-LOCAL group_leader must \
         NOT reach B's handler (OTP oracle: local_event_absent), got {seen_local:?}. \
         If this is local_event_seen, DREAM is broadcasting log events instead of \
         following the group leader -- a divergence from OTP's node-local default."
    );

    let _ = std::fs::remove_dir_all(&scratch);
}
