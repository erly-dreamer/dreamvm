//! Two-node differential: a local pid's text is its wire identity.
//!
//! `pid_to_list/1` prints `<0.Number.Serial>` with the numbers `NEW_PID_EXT`
//! carries, so a peer that receives the pid prints the same number and serial
//! under its own channel for the sending node, and `list_to_pid/1` of either
//! text names the same process. One OTP peer on a private EPMD is the remote
//! node; the node under test is OTP `erl` for the reference and `dreamvm erl`
//! for DREAM, and both must report the same agreement.

use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use dreamvm_test::toolchain::{SpawnedEpmd, free_port};

#[allow(unused_imports)]
use crate::support;

struct PeerGuard(Child);

impl PeerGuard {
    fn start(otp_root: &Path, epmd_port: u16, node: &str, cookie: &str) -> Self {
        let peer = Command::new(otp_root.join("bin/erl"))
            .env("ERL_EPMD_PORT", epmd_port.to_string())
            .args([
                "-noshell",
                "-sname",
                node,
                "-setcookie",
                cookie,
                "-eval",
                "receive stop -> halt() end.",
            ])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("start the OTP peer");
        Self(peer)
    }
}

impl Drop for PeerGuard {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// The peer's node name, once it has registered with the private EPMD.
fn wait_for_peer(otp: &Path, epmd_port: u16, name: &str) -> String {
    let deadline = Instant::now() + Duration::from_secs(15);
    loop {
        let names = Command::new(otp.join("bin/erl"))
            .env("ERL_EPMD_PORT", epmd_port.to_string())
            .args([
                "-noshell",
                "-eval",
                &format!(
                    "{{ok,H}}=inet:gethostname(), {{ok,Ns}}=net_adm:names(), \
                     [io:format(\"PEER={name}@~s~n\",[H]) || {{\"{name}\",_}} <- Ns], \
                     halt()."
                ),
            ])
            .stdin(Stdio::null())
            .output()
            .expect("query EPMD");
        let text = String::from_utf8_lossy(&names.stdout).into_owned();
        if let Some(node) = text.lines().find_map(|l| l.strip_prefix("PEER=")) {
            return node.to_owned();
        }
        assert!(Instant::now() < deadline, "the OTP peer never registered");
        std::thread::sleep(Duration::from_millis(100));
    }
}

/// The `PIDTEXT=` line a node under test prints.
fn pid_text_line(mut command: Command, who: &str) -> String {
    let output = command
        .stdin(Stdio::null())
        .output()
        .unwrap_or_else(|e| panic!("run the {who} node: {e}"));
    let stdout = String::from_utf8_lossy(&output.stdout);
    stdout
        .lines()
        .find_map(|line| line.strip_prefix("PIDTEXT="))
        .map(str::to_owned)
        .unwrap_or_else(|| {
            panic!(
                "{who} produced no PIDTEXT= line ({}):\nstdout: {stdout}\nstderr: {}",
                output.status,
                String::from_utf8_lossy(&output.stderr)
            )
        })
}

#[test]
fn pid_text_agrees_with_the_peer_like_otp() {
    let otp = support::otp_root().expect("requires the mise-pinned OTP 29.0.5");
    let epmd_port = free_port();
    let _epmd = SpawnedEpmd::start(&otp, epmd_port).expect("private EPMD");
    let cookie = "pid_text_cookie";
    let _peer = PeerGuard::start(&otp, epmd_port, "pid_text_peer", cookie);
    let peer = wait_for_peer(&otp, epmd_port, "pid_text_peer");

    // `Tail` drops the channel number, keeping `Number.Serial>`.
    let eval = |name: &str| {
        format!(
            "{{ok,_}}=net_kernel:start([{name},shortnames]), \
             pong=net_adm:ping('{peer}'), \
             Tail = fun(T) -> tl(lists:dropwhile(fun(C) -> C =/= $. end, T)) end, \
             Ps = [self(), whereis(init), whereis(code_server) \
                   | [spawn(fun() -> receive stop -> ok end end) || _ <- lists:seq(1, 4)]], \
             Local = [Tail(pid_to_list(P)) || P <- Ps], \
             Remote = [Tail(rpc:call('{peer}', erlang, pid_to_list, [P])) || P <- Ps], \
             Back = [rpc:call('{peer}', erlang, list_to_pid, \
                              [rpc:call('{peer}', erlang, pid_to_list, [P])]) =:= P || P <- Ps], \
             Own = [list_to_pid(pid_to_list(P)) =:= P || P <- Ps], \
             RemoteChannel = [lists:nth(2, rpc:call('{peer}', erlang, pid_to_list, [P])) || P <- Ps], \
             io:format(\"PIDTEXT=~w~n\", [{{Local =:= Remote, lists:usort(Back), lists:usort(Own), \
                                           lists:usort([C =/= $0 || C <- RemoteChannel])}}]), \
             halt()."
        )
    };
    let mut lines = Vec::new();
    for (who, name, binary, prefix) in [
        ("OTP", "pid_text_otp", otp.join("bin/erl"), None),
        ("DREAM", "pid_text_dream", support::dream_bin(), Some("erl")),
    ] {
        let mut command = Command::new(binary);
        command.args(prefix);
        command
            .env("ERL_EPMD_PORT", epmd_port.to_string())
            .env("DREAMVM_OTP_ROOT", &otp)
            .env("RUST_LOG", "off")
            .args(["-noshell", "-setcookie", cookie, "-eval", &eval(name)]);
        lines.push(pid_text_line(command, who));
    }

    assert_eq!(
        lines[0], "{true,[true],[true],[true]}",
        "OTP sanity: the probe measures what it claims"
    );
    assert_eq!(
        lines[1], lines[0],
        "DREAM's pid text must be the identity its peer prints and parses"
    );
}
