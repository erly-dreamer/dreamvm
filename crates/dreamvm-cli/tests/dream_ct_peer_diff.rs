//! Differential: a `peer:start_link/1` child survives its origin, against the
//! pinned OTP 29.0.5.
//!
//! # What it proves
//!
//! `?CT_PEER()` is Common Test's documented way to get a second node
//! (`test_server:start_peer/3` -> `peer:start_link/1`), so it is the convention
//! every distributed suite reaches for. On a DREAM origin the child booted,
//! connected back, returned `{ok, Peer, Node}`, and then vanished from `nodes()`
//! and from EPMD roughly 100 ms later, which made the whole convention
//! unusable.
//!
//! The child was never at fault: the origin's `peer` gen_server calls
//! `erlang:monitor_node(Node, true)` when the child reports `{started, Node}`
//! (`peer.erl`'s `handle_info({started, Node}, _)`), and DREAM answered that
//! call with an immediate, fabricated `{nodedown, Node}`. `peer.erl`'s
//! `handle_info({nodedown, Node}, #peer_state{connection = undefined})` clause
//! then stopped the server, and `terminate/2` halted the child over `erpc`.
//! That is why instrumenting `peer.erl` on the *child* found no halt of its
//! own: the halt request came from the origin.
//!
//! # What this test observes
//!
//! The reproducer, not the mechanism: whether the child is still in `nodes()`
//! over a window that comfortably exceeds the ~100 ms failure, whether the
//! origin-side control process that used to stop is still running, and whether
//! the child can still answer work. Mechanism-level
//! coverage of the underlying `monitor_node` contract lives in
//! `dream_monitor_node_dist_diff`.
//!
//! `erpc` is the round trip, deliberately: `peer:call/4` needs an alternative
//! connection and raises `noconnection` on a default-distribution peer in
//! *both* engines, as `peer.erl`'s own documentation says.
//!
//! Both engines run the identical probe under a private epmd, and the child is
//! always started by the engine under test (that is the whole point -- the
//! origin is what differs). Only booleans and a count reach the output -- the
//! child's node name is randomly generated and its control process is a pid, so
//! neither is ever printed.
//!
//! Skips (never fails the gate) when the pinned OTP is absent or the private
//! epmd cannot start.

use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::Duration;

fn mise_otp_root() -> Option<PathBuf> {
    let home = std::env::var_os("HOME")?;
    let root = Path::new(&home).join(".local/share/mise/installs/erlang/29.0.5");
    root.join("bin/erl").exists().then_some(root)
}

fn dream_bin() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_dreamvm"))
}

fn free_port() -> u16 {
    std::net::TcpListener::bind("127.0.0.1:0")
        .expect("bind ephemeral")
        .local_addr()
        .expect("local_addr")
        .port()
}

struct EpmdGuard {
    epmd: Child,
}

impl EpmdGuard {
    fn start(otp_root: &Path, port: u16) -> std::io::Result<Self> {
        let epmd = Command::new(otp_root.join("bin/epmd"))
            .env("ERL_EPMD_PORT", port.to_string())
            .args(["-port", &port.to_string()])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()?;
        std::thread::sleep(Duration::from_millis(300));
        Ok(Self { epmd })
    }
}

impl Drop for EpmdGuard {
    fn drop(&mut self) {
        let _ = self.epmd.kill();
        let _ = self.epmd.wait();
    }
}

fn stdout_of(cmd: &mut Command) -> String {
    let out = cmd.output().expect("spawn failed");
    String::from_utf8_lossy(&out.stdout).into_owned()
}

fn peer_lines(out: &str) -> Vec<String> {
    out.lines()
        .filter_map(|l| l.trim().strip_prefix("PEER="))
        .map(str::to_owned)
        .collect()
}

/// Start a default-distribution peer the way `?CT_PEER()` does, then watch it
/// for two seconds.
///
/// The child is launched with the origin's own `-setcookie`: `peer` inherits
/// nothing but the `args` it is given, and this test's private cookie is not
/// the one in `~/.erlang.cookie`.
///
/// `alive_samples` counts how many of eight 250 ms samples still saw the child
/// in `nodes()`. The original defect lost the child within about 100 ms, so a
/// full eight is a real survival claim rather than a lucky first read.
/// `control_alive` reads the origin-side `peer` gen_server, which is what
/// actually stopped first and then halted the child, and `erpc_ok` proves the
/// surviving node can still do work rather than just appearing in a list.
fn probe_eval_src(uname: &str, cookie: &str) -> String {
    format!(
        "Pr=fun(K,V) -> io:format(\"PEER=~s|~p~n\",[K,V]) end, \
         {{ok,_}}=net_kernel:start([{uname},shortnames]), \
         {{ok,Peer,Node}}=peer:start_link(#{{name => peer:random_name(\"ctp\"), \
                                             args => [\"-setcookie\",\"{cookie}\"]}}), \
         Pr(\"started_connected\", lists:member(Node,nodes())), \
         Alive=length([1 || _ <- lists:seq(1,8), \
                            begin timer:sleep(250), lists:member(Node,nodes()) end]), \
         Pr(\"alive_samples\", Alive), \
         Pr(\"control_alive\", is_process_alive(Peer)), \
         Pr(\"erpc_ok\", erpc:call(Node, erlang, node, [], 5000) =:= Node), \
         halt(0)."
    )
}

/// The shape both engines must produce.
const EXPECTED: &[&str] = &[
    "started_connected|true",
    "alive_samples|8",
    "control_alive|true",
    "erpc_ok|true",
];

#[test]
fn peer_start_link_child_survives_its_origin_like_otp() {
    let Some(otp_root) = mise_otp_root() else {
        eprintln!("SKIP: requires mise-pinned OTP 29.0.5 (run `mise install`)");
        return;
    };

    let epmd_port = free_port();
    let _epmd = match EpmdGuard::start(&otp_root, epmd_port) {
        Ok(g) => g,
        Err(e) => {
            eprintln!("SKIP: could not start a private epmd ({e})");
            return;
        }
    };

    let cookie = "ctpeer_diff_cookie";

    let otp_out = stdout_of(
        Command::new(otp_root.join("bin/erl"))
            .env("ERL_EPMD_PORT", epmd_port.to_string())
            .args([
                "-noshell",
                "-setcookie",
                cookie,
                "-eval",
                &probe_eval_src("ctpeer_otp", cookie),
            ])
            .stderr(Stdio::null()),
    );
    let otp = peer_lines(&otp_out);
    assert_eq!(
        otp, EXPECTED,
        "OTP sanity: a `peer:start_link/1` child must stay up and reachable for \
         its origin's lifetime.\n--- OTP ---\n{otp:#?}\n(full: {otp_out:?})"
    );

    let dream_out = stdout_of(
        Command::new(dream_bin())
            .env("ERL_EPMD_PORT", epmd_port.to_string())
            .env("DREAM_OTP_ROOT", &otp_root)
            .env("RUST_LOG", "off")
            .args([
                "erl",
                "-noshell",
                "-setcookie",
                cookie,
                "-eval",
                &probe_eval_src("ctpeer_drm", cookie),
            ])
            .stderr(Stdio::null()),
    );
    let dream = peer_lines(&dream_out);
    assert_eq!(
        dream, otp,
        "A `peer:start_link/1` child under a DREAM origin diverged from OTP-29 \
         (`?CT_PEER()` is unusable when this fails).\n--- DREAM ---\n{dream:#?}\n\
         --- OTP ---\n{otp:#?}\n(full DREAM output: {dream_out:?})"
    );
}
