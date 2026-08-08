//! Two-node differential: `erlang:monitor_node/{2,3}` on a live distributed
//! node, against the pinned OTP 29.0.5.
//!
//! # What it proves
//!
//! `monitor_node(Node, true)` arms a watch; it does not answer one. OTP's
//! `dist.c::monitor_node` inserts an `ERTS_MON_TYPE_NODE` monitor on the peer's
//! dist entry whenever `erts_dsig_prepare` reports CONNECTED or PENDING and
//! delivers nothing at that moment. Only the arm where the auto-connect could
//! not even be started traps to `dmonitor_node(Node, _, [])`, whose entire body
//! is `self() ! {nodedown, Node}` (`erlang.erl:12546`). When the connection
//! later drops, the process receives one `{nodedown, Node}` *per outstanding
//! watch* -- `erl_proc_sig_queue.c::convert_to_nodedown_messages` loops the
//! monitor's reference count -- and `monitor_node(Node, false)` drops exactly
//! one watch without connecting or messaging (`dist.c:6520`).
//!
//! DREAM had no node-monitor state at all: every `monitor_node(Remote, true)`
//! on a distributed VM sent `{nodedown, Node}` straight back, connected or not.
//! Every OTP library that watches a node this way therefore believed a healthy
//! peer had just died the instant it started watching. Two documented Common
//! Test conventions failed on that one line:
//!
//! * `peer:start_link/1` (what `?CT_PEER()` expands to). The origin's `peer`
//!   gen_server runs `erlang:monitor_node(Node, true)` on `{started, Node}`;
//!   its `{nodedown, Node}` clause stops the server, and `terminate/2` then
//!   halts the child over `erpc`. The child died about 100 ms after a
//!   successful boot, which is why an instrumented `peer.erl` on the *child*
//!   never showed a halt of its own.
//! * `ct_master:run/1`. The master monitors each test node the same way, so it
//!   recorded `nodedown` where OTP records the node's tally.
//!
//! # Topology
//!
//! One OTP peer node `P` (`erl -sname`, private epmd) is the constant target.
//! The node under test -- OTP `erl` for the reference, `dreamvm erl` for DREAM
//! -- brings distribution up and walks the whole truth table. Each arm runs in
//! its own spawned process so one arm's watches and messages cannot leak into
//! the next, and every arm reports a *count* of `{nodedown, _}` messages
//! drained within a fixed quiet window, never a pid or a ref.
//!
//! `disconnect_node/1` is the disconnect trigger: it is the only way to drop an
//! established connection from inside the node under test without also killing
//! the peer that the following arms need.
//!
//! Skips (never fails the gate) when the pinned OTP is absent or the private
//! epmd / peer cannot start.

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

/// A likely-free TCP port for the private epmd (bind-and-drop probe).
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

/// The constant OTP peer: an idle `erl -sname` node the probe connects to,
/// disconnects from, and reconnects to.
struct PeerGuard {
    peer: Child,
}

impl PeerGuard {
    fn start(otp_root: &Path, epmd_port: u16, node: &str, cookie: &str) -> std::io::Result<Self> {
        let peer = Command::new(otp_root.join("bin/erl"))
            .env("ERL_EPMD_PORT", epmd_port.to_string())
            .args([
                "-noshell",
                "-sname",
                node,
                "-setcookie",
                cookie,
                "-eval",
                "receive after infinity -> ok end.",
            ])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()?;
        std::thread::sleep(Duration::from_millis(1500));
        Ok(Self { peer })
    }
}

impl Drop for PeerGuard {
    fn drop(&mut self) {
        let _ = self.peer.kill();
        let _ = self.peer.wait();
    }
}

fn stdout_of(cmd: &mut Command) -> String {
    let out = cmd.output().expect("spawn failed");
    String::from_utf8_lossy(&out.stdout).into_owned()
}

fn mn_lines(out: &str) -> Vec<String> {
    out.lines()
        .filter_map(|l| l.trim().strip_prefix("MN="))
        .map(str::to_owned)
        .collect()
}

/// The truth table, as a single `-eval` expression sequence.
///
/// `Run` isolates each arm in its own process, so watches armed by one arm can
/// never fire into the next; `Drain` counts `{nodedown, _}` messages until the
/// mailbox has been quiet for 700 ms, which is what turns "did a nodedown
/// arrive" into a comparable integer.
///
/// Arm order is load-bearing in one place: `cancelled` leaves the peer
/// disconnected, which is exactly the cold-but-reachable state `cold_reachable`
/// needs in order to prove that arming a watch *connects* rather than reporting
/// the node down.
fn probe_eval_src(uname: &str, peer_node: &str, cookie: &str) -> String {
    format!(
        "Pr=fun(K,V) -> io:format(\"MN=~s|~p~n\",[K,V]) end, \
         Run=fun(F) -> Me=self(), R=make_ref(), \
                       spawn(fun() -> Me ! {{R, F()}} end), \
                       receive {{R,V}} -> V after 20000 -> timeout end end, \
         Drain=fun D(N) -> receive {{nodedown,_}} -> D(N+1) after 700 -> N end end, \
         {{ok,_}}=net_kernel:start([{uname},shortnames]), \
         true=erlang:set_cookie(node(), {cookie}), \
         P='{peer_node}', \
         pong=net_adm:ping(P), \
         Pr(\"live_quiet\", Run(fun() -> true=erlang:monitor_node(P,true), \
                                        {{Drain(0), lists:member(P,nodes())}} end)), \
         Pr(\"one_watch\", Run(fun() -> true=erlang:monitor_node(P,true), \
                                       true=erlang:disconnect_node(P), Drain(0) end)), \
         pong=net_adm:ping(P), \
         Pr(\"three_watches\", Run(fun() -> [true=erlang:monitor_node(P,true) || _ <- [1,2,3]], \
                                           true=erlang:disconnect_node(P), Drain(0) end)), \
         pong=net_adm:ping(P), \
         Pr(\"net_one_watch\", Run(fun() -> [true=erlang:monitor_node(P,true) || _ <- [1,2]], \
                                           true=erlang:monitor_node(P,false), \
                                           true=erlang:disconnect_node(P), Drain(0) end)), \
         pong=net_adm:ping(P), \
         Pr(\"cancelled\", Run(fun() -> true=erlang:monitor_node(P,true), \
                                       true=erlang:monitor_node(P,false), \
                                       true=erlang:disconnect_node(P), Drain(0) end)), \
         Pr(\"cold_reachable\", Run(fun() -> false=lists:member(P,nodes()), \
                                            true=erlang:monitor_node(P,true), \
                                            {{Drain(0), lists:member(P,nodes())}} end)), \
         Pr(\"unreachable\", Run(fun() -> \
                 true=erlang:monitor_node('nosuch_zz@localhost',true), Drain(0) end)), \
         Pr(\"opt_live_quiet\", Run(fun() -> \
                 true=erlang:monitor_node(P,true,[allow_passive_connect]), \
                 {{Drain(0), lists:member(P,nodes())}} end)), \
         halt(0)."
    )
}

/// The shape both engines must produce. Spelled out rather than derived so a
/// silently-truncated oracle cannot pass by matching a truncated DREAM run.
const EXPECTED: &[&str] = &[
    // A live peer produces no nodedown, and stays connected.
    "live_quiet|{0,true}",
    // One watch, one disconnect, one message.
    "one_watch|1",
    // Watches stack: three armed, three delivered.
    "three_watches|3",
    // Two armed minus one cancelled leaves one.
    "net_one_watch|1",
    // Fully cancelled watches deliver nothing.
    "cancelled|0",
    // A cold but reachable node is dialled, not reported down.
    "cold_reachable|{0,true}",
    // A node that cannot be reached at all does report down.
    "unreachable|1",
    // `allow_passive_connect` changes the dial strategy, not the outcome.
    "opt_live_quiet|{0,true}",
];

#[test]
fn monitor_node_on_a_live_connection_matches_otp() {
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

    let cookie = "mnode_diff_cookie";
    let peer_short = "mnodepeer";
    let _peer = match PeerGuard::start(&otp_root, epmd_port, peer_short, cookie) {
        Ok(g) => g,
        Err(e) => {
            eprintln!("SKIP: could not start the OTP peer node ({e})");
            return;
        }
    };

    let host_probe = stdout_of(
        Command::new(otp_root.join("bin/erl"))
            .env("ERL_EPMD_PORT", epmd_port.to_string())
            .args([
                "-noshell",
                "-eval",
                "io:format(\"HOST=~s~n\",[element(2,inet:gethostname())]), halt().",
            ])
            .stderr(Stdio::null()),
    );
    let Some(host) = host_probe
        .lines()
        .find_map(|l| l.trim().strip_prefix("HOST="))
        .map(str::to_owned)
    else {
        eprintln!("SKIP: could not resolve the short hostname; got {host_probe:?}");
        return;
    };
    let peer_node = format!("{peer_short}@{host}");

    let otp_out = stdout_of(
        Command::new(otp_root.join("bin/erl"))
            .env("ERL_EPMD_PORT", epmd_port.to_string())
            .args([
                "-noshell",
                "-setcookie",
                cookie,
                "-eval",
                &probe_eval_src("mnode_otp", &peer_node, cookie),
            ])
            .stderr(Stdio::null()),
    );
    let otp = mn_lines(&otp_out);
    assert_eq!(
        otp, EXPECTED,
        "OTP sanity: the node-monitor truth table moved (or the oracle run was \
         cut short).\n--- OTP ---\n{otp:#?}\n(full: {otp_out:?})"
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
                &probe_eval_src("mnode_drm", &peer_node, cookie),
            ])
            .stderr(Stdio::null()),
    );
    let dream = mn_lines(&dream_out);
    assert_eq!(
        dream, otp,
        "DREAM's erlang:monitor_node/{{2,3}} diverged from OTP-29 on a live \
         distributed connection.\n--- DREAM ---\n{dream:#?}\n--- OTP ---\n\
         {otp:#?}\n(full DREAM output: {dream_out:?})"
    );
}
