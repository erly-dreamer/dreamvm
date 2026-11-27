//! Two-node differential: the sender an exit signal from another node names,
//! against the pinned OTP 29.0.5.
//!
//! # What it proves
//!
//! A process that traps exits receives `{'EXIT', From, Reason}` for a linked
//! process on another node that exits (`DOP_EXIT`), for an explicit
//! `exit(Pid, Reason)` sent from there (`DOP_EXIT2`), and once per link when the
//! connection goes down (`noconnection`). In every case `From` is the remote
//! pid, as `erl_proc_sig_queue.c` builds the message from the signal's sender
//! (`dist.c` passes the remote pid in each case). Each link is to that one remote
//! pid: `link/1` to a remote pid records it, `process_info(_, links)` lists it,
//! `unlink/1` removes it, and a process another node spawns linked lists its
//! remote parent.
//!
//! DREAM named the peer *node* there instead, so code that matches the sender
//! against the pid it linked to never recognised the exit. `ct_master` is the
//! documented convention that broke: its `master_loop/1` matches
//! `{'EXIT', Pid, normal}` against the node controller it spawned on each test
//! node, logged "Process <node> has terminated" for the unknown sender, and
//! waited for that controller forever.
//!
//! # Topology
//!
//! One OTP peer node (`erl -sname`, private epmd) hosts the remote processes.
//! The node under test, OTP `erl` for the reference and `dreamvm erl` for DREAM,
//! runs each arm in its own trapping process and reports only whether each
//! sender is the expected remote pid, never a pid itself.

use dreamvm_test::toolchain::{SpawnedEpmd, free_port};
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::time::Duration;

#[allow(unused_imports)]
use crate::support;

/// The OTP peer node that hosts the remote processes.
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

fn checked_output(label: &str, cmd: &mut Command, wall: Duration) -> support::Run {
    let out = support::spawn_bounded(cmd).wait(wall);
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

fn rx_lines(out: &str) -> Vec<String> {
    out.lines()
        .filter_map(|l| l.trim().strip_prefix("RX="))
        .map(str::to_owned)
        .collect()
}

/// The arms, as a single `-eval` expression sequence.
///
/// `Run` gives each arm a fresh trapping process. `Exit` waits for one
/// `{'EXIT', From, Reason}` and reports whether `From` is the expected pid.
/// The `noconnection` arm runs last but one: it disconnects the peer, and the
/// final arm reconnects to show the link set was left consistent.
fn probe_eval_src(uname: &str, peer_node: &str, cookie: &str) -> String {
    format!(
        "Pr=fun(K,V) -> io:format(\"RX=~s|~p~n\",[K,V]) end, \
         Run=fun(F) -> Me=self(), R=make_ref(), \
                       {{W,M}}=spawn_monitor(fun() -> process_flag(trap_exit,true), \
                           V=try F() catch C:E -> {{probe_error,C,E}} end, \
                           Me ! {{R,V}} end), \
                       receive {{R,V}} -> erlang:demonitor(M,[flush]), V; \
                               {{'DOWN',M,process,W,Why}} -> {{probe_down,Why}} \
                       after 20000 -> exit(W,kill), probe_timeout end end, \
         Exit=fun(Expected) -> receive {{'EXIT',From,Why}} -> {{From=:=Expected,Why}} \
                               after 5000 -> no_exit end end, \
         {{ok,_}}=net_kernel:start([{uname},shortnames]), \
         true=erlang:set_cookie(node(), {cookie}), \
         P='{peer_node}', \
         pong=net_adm:ping(P), \
         Pr(\"linked_normal\", Run(fun() -> \
             Pid=spawn_link(P, fun() -> receive after 200 -> ok end end), Exit(Pid) end)), \
         Pr(\"linked_reason\", Run(fun() -> \
             Pid=spawn_link(P, fun() -> receive after 200 -> exit(boom) end end), Exit(Pid) end)), \
         Pr(\"explicit\", Run(fun() -> Me=self(), \
             Pid=spawn(P, fun() -> receive go -> exit(Me, remote_explicit) end end), \
             Pid ! go, Exit(Pid) end)), \
         Pr(\"second_link_survives\", Run(fun() -> \
             A=spawn_link(P, fun() -> receive after 200 -> exit(first) end end), \
             B=spawn_link(P, fun() -> receive after 600 -> exit(second) end end), \
             [Exit(A), Exit(B)] end)), \
         Pr(\"plain_link\", Run(fun() -> \
             Q=spawn(P, fun() -> receive go -> exit(gone) end end), true=link(Q), \
             {{links,L1}}=process_info(self(),links), Q ! go, R=Exit(Q), \
             {{links,L2}}=process_info(self(),links), \
             {{lists:member(Q,L1),R,lists:member(Q,L2)}} end)), \
         Pr(\"plain_link_untrapped\", Run(fun() -> \
             {{W,M}}=spawn_monitor(fun() -> \
                 Q=spawn(P, fun() -> receive go -> exit(gone) end end), true=link(Q), \
                 Q ! go, receive after 5000 -> survived end end), \
             receive {{'DOWN',M,process,W,Why}} -> Why after 6000 -> no_down end end)), \
         Pr(\"unlinked\", Run(fun() -> \
             Q=spawn(P, fun() -> receive go -> exit(gone) end end), true=link(Q), \
             true=unlink(Q), {{links,L}}=process_info(self(),links), Q ! go, \
             {{lists:member(Q,L),receive {{'EXIT',_,gone}} -> exited after 1000 -> quiet end}} end)), \
         Pr(\"relink_during_unlink\", Run(fun() -> \
             Q=spawn(P, fun() -> receive go -> exit(relinked) end end), \
             true=link(Q), true=unlink(Q), true=link(Q), \
             receive after 300 -> ok end, \
             {{links,L}}=process_info(self(),links), Q ! go, \
             {{lists:member(Q,L),Exit(Q)}} end)), \
         Pr(\"relink_survives_stale_ack\", Run(fun() -> \
             Q=spawn(P, fun() -> receive after infinity -> ok end end), \
             MQ=monitor(process,Q), \
             {{W,MW}}=spawn_monitor(fun() -> true=link(Q), true=unlink(Q), true=link(Q), \
                 receive after 300 -> exit(relinker_died) end end), \
             receive {{'DOWN',MW,process,W,_}} -> ok end, \
             receive {{'DOWN',MQ,process,Q,Why}} -> Why after 3000 -> survived end end)), \
         Pr(\"peer_spawn_link\", Run(fun() -> Here=node(), \
             erpc:call(P, fun() -> process_flag(trap_exit,true), Me=self(), \
                 C=spawn_link(Here, fun() -> {{links,L}}=process_info(self(),links), \
                     exit({{child_links_parent,lists:member(Me,L)}}) end), \
                 receive {{'EXIT',C,Why}} -> Why after 5000 -> no_exit end end) end)), \
         Pr(\"noconnection\", Run(fun() -> \
             A=spawn_link(P, fun() -> receive after infinity -> ok end end), \
             B=spawn_link(P, fun() -> receive after infinity -> ok end end), \
             true=erlang:disconnect_node(P), \
             Got=[receive {{'EXIT',From,Why}} -> {{From,Why}} after 5000 -> no_exit end \
                  || _ <- [1,2]], \
             {{lists:sort([From || {{From,_}} <- Got])=:=lists:sort([A,B]), \
              [Why || {{_,Why}} <- Got]}} end)), \
         Pr(\"after_reconnect\", Run(fun() -> pong=net_adm:ping(P), \
             Pid=spawn_link(P, fun() -> receive after 200 -> exit(again) end end), Exit(Pid) end)), \
         halt(0)."
    )
}

/// The shape both engines must produce, spelled out so a truncated oracle run
/// cannot pass by matching a truncated DREAM run.
const EXPECTED: &[&str] = &[
    "linked_normal|{true,normal}",
    "linked_reason|{true,boom}",
    "explicit|{true,remote_explicit}",
    "second_link_survives|[{true,first},{true,second}]",
    "plain_link|{true,{true,gone},false}",
    "plain_link_untrapped|gone",
    "unlinked|{false,quiet}",
    "relink_during_unlink|{true,{true,relinked}}",
    "relink_survives_stale_ack|relinker_died",
    "peer_spawn_link|{child_links_parent,true}",
    "noconnection|{true,[noconnection,noconnection]}",
    "after_reconnect|{true,again}",
];

#[test]
fn remote_exit_signals_name_the_remote_sender_like_otp() {
    let Some(otp_root) = support::otp_root() else {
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

    let cookie = "rxsender_diff_cookie";
    let peer_short = "rxsenderpeer";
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
        "OTP remote exit probe",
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
                &probe_eval_src("rxsender_otp", &peer_node, cookie),
            ]),
        Duration::from_secs(45),
    );
    let otp = rx_lines(&otp_run.stdout);
    assert_eq!(
        otp, EXPECTED,
        "OTP sanity: the remote exit table moved (or the oracle run was cut short).\n\
         --- OTP ---\n{otp:#?}\nstderr: {:?}",
        otp_run.stderr,
    );

    let dream_run = checked_output(
        "DREAM remote exit probe",
        Command::new(support::dream_bin())
            .env("ERL_EPMD_PORT", epmd_port.to_string())
            .env("DREAMVM_OTP_ROOT", &otp_root)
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
                &probe_eval_src("rxsender_drm", &peer_node, cookie),
            ]),
        Duration::from_secs(45),
    );
    let dream = rx_lines(&dream_run.stdout);
    assert_eq!(
        dream, otp,
        "DREAM's exit signals from another node diverged from OTP-29 (`false` is an \
         'EXIT' that does not name the remote pid).\n--- DREAM ---\n{dream:#?}\n\
         --- OTP ---\n{otp:#?}\nDREAM stderr: {:?}",
        dream_run.stderr,
    );
}
