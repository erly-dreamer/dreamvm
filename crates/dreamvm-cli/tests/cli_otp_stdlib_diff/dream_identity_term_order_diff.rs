//! Differential: term order of pids, ports and references across nodes, against OTP-29.
//!
//! OTP orders them in `erts_cmp` (`erts/emulator/beam/utils.c`): pids by serial, then
//! number, then node; ports by number between two local ports, by node alone between a
//! local and a remote one, and by node then number between remote ones; references by
//! node, then by their ids from the most significant down. Nodes compare by name as atoms
//! do, then by creation. `global`'s lockers sort `[self(), HisLocker]` into lock ids, so a
//! node that orders a local pid against a remote one differently builds different ids and
//! `global:sync/0` never completes.
//!
//! Real pid and reference numbers differ between engines, so the probe builds its
//! identities from wire bytes with chosen numbers: local ones on the node under test's
//! own name and creation, and remote ones on nodes whose names sort before and after
//! it. The constant OTP peer's registered pid joins them as a real remote identity.
//!
//! Skips (never fails the gate) when the pinned OTP is absent or the private epmd or
//! peer cannot start.

use dreamvm_test::toolchain::{SpawnedEpmd, free_port};
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::time::Duration;

#[allow(unused_imports)]
use crate::support;

use support::{assert_result_lines_match, dream_bin, otp_root, result_lines, tool_bin};

struct PeerGuard {
    peer: Child,
}

impl PeerGuard {
    fn start(otp_root: &Path, epmd_port: u16, node: &str, cookie: &str) -> std::io::Result<Self> {
        let peer = Command::new(tool_bin(otp_root, "erl"))
            .env("ERL_EPMD_PORT", epmd_port.to_string())
            .args(["-noshell", "-boot", "no_dot_erlang"])
            .args(["-sname", node, "-setcookie", cookie, "-eval"])
            .arg(
                "register(orderpeer, self()), \
                 Loop = fun L() -> receive {From, pid} -> From ! {peer_pid, self()}, L() end end, \
                 Loop().",
            )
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

/// Builds labelled identities, sorts them, and prints the labels in term order, then
/// every pairwise `<` outcome so a single misplaced comparison is visible.
fn eval_src(uname: &str, peer_node: &str) -> String {
    format!(
        "{{ok,_}} = net_kernel:start([{uname}, shortnames]), \
         pong = net_adm:ping('{peer_node}'), \
         {{orderpeer, '{peer_node}'}} ! {{self(), pid}}, \
         PeerPid = receive {{peer_pid, P}} -> P after 10000 -> exit(no_peer) end, \
         Atom = fun(A) -> B = atom_to_binary(A), <<119, (byte_size(B)), B/binary>> end, \
         Me = node(), Cr = erlang:system_info(creation), \
         Pid = fun(N, C, Id, Ser) -> binary_to_term(<<131, 88, (Atom(N))/binary, Id:32, Ser:32, C:32>>) end, \
         Port = fun(N, C, Id) -> binary_to_term(<<131, 120, (Atom(N))/binary, Id:64, C:32>>) end, \
         Ref = fun(N, C, Ids) -> binary_to_term(<<131, 90, (length(Ids)):16, (Atom(N))/binary, C:32, \
                    (<< <<I:32>> || I <- Ids >>)/binary>>) end, \
         Before = 'a@x', After = 'zzzz@x', \
         Ids = [{{local_pid_5_0, Pid(Me, Cr, 5, 0)}}, {{local_pid_3_1, Pid(Me, Cr, 3, 1)}}, \
                {{before_pid_4_0, Pid(Before, 1, 4, 0)}}, {{before_pid_5_0, Pid(Before, 1, 5, 0)}}, \
                {{after_pid_5_0, Pid(After, 1, 5, 0)}}, {{after_pid_2_1, Pid(After, 1, 2, 1)}}, \
                {{before_pid_5_0_newer, Pid(Before, 2, 5, 0)}}, {{peer_pid, PeerPid}}, \
                {{local_port_7, Port(Me, Cr, 7)}}, {{local_port_2, Port(Me, Cr, 2)}}, \
                {{before_port_9, Port(Before, 1, 9)}}, {{after_port_1, Port(After, 1, 1)}}, \
                {{after_port_0, Port(After, 1, 0)}}, \
                {{local_ref, Ref(Me, Cr, [1, 2, 3])}}, {{local_ref_low, Ref(Me, Cr, [9, 9, 0])}}, \
                {{before_ref, Ref(Before, 1, [9, 9, 9])}}, {{after_ref, Ref(After, 1, [0, 0, 1])}}, \
                {{after_ref_long, Ref(After, 1, [0, 0, 1, 0, 0])}}, \
                {{after_ref_wide, Ref(After, 1, [0, 0, 1, 0, 1])}}], \
         Sorted = lists:sort(fun({{_, A}}, {{_, B}}) -> A =< B end, Ids), \
         io:format(\"order|~w~n\", [[L || {{L, _}} <- Sorted]]), \
         [io:format(\"lt|~w|~w|~w~n\", [La, Lb, A < B]) || {{La, A}} <- Ids, {{Lb, B}} <- Ids, La < Lb], \
         io:format(\"eq_long|~w~n\", [Ref(After, 1, [0, 0, 1]) =:= Ref(After, 1, [0, 0, 1, 0, 0])]), \
         halt(0)."
    )
}

struct Transcript {
    rows: Vec<String>,
    stdout: String,
    stderr: String,
    status: Option<i32>,
}

fn run(cmd: &mut Command) -> Transcript {
    let out = cmd.output().expect("spawn node under test");
    let stdout = String::from_utf8_lossy(&out.stdout).into_owned();
    Transcript {
        rows: result_lines(&stdout),
        stdout,
        stderr: String::from_utf8_lossy(&out.stderr).into_owned(),
        status: out.status.code(),
    }
}

fn short_hostname(otp_root: &Path, epmd_port: u16) -> Option<String> {
    let out = run(Command::new(tool_bin(otp_root, "erl"))
        .env("ERL_EPMD_PORT", epmd_port.to_string())
        .args([
            "-noshell",
            "-eval",
            "io:format(\"host|~s~n\",[element(2,inet:gethostname())]), halt().",
        ])
        .stderr(Stdio::null()));
    out.rows
        .first()
        .and_then(|l| l.split_once('|'))
        .map(|(_, host)| host.trim().to_string())
}

#[test]
fn pids_ports_and_refs_sort_across_nodes_like_pinned_otp() {
    let Some(otp_root) = otp_root() else {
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
    let cookie = "identity_term_order_cookie";
    let peer_short = "orderpeer";
    let _peer = match PeerGuard::start(&otp_root, epmd_port, peer_short, cookie) {
        Ok(g) => g,
        Err(e) => {
            eprintln!("skip: could not start the OTP peer node ({e})");
            return;
        }
    };
    let Some(host) = short_hostname(&otp_root, epmd_port) else {
        eprintln!("skip: could not resolve the short hostname");
        return;
    };
    let peer_node = format!("{peer_short}@{host}");

    // Both nodes under test share a short name, so their own node sorts at the same place.
    let otp = run(Command::new(tool_bin(&otp_root, "erl"))
        .env("ERL_EPMD_PORT", epmd_port.to_string())
        .args(["-noshell", "-boot", "no_dot_erlang"])
        .args(["-setcookie", cookie, "-eval"])
        .arg(eval_src("orderdut", &peer_node))
        .stderr(Stdio::null()));
    assert_eq!(
        otp.status,
        Some(0),
        "pinned OTP term-order probe failed:\nstdout: {}\nstderr: {}",
        otp.stdout,
        otp.stderr
    );
    // Pin the rules themselves, so a changed oracle cannot make the comparison vacuous.
    for row in [
        // Pids compare serial before node, so a local pid sorts among remote ones.
        "lt|before_pid_5_0|local_pid_3_1|true",
        "lt|after_pid_5_0|local_pid_5_0|false",
        "lt|after_pid_2_1|local_pid_3_1|true",
        // Ports between a local and a remote node compare only the nodes.
        "lt|before_port_9|local_port_2|true",
        "lt|after_port_0|local_port_7|false",
        // References compare node first, and a zero high word changes nothing.
        "lt|after_ref|local_ref_low|false",
        "eq_long|true",
    ] {
        assert!(
            otp.rows.iter().any(|r| r == row),
            "pinned OTP 29.0.5 identity order changed, missing {row}:\n{}",
            otp.stdout
        );
    }

    let dream = run(Command::new(dream_bin())
        .env("ERL_EPMD_PORT", epmd_port.to_string())
        .env("DREAMVM_OTP_ROOT", &otp_root)
        .env("RUST_LOG", "off")
        .args(["erl", "-noshell"])
        .args(["-setcookie", cookie, "-eval"])
        .arg(eval_src("orderdut", &peer_node))
        .stderr(Stdio::null()));
    assert_eq!(
        dream.status,
        Some(0),
        "DREAM term-order probe failed:\nstdout: {}\nstderr: {}",
        dream.stdout,
        dream.stderr
    );
    assert_result_lines_match(
        &dream.rows,
        &otp.rows,
        &dream.stderr,
        "pid, port and reference term order across nodes",
    );
}
