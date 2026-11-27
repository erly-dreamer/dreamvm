//! Two-node differential: identities of a node's previous incarnation, against
//! pinned OTP 29.0.5.
//!
//! # What it proves
//!
//! A holder keeps a pid and an alias from the target's first incarnation. The
//! target restarts under the same name with a new creation and reconnects. Then
//! the holder links, monitors, sends, aliases and `exit/2`s the stale identities.
//! OTP's receiver treats a pid or reference of its own name with another creation
//! as belonging to no live process (`dist.c`, `erts_net_message`): a link is
//! answered `noproc`, a send, alias send or exit signal is dropped, and the
//! connection stays up. The second incarnation recreates the same pid and alias
//! at the same boot position, so a receiver that ignored the creation would
//! deliver them to the new process.
//!
//! # Topology
//!
//! A private EPMD, a holder node `H` and a target node `T` started twice under
//! one short name. The holder's stdout is the observable. The matrix runs OTP
//! against OTP (the oracle), an OTP holder against a DREAM target, and a DREAM
//! holder against an OTP target.

use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use dreamvm_test::toolchain::{SpawnedEpmd, free_port};

#[allow(unused_imports)]
use crate::support;

const HOLDER: &str = "register(holder, self()), \
    process_flag(trap_exit, true), \
    receive {old, P, Alias, From} -> From ! ack after 30000 -> P = Alias = none, io:format(\"NO_OLD~n\") end, \
    receive {go, Ctl} -> \
        N = node(Ctl), \
        io:format(\"STALE_SAME_NAME=~p~n\", [node(P) =:= N]), \
        L = link(P), \
        LinkExit = receive {'EXIT', P, R} -> R after 3000 -> none end, \
        io:format(\"STALE_LINK=~p/~p~n\", [L, LinkExit]), \
        M = monitor(process, P), \
        Down = receive {'DOWN', M, process, P, R2} -> R2 after 3000 -> none end, \
        io:format(\"STALE_MONITOR=~p~n\", [Down]), \
        P ! stale_send, \
        Alias ! stale_alias, \
        exit(P, kill), \
        Ctl ! {probe, self()}, \
        Saw = receive {probe_reply, S} -> S after 8000 -> no_reply end, \
        io:format(\"STALE_TARGET_SAW=~p~n\", [Saw]), \
        io:format(\"STALE_CONNECTED=~p~n\", [lists:member(N, nodes())]), \
        Ctl ! done \
    after 30000 -> io:format(\"NO_GO~n\") end, \
    halt().";

/// Both incarnations create a collecting process and an alias at the same point,
/// so the second one's identities match the first's but for the creation.
fn target_eval(holder: &str, incarnation: u8) -> String {
    let common = "P = spawn(fun() -> (fun Loop(Acc) -> receive \
                      {report, From} -> From ! {p_msgs, lists:reverse(Acc)}, Loop(Acc); \
                      Msg -> Loop([Msg | Acc]) end end)([]) end), \
                  Alias = alias(), ";
    let rest = if incarnation == 1 {
        format!(
            "{{holder, '{holder}'}} ! {{old, P, Alias, self()}}, \
             receive ack -> ok after 15000 -> ok end, halt()."
        )
    } else {
        format!(
            "{{holder, '{holder}'}} ! {{go, self()}}, \
             receive {{probe, From}} -> \
                 P ! {{report, self()}}, \
                 Msgs = receive {{p_msgs, Ms}} -> Ms after 2000 -> dead end, \
                 AliasMsgs = receive stale_alias -> [stale_alias] after 500 -> [] end, \
                 From ! {{probe_reply, {{is_process_alive(P), Msgs, AliasMsgs}}}} \
             after 20000 -> ok end, \
             receive done -> ok after 15000 -> ok end, \
             halt()."
        )
    };
    format!("{common}{rest}")
}

/// An `erl` command line for `binary`, which is OTP's `erl` or `dreamvm`.
fn node_command(binary: &Path, dream: bool, otp: &Path, epmd_port: u16) -> Command {
    let mut command = Command::new(binary);
    if dream {
        command.arg("erl");
    }
    command
        .env("ERL_EPMD_PORT", epmd_port.to_string())
        .env("DREAMVM_OTP_ROOT", otp)
        .env("RUST_LOG", "off")
        .stdin(Stdio::null());
    command
}

/// The host part OTP gives a `-sname` node.
fn short_host_name(otp: &Path) -> String {
    let out = Command::new(otp.join("bin/erl"))
        .args([
            "-noshell",
            "-eval",
            "io:format(\"~s\",[element(2,inet:gethostname())]), halt().",
        ])
        .stdin(Stdio::null())
        .output()
        .expect("resolve the host name");
    String::from_utf8_lossy(&out.stdout).trim().to_owned()
}

fn wait_registered(otp: &Path, epmd_port: u16, name: &str) {
    let deadline = Instant::now() + Duration::from_secs(15);
    loop {
        let names = Command::new(otp.join("bin/erl"))
            .env("ERL_EPMD_PORT", epmd_port.to_string())
            .args([
                "-noshell",
                "-eval",
                "{ok,Ns}=net_adm:names(), io:format(\"~p\",[Ns]), halt().",
            ])
            .stdin(Stdio::null())
            .output()
            .expect("query EPMD");
        if String::from_utf8_lossy(&names.stdout).contains(name) {
            return;
        }
        assert!(Instant::now() < deadline, "{name} never registered");
        std::thread::sleep(Duration::from_millis(100));
    }
}

fn run_pair(otp: &Path, holder_dream: bool, target_dream: bool, label: &str) -> Vec<String> {
    let epmd_port = free_port();
    let _epmd = SpawnedEpmd::start(otp, epmd_port).expect("private EPMD");
    let cookie = "stale_incarnation_cookie";
    let binary = |dream: bool| {
        if dream {
            support::dream_bin()
        } else {
            otp.join("bin/erl")
        }
    };
    let holder_name = format!("stale_holder_{label}");
    let target_name = format!("stale_target_{label}");
    let holder = node_command(&binary(holder_dream), holder_dream, otp, epmd_port)
        .args(["-noshell", "-sname", &holder_name, "-setcookie", cookie])
        .args(["-eval", HOLDER])
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .expect("start the holder");
    wait_registered(otp, epmd_port, &holder_name);
    let host = short_host_name(otp);
    let holder_node = format!("{holder_name}@{host}");
    for incarnation in [1, 2] {
        let out = node_command(&binary(target_dream), target_dream, otp, epmd_port)
            .args(["-noshell", "-sname", &target_name, "-setcookie", cookie])
            .args(["-eval", &target_eval(&holder_node, incarnation)])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .expect("run a target incarnation");
        assert!(
            out.success(),
            "{label}: target incarnation {incarnation} failed"
        );
    }
    let holder_out = holder.wait_with_output().expect("collect the holder");
    String::from_utf8_lossy(&holder_out.stdout)
        .lines()
        .map(str::trim)
        .filter(|l| l.starts_with("STALE_") || l.starts_with("NO_"))
        .map(str::to_owned)
        .collect()
}

#[test]
fn stale_incarnation_identities_reach_no_process_like_otp() {
    let otp = support::otp_root().expect("requires the mise-pinned OTP 29.0.5");
    let oracle = run_pair(&otp, false, false, "otp");
    assert_eq!(
        oracle,
        [
            "STALE_SAME_NAME=true",
            "STALE_LINK=true/noproc",
            "STALE_MONITOR=noproc",
            "STALE_TARGET_SAW={true,[],[]}",
            "STALE_CONNECTED=true",
        ],
        "the pinned oracle must answer stale identities as no process"
    );
    for (holder_dream, target_dream, label) in [(false, true, "dtarget"), (true, false, "dholder")]
    {
        assert_eq!(
            run_pair(&otp, holder_dream, target_dream, label),
            oracle,
            "{label}: DREAM must treat a previous incarnation's identities as OTP does"
        );
    }
}
