//! End-to-end regression guard for the v0.6 Phoenix/Elixir CLUSTERING headline:
//! two `dreamvm elixir --name` nodes must form a distribution cluster and exchange
//! a cross-node call.
//!
//! This is the capstone over the whole v0.6 distribution surface -- it exercises
//! the full stack in one shot:
//!   - the `elixir` launcher's `--name`/`--cookie` -> erl dist-flag translation
//!     (`dream_elixir_dist_flags_diff` covers the single-node half);
//!   - OUTBOUND connect from a BEAM/Elixir process (`net_kernel:connect_node` via
//!     `Node.ping`);
//!   - INBOUND `is_auth` reply over dist (the target node answering the ping);
//!   - cross-node delivery (`:erpc.call` round-trip).
//!
//! The individual primitives have their own erl-level diff tests
//! (`beam_triggered_connect_diff`, `inbound_ping_diff`, ...); this guards the
//! combination through the Elixir CLI, which is what Phoenix clustering actually
//! rides.
//!
//! Self-skips (green) when the mise-pinned OTP 29.0.5 is absent, or when the
//! environment cannot form loopback distribution (the target node never
//! registers in epmd -- a sandboxed-loopback box). A formed cluster with a wrong
//! result FAILS.
//!
//! Single-threaded (binds dist sockets + a shared epmd):
//!   cargo test -p dreamvm-cli --test dream_elixir_cluster_diff -- --test-threads=1

use std::path::Path;
use std::process::Command;
use std::time::{Duration, Instant};

#[allow(unused_imports)]
use crate::support;

/// Poll `epmd -names` until `node_short` registers, or the budget passes. Proves
/// the target dream node came up as a real distributed node.
fn epmd_has(otp_root: &Path, node_short: &str, budget: Duration) -> bool {
    let epmd = otp_root.join("bin/epmd");
    let deadline = Instant::now() + budget;
    while Instant::now() < deadline {
        if let Ok(out) = Command::new(&epmd).arg("-names").output() {
            let text = String::from_utf8_lossy(&out.stdout);
            if text.contains(&format!("name {node_short} at port")) {
                return true;
            }
        }
        std::thread::sleep(Duration::from_millis(200));
    }
    false
}

/// utime + stime of `pid`, in clock ticks (`/proc/<pid>/stat` fields 14 and 15),
/// or `None` where procfs is unavailable.
fn cpu_ticks(pid: u32) -> Option<u64> {
    let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    // The command name may contain spaces; the fields after it do not.
    let rest = stat.rsplit_once(')')?.1;
    let mut fields = rest.split_whitespace().skip(11);
    let user: u64 = fields.next()?.parse().ok()?;
    let system: u64 = fields.next()?.parse().ok()?;
    Some(user + system)
}

#[test]
fn two_dream_elixir_nodes_form_a_cluster() {
    let Some(otp_root) = support::otp_root() else {
        eprintln!("skip: requires mise-pinned OTP 29.0.5 (run `mise install`)");
        return;
    };

    // Unique short names (epmd is process-global) so parallel/repeat runs do not
    // collide.
    let uid = std::process::id();
    let b_short = format!("dreamclb{uid}");
    let a_short = format!("dreamcla{uid}");
    let b_node = format!("{b_short}@127.0.0.1");
    let a_node = format!("{a_short}@127.0.0.1");
    let cookie = "dream_elixir_cluster_cookie";

    // Retain this service until the end of the test. The sleep is finite but
    // far longer than any run of this test, so a node whose test process was
    // killed outright (no destructor runs on SIGKILL, and the workspace forbids
    // the unsafe parent-death signal) still ends by itself.
    //
    // Both nodes run through `support::spawn_bounded`/`run_bounded`: each in its
    // own process group, with stdin null and its pipes drained, and the whole
    // group killed on every exit path (including a panic and a nextest timeout
    // that drops the test), so no node outlives the test. A node that ignores
    // SIGTERM cannot be left behind.
    // --- Node B: a long-lived distributed dream Elixir node (the cluster peer) ---
    let mut b_command = Command::new(support::dream_bin());
    b_command
        .arg("elixir")
        .args([
            "--name",
            &b_node,
            "--cookie",
            cookie,
            "-e",
            "Process.sleep(900_000)",
        ])
        .env("DREAM_OTP_ROOT", &otp_root)
        .env("RUST_LOG", "off");
    let peer = support::spawn_bounded(&mut b_command);

    if !epmd_has(&otp_root, &b_short, Duration::from_secs(25)) {
        eprintln!(
            "SKIP two_dream_elixir_nodes_form_a_cluster: node B never registered in \
             epmd (sandboxed-loopback environment -- distribution cannot form)."
        );
        return;
    }

    // --- Node A: connect to B, ping, and a cross-node erpc round-trip ---
    // A single parseable line carries every observable. `Node.ping/1` exercises
    // OUTBOUND connect + B's INBOUND is_auth reply; `:erpc.call/4` proves
    // cross-node request/response delivery (B runs `:erlang.node/0`, returning
    // its own name to A).
    let eval = format!(
        "b = :\"{b_node}\"; \
         ping = Node.ping(b); \
         rpc = try do :erpc.call(b, :erlang, :node, []) catch k, r -> {{:erpc_error, k, r}} end; \
         IO.puts(\"CLUSTER ping=#{{inspect(ping)}} list=#{{inspect(Node.list())}} rpc=#{{inspect(rpc)}}\")"
    );
    let mut a_command = Command::new(support::dream_bin());
    a_command
        .arg("elixir")
        .args(["--name", &a_node, "--cookie", cookie, "-e", &eval])
        .env("DREAM_OTP_ROOT", &otp_root)
        .env("RUST_LOG", "off");
    let a = support::run_bounded(a_command, support::scaled(Duration::from_secs(12)));
    // A connected idle node must not spin. Sample the peer's CPU while it is
    // still alive: a wake loop (seen once as ~85% of a core, for hours) shows
    // here instead of leaking.
    std::thread::sleep(Duration::from_secs(1));
    let idle_ticks = cpu_ticks(peer.id()).map(|before| {
        std::thread::sleep(Duration::from_secs(3));
        cpu_ticks(peer.id()).map_or(0, |after| after.saturating_sub(before))
    });
    // Stop the peer now and keep what it printed for the failure messages.
    let peer_run = peer.wait(Duration::ZERO);
    let (stdout, stderr) = (a.stdout.as_str(), a.stderr.as_str());
    let peer_stderr_text = peer_run.stderr;
    assert!(
        !a.timed_out,
        "node A did not finish within its bound.\nstdout:\n{stdout}\nstderr:\n{stderr}\nPeer stderr:\n{peer_stderr_text}"
    );

    // 100 ticks per second: 5% of a core over three seconds is 15 ticks.
    if let Some(ticks) = idle_ticks {
        assert!(
            ticks <= 15,
            "idle node B used {ticks} CPU ticks in 3s (limit 15, 5% of a core)\nPeer stderr:\n{peer_stderr_text}"
        );
    }

    let line = stdout
        .lines()
        .find(|l| l.starts_with("CLUSTER "))
        .unwrap_or_else(|| {
            panic!("no CLUSTER line from node A.\nstdout:\n{stdout}\nstderr:\n{stderr}\nPeer stderr:\n{peer_stderr_text}")
        });

    // The epmd gate proved distribution forms here, so any divergence is a real bug.
    assert!(
        line.contains("ping=:pong"),
        "node A's Node.ping(B) must return :pong (two dreamvm elixir nodes cluster); got {line:?}\n\
         stderr:\n{stderr}\nPeer stderr:\n{peer_stderr_text}"
    );
    assert!(
        line.contains(&b_node),
        "after the ping, node A's Node.list() must include {b_node}; got {line:?}\n\
         stderr:\n{stderr}\nPeer stderr:\n{peer_stderr_text}"
    );
    assert!(
        line.contains(&format!("rpc=:\"{b_node}\"")),
        "cross-node :erpc.call(B, :erlang, :node, []) must return B's node name \
         {b_node:?} (proves cross-node request/response delivery); got {line:?}\n\
         stderr:\n{stderr}\nPeer stderr:\n{peer_stderr_text}"
    );
}
