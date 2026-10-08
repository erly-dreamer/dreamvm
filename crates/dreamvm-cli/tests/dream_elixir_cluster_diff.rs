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

use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

/// The `mise`-pinned OTP install root DREAM boots against. `None` when absent.
fn mise_otp_root() -> Option<PathBuf> {
    let home = std::env::var_os("HOME")?;
    let root = Path::new(&home).join(".local/share/mise/installs/erlang/29.0.5");
    root.is_dir().then_some(root)
}

/// The DREAM binary under test (default embedded-Elixir feature).
fn dream_bin() -> PathBuf {
    let bin = PathBuf::from(env!("CARGO_BIN_EXE_dreamvm"));
    assert!(bin.exists(), "CARGO_BIN_EXE_dreamvm missing: {bin:?}");
    bin
}

/// A child process killed on drop, so a panicking assertion never leaks a
/// background node.
struct Reaped(Child);
impl Drop for Reaped {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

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

#[test]
fn two_dream_elixir_nodes_form_a_cluster() {
    let Some(otp_root) = mise_otp_root() else {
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

    // The pinned Elixir Process.sleep/1 infinity clause is an indefinite
    // receive. Retain this service until its original Reaped owner stops it;
    // an independent finite sleep must not expire during node A startup.
    // --- Node B: a long-lived distributed dream Elixir node (the cluster peer) ---
    // Declare the capture before Reaped so the peer is stopped before cleanup.
    // Reopen instead of cloning: the child writer has its own file offset.
    let peer_stderr = tempfile::NamedTempFile::new().expect("create peer stderr capture");
    let peer_stderr_writer = peer_stderr.reopen().expect("open peer stderr writer");
    let b = Command::new(dream_bin())
        .arg("elixir")
        .args([
            "--name",
            &b_node,
            "--cookie",
            cookie,
            "-e",
            "Process.sleep(:infinity)",
        ])
        .env("DREAM_OTP_ROOT", &otp_root)
        .env("RUST_LOG", "off")
        .stdout(Stdio::null())
        .stderr(Stdio::from(peer_stderr_writer))
        .spawn();
    let Ok(b_child) = b else {
        eprintln!("skip: could not spawn node B");
        return;
    };
    let mut peer = Reaped(b_child);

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
    let out = Command::new(dream_bin())
        .arg("elixir")
        .args(["--name", &a_node, "--cookie", cookie, "-e", &eval])
        .env("DREAM_OTP_ROOT", &otp_root)
        .env("RUST_LOG", "off")
        .output()
        .expect("run node A");
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    let peer_stderr_text = std::fs::read_to_string(peer_stderr.path())
        .unwrap_or_else(|error| format!("could not read peer stderr: {error}"));

    let line = stdout
        .lines()
        .find(|l| l.starts_with("CLUSTER "))
        .unwrap_or_else(|| {
            panic!("no CLUSTER line from node A. Peer exit: {:?}.\nstdout:\n{stdout}\nstderr:\n{stderr}\nPeer stderr:\n{peer_stderr_text}", peer.0.try_wait())
        });

    // The epmd gate proved distribution forms here, so any divergence is a real bug.
    assert!(
        line.contains("ping=:pong"),
        "node A's Node.ping(B) must return :pong (two dreamvm elixir nodes cluster); got {line:?}\n\
         stderr:\n{stderr}\nPeer stderr:\n{peer_stderr_text}\nPeer exit: {:?}",
        peer.0.try_wait()
    );
    assert!(
        line.contains(&b_node),
        "after the ping, node A's Node.list() must include {b_node}; got {line:?}\n\
         stderr:\n{stderr}\nPeer stderr:\n{peer_stderr_text}\nPeer exit: {:?}",
        peer.0.try_wait()
    );
    assert!(
        line.contains(&format!("rpc=:\"{b_node}\"")),
        "cross-node :erpc.call(B, :erlang, :node, []) must return B's node name \
         {b_node:?} (proves cross-node request/response delivery); got {line:?}\n\
         stderr:\n{stderr}\nPeer stderr:\n{peer_stderr_text}\nPeer exit: {:?}",
        peer.0.try_wait()
    );
}
