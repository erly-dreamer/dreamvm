//! Two-node differential: the monitor a distributed spawn request installs
//! must fire `noconnection` when the peer's connection dies, DREAM vs the
//! pinned OTP 29.
//!
//! # What it proves
//!
//! `spawn_request(Node, Fun, [..., monitor])` installs an origin-side monitor
//! on the child after the remote node accepts the request. The fun form lowers
//! to `erlang:apply/2` and uses the same distributed reply handler as the MFA
//! form used by `erpc`. With `{reply, error_only}`, that successful reply
//! updates monitor state without becoming a BEAM message. When the connection
//! to `Node` is later lost,
//! OTP's `erts_do_net_exits` walks the dying connection's origin-monitor set
//! and sends each watcher `{'DOWN', Ref, process, _, noconnection}`
//! (`erts_proc_sig_send_monitor_down(..., am_noconnection)`). That DOWN is the
//! only thing that ends the wait because the parked child dies with the node.
//!
//! The original DREAM defect installed that monitor in the requester's own
//! `monitors_out` but never recorded it in the connection's local-origin
//! monitor table, which is what the node-down fan-out reads. The link half of
//! the very same reply did record itself (`bind_spawn_reply_link` ->
//! `dist_links`), so links were torn down with `noconnection` and monitors
//! silently were not. Nothing ever woke the requester.
//!
//! # Why this shape and not a simpler one
//!
//! `erlang:monitor(process, {Name, Node})` is NOT affected and is measured
//! here as a control: it routes through `send_monitor_p`, which records the
//! local-origin entry as a side effect of putting `DOP_MONITOR_P` on the wire.
//! A test that only checked "remote monitors fire noconnection" would have
//! passed throughout. The monitor established by a successful spawn reply has
//! no separate monitor wire frame, so the reply handler must add the
//! connection bookkeeping itself.
//!
//! The control probe runs first and against its own peer, so a regression in
//! the measured probe cannot contaminate it.
//!
//! The measured probe spawns a zero-arity function whose child sends
//! `{spawn_ready, Child}` to the requester and then parks. OTP orders the
//! successful spawn reply from that child PID, so the child's later readiness
//! signal cannot be applied first. Only after readiness arrives does the probe
//! tell the relay to halt the peer. This separates an established monitor's
//! node-down result from a still-pending spawn request, which correctly
//! resolves as `{spawn_reply, Ref, error, noconnection}`.
//!
//! # What it cost in practice
//!
//! `erpc:call/5`, which is what `rpc:call/4` is built on, has exactly this
//! shape:
//!
//! ```erlang
//! ReqId = spawn_request(N, ?MODULE, execute_call, [Res, M, F, A],
//!                       [{reply, error_only}, monitor]),
//! receive
//!     {spawn_reply, ReqId, error, Reason} -> ...;
//!     {'DOWN', ReqId, process, _Pid, Reason} -> ...
//! after Timeout -> ...
//! end
//! ```
//!
//! with `Timeout` = `infinity` for a default `rpc:call/4`. So **any
//! `rpc:call`/`erpc:call` to a node that goes down mid-call waited forever**
//! instead of answering `{badrpc, nodedown}`.
//!
//! `test_server:stop_node/1` does precisely that. `slave:stop(Slave)` is
//! `rpc:call(Node, erlang, halt, [])`, so every Common Test suite that stops a
//! peer node hung there. It is what wedged `logger_std_h_SUITE` after
//! `crash_std_h_to_file`: the run-queue drained with the stopper parked in
//! `erpc` and an unmatched `{nodedown, Slave}` sitting in its mailbox, waiting
//! for the DOWN that the next line of `stop_node/1` would have consumed.
//!
//! # Topology
//!
//! Two OTP peer nodes on a private epmd, each of which halts when told. The
//! node under test (OTP `erl` for the reference, `dreamvm erl` for DREAM)
//! brings up distribution and kills one peer per probe. Keeping the peers real
//! C BEAM keeps the two runs comparable on the node under test.
//!
//! Skips (never fails the gate) when the pinned OTP is absent or the private
//! epmd / peers cannot launch.

use dreamvm_test_toolchain::{SpawnedEpmd, free_port};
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

/// An OTP peer node with a relay that halts on demand.
///
/// `relay` answers `stop` by halting the whole node. Halting makes it a
/// connection-loss source rather than a process-death source: a `DOP_EXIT`
/// for one process would not exercise the node-down fan-out at all.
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
                "register(relay, self()), \
                 F = fun F() -> receive stop -> halt(0); _ -> F() end end, \
                 F().",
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

fn tagged_line<'a>(out: &'a str, tag: &str) -> Option<&'a str> {
    out.lines().find_map(|l| l.trim().strip_prefix(tag))
}

/// Every probe line, in the order the eval prints them.
const PROBES: &[&str] = &["NAME_MONITOR=", "SPAWN_MONITOR="];

/// The node-under-test eval.
///
/// Every receive carries a bounded `after`, so broken readiness or monitor
/// delivery reports as a named failure rather than a hung test binary. The
/// measured child stays alive until the relay halts its node, ensuring this
/// probe tests teardown of an established monitor rather than a pending spawn
/// request.
fn eval_src(uname: &str, ctrl_node: &str, subject_node: &str) -> String {
    format!(
        "{{ok,_}}=net_kernel:start([{uname},shortnames]), \
         pong=net_adm:ping('{ctrl_node}'), \
         pong=net_adm:ping('{subject_node}'), \
         CtrlRef = erlang:monitor(process, {{relay, '{ctrl_node}'}}), \
         {{relay, '{ctrl_node}'}} ! stop, \
         io:format(\"NAME_MONITOR=~p~n\", \
             [receive {{'DOWN',CtrlRef,process,_,R1}} -> R1 after 20000 -> 'TIMEOUT' end]), \
         Parent = self(), \
         Probe = fun() -> \
                     Parent ! {{spawn_ready, self()}}, \
                     receive after infinity -> ok end \
                 end, \
         Req = spawn_request('{subject_node}', Probe, \
                             [{{reply, error_only}}, monitor]), \
         Ready = receive {{spawn_ready, _Child}} -> ok after 20000 -> timeout end, \
         SpawnResult = \
             case Ready of \
                 ok -> \
                     {{relay, '{subject_node}'}} ! stop, \
                     receive \
                         {{spawn_reply, Req, error, R2}} -> \
                             {{spawn_reply_error, R2}}; \
                         {{'DOWN',Req,process,_,R3}} -> R3 \
                     after 20000 -> 'TIMEOUT' \
                     end; \
                 timeout -> 'READY_TIMEOUT' \
             end, \
         io:format(\"SPAWN_MONITOR=~p~n\", \
             [SpawnResult]), \
         halt(0)."
    )
}

fn probes_of(out: &str, who: &str) -> Vec<(String, String)> {
    PROBES
        .iter()
        .map(|tag| {
            let val = tagged_line(out, tag).unwrap_or_else(|| {
                panic!("{who} produced no {tag} line (dist bring-up failed?); got {out:?}")
            });
            ((*tag).to_owned(), val.trim().to_owned())
        })
        .collect()
}

#[test]
fn spawn_request_monitor_fires_noconnection_on_nodedown_like_otp() {
    let Some(otp_root) = mise_otp_root() else {
        eprintln!("skip: requires mise-pinned OTP 29.0.5 (run `mise install`)");
        return;
    };

    let epmd_port = free_port();
    let _epmd = match SpawnedEpmd::start(&otp_root, epmd_port) {
        Ok(g) => g,
        Err(e) => {
            eprintln!("skip: could not start a private epmd ({e})");
            return;
        }
    };

    let cookie = "spawn_mon_nodedown_cookie";

    // Resolve the short hostname from an OTP probe, so both runs dial the
    // identical peer sysnames.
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
    let Some(host) = tagged_line(&host_probe, "HOST=").map(|s| s.trim().to_string()) else {
        eprintln!("skip: could not resolve the short hostname; got {host_probe:?}");
        return;
    };

    // Each engine gets its own pair of peers: a peer halts during the run, so
    // it cannot be shared between the two runs, and the two probes cannot
    // share one either.
    let run =
        |engine: &str, uname: &str, ctrl_short: &str, subject_short: &str| -> Option<String> {
            let _ctrl = match PeerGuard::start(&otp_root, epmd_port, ctrl_short, cookie) {
                Ok(g) => g,
                Err(e) => {
                    eprintln!("skip: could not start the control peer node ({e})");
                    return None;
                }
            };
            let _subject = match PeerGuard::start(&otp_root, epmd_port, subject_short, cookie) {
                Ok(g) => g,
                Err(e) => {
                    eprintln!("skip: could not start the subject peer node ({e})");
                    return None;
                }
            };
            let eval = eval_src(
                uname,
                &format!("{ctrl_short}@{host}"),
                &format!("{subject_short}@{host}"),
            );
            let mut command = if engine == "otp" {
                let mut c = Command::new(otp_root.join("bin/erl"));
                c.args(["-noshell", "-setcookie", cookie, "-eval", &eval]);
                c
            } else {
                let mut c = Command::new(dream_bin());
                c.args(["erl", "-noshell", "-setcookie", cookie, "-eval", &eval]);
                c
            };
            command.env("ERL_EPMD_PORT", epmd_port.to_string());
            Some(stdout_of(command.stderr(Stdio::null())))
        };

    // OTP reference.
    let Some(otp_out) = run("otp", "smnotp", "smnoctl1", "smnosub1") else {
        return;
    };
    let otp = probes_of(&otp_out, "OTP reference");
    let otp_map: std::collections::HashMap<&str, &str> =
        otp.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect();

    // Sanity on the reference itself: if these do not hold, the probe is not
    // measuring what the comment claims and DREAM matching it means nothing.
    assert_eq!(
        otp_map["NAME_MONITOR="], "noconnection",
        "OTP sanity: a remote name monitor resolves with noconnection when the \
         node goes down\n(full: {otp_out:?})"
    );
    assert_eq!(
        otp_map["SPAWN_MONITOR="], "noconnection",
        "OTP sanity: after the child readiness signal, the monitor installed \
         by spawn_request resolves with noconnection when its parked child \
         dies with the node\n(full: {otp_out:?})"
    );

    // DREAM under test.
    let Some(dream_out) = run("dream", "smndrm", "smnoctl2", "smnosub2") else {
        return;
    };
    let dream = probes_of(&dream_out, "DREAM");

    assert_eq!(
        dream, otp,
        "DREAM's spawn_request monitor teardown diverges from OTP-29 on \
         node-down.\nOTP:   {otp_out:?}\nDREAM: {dream_out:?}"
    );
}
