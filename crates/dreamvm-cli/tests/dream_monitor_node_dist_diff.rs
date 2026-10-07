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
//! Both probe nodes and the peer use `-kernel connect_all false`. Global still
//! observes connection changes, but its independent locker synchronization does
//! not reconnect the peer during the cold-node arm. Explicit ping and node
//! monitoring retain their ordinary connection behavior.
//!
//! Skips (never fails the gate) when the pinned OTP is absent or the private
//! epmd / peer cannot start.

use dreamvm_test_toolchain::{SpawnedEpmd, free_port};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::time::{Duration, Instant};

fn mise_otp_root() -> Option<PathBuf> {
    let home = std::env::var_os("HOME")?;
    let root = Path::new(&home).join(".local/share/mise/installs/erlang/29.0.5");
    root.join("bin/erl").exists().then_some(root)
}

fn dream_bin() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_dreamvm"))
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
                "-kernel",
                "connect_all",
                "false",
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

struct BoundedOutput {
    stdout: String,
    stderr: String,
    status: ExitStatus,
    timed_out: bool,
}

fn run_bounded_output(cmd: &mut Command, wall: Duration) -> BoundedOutput {
    let mut child = cmd
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn bounded probe");
    let mut stdout = child.stdout.take().expect("piped stdout");
    let mut stderr = child.stderr.take().expect("piped stderr");
    let stdout_drain = std::thread::spawn(move || {
        let mut bytes = Vec::new();
        stdout.read_to_end(&mut bytes).expect("drain probe stdout");
        bytes
    });
    let stderr_drain = std::thread::spawn(move || {
        let mut bytes = Vec::new();
        stderr.read_to_end(&mut bytes).expect("drain probe stderr");
        bytes
    });

    let deadline = Instant::now() + wall;
    let (status, timed_out) = loop {
        match child.try_wait().expect("poll bounded probe") {
            Some(status) => break (status, false),
            None if Instant::now() >= deadline => {
                let _ = child.kill();
                break (child.wait().expect("reap timed-out probe"), true);
            }
            None => std::thread::sleep(Duration::from_millis(20)),
        }
    };
    let stdout =
        String::from_utf8_lossy(&stdout_drain.join().expect("join stdout drain")).into_owned();
    let stderr =
        String::from_utf8_lossy(&stderr_drain.join().expect("join stderr drain")).into_owned();
    BoundedOutput {
        stdout,
        stderr,
        status,
        timed_out,
    }
}

fn checked_output(label: &str, cmd: &mut Command, wall: Duration) -> BoundedOutput {
    let out = run_bounded_output(cmd, wall);
    assert!(
        !out.timed_out && out.status.success(),
        "{label} timed_out={} exited with {}\nstdout:\n{stdout}\nstderr:\n{stderr}",
        out.timed_out,
        out.status,
        stdout = out.stdout,
        stderr = out.stderr,
    );
    out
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
/// the node down. The parent process arms a control watch before the child
/// disconnects and waits for its own `nodedown` before starting the cold arm.
/// `disconnect_node/1` may return before the connection teardown is visible,
/// so the control message is the ordering barrier between those two arms.
fn probe_eval_src(uname: &str, peer_node: &str, cookie: &str) -> String {
    format!(
        "Pr=fun(K,V) -> io:format(\"MN=~s|~p~n\",[K,V]) end, \
         Run=fun(F) -> Me=self(), R=make_ref(), \
                       {{Worker,Monitor}}=spawn_monitor(fun() -> \
                           V=try F() catch Class:Reason:Stack -> \
                               {{probe_error,Class,Reason,Stack}} end, \
                           Me ! {{R,V}} end), \
                       receive \
                           {{R,V}} -> erlang:demonitor(Monitor,[flush]), V; \
                           {{'DOWN',Monitor,process,Worker,Reason}} -> {{probe_down,Reason}} \
                       after 20000 -> \
                           exit(Worker,kill), \
                           receive \
                               {{'DOWN',Monitor,process,Worker,_}} -> probe_timeout \
                           after 1000 -> probe_reap_timeout end \
                       end end, \
         Drain=fun D(N) -> receive {{nodedown,_}} -> D(N+1) after 700 -> N end end, \
         {{ok,_}}=net_kernel:start([{uname},shortnames]), \
         true=erlang:set_cookie(node(), {cookie}), \
         P='{peer_node}', \
         WaitDisconnected=fun Wait(Deadline) -> \
             case lists:member(P,nodes()) of \
                 false -> ok; \
                 true -> case erlang:monotonic_time(millisecond) >= Deadline of \
                     true -> {{error,disconnect_predicate_timeout}}; \
                     false -> receive after 10 -> Wait(Deadline) end \
                 end \
             end \
         end, \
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
         true=erlang:monitor_node(P,true), \
         Pr(\"cancelled\", Run(fun() -> true=erlang:monitor_node(P,true), \
                                       true=erlang:monitor_node(P,false), \
                                       true=erlang:disconnect_node(P), Drain(0) end)), \
         receive {{nodedown,P}} -> ok \
                 after 20000 -> erlang:error(disconnect_barrier_timeout) end, \
         true=erlang:monitor_node(P,false), \
         Pr(\"cold_reachable\", Run(fun() -> \
                                            ok=WaitDisconnected(erlang:monotonic_time(millisecond)+15000), \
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
    let _epmd = match SpawnedEpmd::start(&otp_root, epmd_port) {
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

    let host_probe = checked_output(
        "OTP hostname probe",
        Command::new(otp_root.join("bin/erl"))
            .env("ERL_EPMD_PORT", epmd_port.to_string())
            .args([
                "-noshell",
                "-eval",
                "io:format(\"HOST=~s~n\",[element(2,inet:gethostname())]), halt().",
            ]),
        Duration::from_secs(5),
    );
    let Some(host) = host_probe
        .stdout
        .lines()
        .find_map(|l| l.trim().strip_prefix("HOST="))
        .map(str::to_owned)
    else {
        eprintln!(
            "SKIP: could not resolve the short hostname; stdout={:?}, stderr={:?}",
            host_probe.stdout, host_probe.stderr
        );
        return;
    };
    let peer_node = format!("{peer_short}@{host}");

    let otp_run = checked_output(
        "OTP node-monitor probe",
        Command::new(otp_root.join("bin/erl"))
            .env("ERL_EPMD_PORT", epmd_port.to_string())
            .args([
                "-noshell",
                "-setcookie",
                cookie,
                "-kernel",
                "connect_all",
                "false",
                "-eval",
                &probe_eval_src("mnode_otp", &peer_node, cookie),
            ]),
        Duration::from_secs(45),
    );
    let otp_out = &otp_run.stdout;
    let otp = mn_lines(otp_out);
    assert_eq!(
        otp, EXPECTED,
        "OTP sanity: the node-monitor truth table moved (or the oracle run was \
         cut short).\n--- OTP ---\n{otp:#?}\nstatus: {}\nstderr: {:?}\n(full: {otp_out:?})",
        otp_run.status, otp_run.stderr,
    );

    let dream_run = checked_output(
        "DREAM node-monitor probe",
        Command::new(dream_bin())
            .env("ERL_EPMD_PORT", epmd_port.to_string())
            .env("DREAM_OTP_ROOT", &otp_root)
            .env("RUST_LOG", "off")
            .args([
                "erl",
                "-noshell",
                "-setcookie",
                cookie,
                "-kernel",
                "connect_all",
                "false",
                "-eval",
                &probe_eval_src("mnode_drm", &peer_node, cookie),
            ]),
        Duration::from_secs(45),
    );
    let dream_out = &dream_run.stdout;
    let dream = mn_lines(dream_out);
    assert_eq!(
        dream, otp,
        "DREAM's erlang:monitor_node/{{2,3}} diverged from OTP-29 on a live \
         distributed connection.\n--- DREAM ---\n{dream:#?}\n--- OTP ---\n\
         {otp:#?}\nDREAM status: {}\nDREAM stderr: {:?}\n(full DREAM output: {dream_out:?})",
        dream_run.status, dream_run.stderr,
    );
}
