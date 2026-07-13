//! BEAM-triggered outbound distribution connect (peer gap #1, leg A).
//!
//! A `dreamvm` daemon must be able to DIAL another node from INSIDE the VM:
//! `net_kernel:connect_node/1` and `net_adm:ping/1` (and the implicit
//! auto-connect a `gen:call` to a remote registered name performs) must
//! establish the dist link, not just ride one the Rust-side seed dial already
//! formed. Before this landed, a BEAM process referencing a remote node got
//! `pang` / `{error, unsupported}` -- DREAM's native `DreamNode::connect` only
//! fired from the seed dial (`wait_sync_nodes`) or the reconnect sweep.
//!
//! # What this proves (when green)
//!
//! Two REAL `dreamvm-cli daemon` processes boot ISOLATED (`NodeSpec::isolated`:
//! no `[cluster] seed_nodes`, so NO auto-mesh forms -- they share an EPMD but
//! never dial each other). Then, driving BEAM code on n1 over the `cluster rpc`
//! control plane:
//!
//!   * `net_kernel:connect_node('n2@...')` returns `true` and n1's
//!     `erlang:nodes()` then lists n2 -- a connection ESTABLISHED from BEAM.
//!   * `net_adm:ping('n3@...')` returns `pong` (the gen:call auto-connect leg),
//!     and n1's `erlang:nodes()` then lists n3.
//!   * `net_adm:ping('ghost@...')` on an unreachable node returns `pang`
//!     (matching OTP: an auto-connect that cannot complete is `pang`, never a
//!     hang).
//!
//! These match OTP 29.0.1 exactly (verified against two real `erl` nodes:
//! `connect_node -> true`, `ping -> pong`, `nodes() -> [peer]`, unreachable
//! `ping -> pang`).
//!
//! # Self-skip convention
//!
//! Same as `cluster_lab_smoke`: self-skips green when the mise OTP toolchain or
//! the `dreamvm-cli` binary is absent, or when neither daemon ever answers
//! `cluster ping` (a sandboxed-loopback box where dist cannot form). A
//! one-up-one-down, or a wrong RPC result, DO fail.
//!
//! Run single-threaded (binds dist sockets + a shared embedded EPMD):
//!   cargo test -p dreamvm-acceptance --test beam_triggered_connect_diff \
//!       -- --test-threads=1

mod harness;

use std::time::{Duration, Instant};

use harness::cluster_lab::{ClusterLab, NodeSpec};

/// Poll `node`'s own `erlang:nodes()` (over `cluster rpc`) until it lists
/// `peer`, or the deadline passes. Returns the last view seen.
fn await_nodes_contains(lab: &ClusterLab, node: &str, peer: &str, budget: Duration) -> String {
    let deadline = Instant::now() + budget;
    let mut view = String::new();
    while Instant::now() < deadline {
        view = lab.rpc(node, "erlang", "nodes", &[]).unwrap_or_default();
        if view.contains(peer) {
            break;
        }
        std::thread::sleep(Duration::from_millis(250));
    }
    view
}

#[test]
fn beam_triggered_connect_node_and_ping() {
    let n1 = "n1@127.0.0.1";
    let n2 = "n2@127.0.0.1";
    let n3 = "n3@127.0.0.1";
    let ghost = "ghost@127.0.0.1";

    // Three ISOLATED daemons: shared EPMD, but NO seed dial -- they stay apart
    // until a BEAM process on n1 connects out.
    let Some(lab) = ClusterLab::boot(&[
        NodeSpec::dream(n1).isolated(),
        NodeSpec::dream(n2).isolated(),
        NodeSpec::dream(n3).isolated(),
    ]) else {
        return; // boot() printed the skip reason.
    };

    // Wait for all three daemons to come up (cluster ping: a transient prober
    // dials each node directly -- it does NOT require the nodes to be meshed).
    let deadline = Instant::now() + Duration::from_secs(60);
    let (mut u1, mut u2, mut u3) = (false, false, false);
    while Instant::now() < deadline {
        u1 = lab.ping(n1);
        u2 = lab.ping(n2);
        u3 = lab.ping(n3);
        if u1 && u2 && u3 {
            break;
        }
        std::thread::sleep(Duration::from_millis(500));
    }
    if !u1 && !u2 && !u3 {
        eprintln!(
            "SKIP beam_triggered_connect_diff: no daemon answered `cluster ping` \
             (cluster did not come up -- likely a sandboxed-loopback environment)."
        );
        return;
    }
    assert!(
        u1 && u2 && u3,
        "all three daemons must answer `cluster ping`"
    );

    // Baseline sanity: n1 is NOT yet connected to n2/n3 (isolated boot).
    let before = lab.rpc(n1, "erlang", "nodes", &[]).unwrap_or_default();
    assert!(
        !before.contains(n2) && !before.contains(n3),
        "n1 must start ISOLATED (no auto-mesh); got nodes()={before:?}"
    );

    // --- net_kernel:connect_node/1 from BEAM -> true, then nodes() lists n2 ---
    let conn = lab
        .rpc(n1, "net_kernel", "connect_node", &[n2])
        .expect("cluster rpc net_kernel:connect_node/1 on n1 must succeed");
    assert!(
        conn.contains("true"),
        "net_kernel:connect_node('{n2}') from BEAM must return true, got {conn:?}"
    );
    let after_connect = await_nodes_contains(&lab, n1, n2, Duration::from_secs(15));
    assert!(
        after_connect.contains(n2),
        "after BEAM connect_node, n1's erlang:nodes() must list {n2}, got {after_connect:?}"
    );

    // --- net_adm:ping/1 from BEAM (the gen:call auto-connect leg) -> pong ---
    let ping = lab
        .rpc(n1, "net_adm", "ping", &[n3])
        .expect("cluster rpc net_adm:ping/1 on n1 must succeed");
    assert!(
        ping.contains("pong"),
        "net_adm:ping('{n3}') from BEAM must return pong, got {ping:?}"
    );
    let after_ping = await_nodes_contains(&lab, n1, n3, Duration::from_secs(15));
    assert!(
        after_ping.contains(n3),
        "after BEAM net_adm:ping, n1's erlang:nodes() must list {n3}, got {after_ping:?}"
    );

    // --- net_adm:ping/1 on an UNREACHABLE node -> pang (no hang) ---
    let pang = lab
        .rpc(n1, "net_adm", "ping", &[ghost])
        .expect("cluster rpc net_adm:ping/1 (unreachable) on n1 must succeed");
    assert!(
        pang.contains("pang"),
        "net_adm:ping('{ghost}') on an unreachable node must return pang, got {pang:?}"
    );

    println!(
        "beam_triggered_connect_diff: connect_node->{conn} ping->{ping} \
         unreachable->{pang}; nodes after connect={after_connect}, after ping={after_ping}"
    );
}
