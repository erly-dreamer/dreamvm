//! Two-node differential: monitors, demonitors and aliases across a
//! distribution connection, against pinned OTP 29.0.5.
//!
//! # What it proves
//!
//! A holder node runs a battery against processes it spawns on a target node,
//! through `DOP_MONITOR_P`, `DOP_DEMONITOR_P`, `DOP_MONITOR_P_EXIT` and alias
//! sends. Each probe goes past a single round trip:
//!
//! - monitors by `{Name, Node}`, of a missing name and of a dead pid, with the
//!   `DOWN` object and reason OTP reports;
//! - `demonitor/2` before and after the remote `DOWN` arrived, with `flush` and
//!   `info`;
//! - two monitors of one process, and a `{tag, Tag}` monitor;
//! - a message sent just before exiting arrives before the `DOWN`;
//! - aliases: `explicit_unalias`, `demonitor`, and `reply_demonitor` modes
//!   (answered by the target or by the holder itself), and sends to an alias
//!   after it is gone;
//! - a target-side monitor of a holder process.
//!
//! # Topology
//!
//! A private EPMD, a target node `T` that only waits, and a holder node `H`
//! whose stdout is the observable. The matrix runs OTP against OTP (the
//! oracle), a DREAM holder against an OTP target, and an OTP holder against a
//! DREAM target.

use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use dreamvm_test::toolchain::{SpawnedEpmd, free_port};

#[allow(unused_imports)]
use crate::support;

/// `$T` is replaced with the target node.
const HOLDER: &str = r#"
T = '$T',
pong = net_adm:ping(T),
Out = fun(K, V) -> io:format("~s=~0p~n", [K, V]) end,
Down = fun(Ref) -> receive {'DOWN', Ref, process, Obj, R} -> {Obj, R} after 5000 -> timeout end end,
None = fun(Pat) -> receive M when element(1, M) =:= Pat -> {unexpected, M} after 500 -> none end end,
Idle = fun() -> receive stop -> ok; {exit, R} -> exit(R) end end,
Self = self(),

N1 = spawn(T, fun() -> register(mon_named, self()), Self ! named_up, Idle() end),
receive named_up -> ok end,
R1 = monitor(process, {mon_named, T}),
N1 ! {exit, by_name},
{{mon_named, T}, by_name} = Down(R1),
Out("named_down", ok),

R2 = monitor(process, {mon_missing, T}),
{Obj2, Why2} = Down(R2),
Out("named_missing", {Obj2 =:= {mon_missing, T}, Why2}),

D3 = spawn(T, fun() -> ok end),
timer:sleep(300),
R3 = monitor(process, D3),
{D3, R3Reason} = Down(R3),
Out("dead_pid", R3Reason),

P4 = spawn(T, Idle),
R4 = monitor(process, P4),
P4 ! {exit, gone},
timer:sleep(500),
Out("demonitor_after_down", {demonitor(R4, [flush, info]), None('DOWN')}),

P5 = spawn(T, Idle),
R5 = monitor(process, P5),
Out("demonitor_before_down", demonitor(R5, [info])),
P5 ! {exit, gone},
Out("demonitor_before_down_mailbox", None('DOWN')),

P6 = spawn(T, Idle),
R6a = monitor(process, P6),
R6b = monitor(process, P6),
P6 ! {exit, twice},
Out("two_monitors", {Down(R6a), Down(R6b)} =:= {{P6, twice}, {P6, twice}}),

P7 = spawn(T, Idle),
R7 = monitor(process, P7, [{tag, remote_tag}]),
P7 ! {exit, tagged},
Out("tagged", receive {remote_tag, R7, process, P7, Rt} -> Rt after 5000 -> timeout end),

P8 = spawn(T, fun() -> receive go -> Self ! last_words, exit(after_words) end end),
R8 = monitor(process, P8),
P8 ! go,
First = receive last_words -> words; {'DOWN', R8, _, _, _} -> down after 5000 -> timeout end,
{Obj8, Why8} = Down(R8),
Out("message_before_down", {First, Obj8 =:= P8, Why8}),

A9 = alias(),
spawn(T, fun() -> A9 ! {via_alias, 1}, A9 ! {via_alias, 2} end),
Got9 = [receive {via_alias, I} -> I after 5000 -> timeout end || _ <- [1, 2]],
true = unalias(A9),
spawn(T, fun() -> A9 ! {via_alias, 3} end),
Out("alias_explicit", {Got9, None(via_alias)}),

P10 = spawn(T, fun() -> receive {reply_to, A} -> A ! {reply, 1}, A ! {reply, 2}, Idle() end end),
A10 = monitor(process, P10, [{alias, reply_demonitor}]),
P10 ! {reply_to, A10},
First10 = receive {reply, I10} -> I10 after 5000 -> timeout end,
Second10 = None(reply),
P10 ! {exit, after_reply},
Out("alias_reply_demonitor", {First10, Second10, None('DOWN')}),

P10s = spawn(T, Idle),
A10s = monitor(process, P10s, [{alias, reply_demonitor}]),
A10s ! self_reply,
SelfReply = receive self_reply -> got after 5000 -> timeout end,
P10s ! {exit, after_self_reply},
Out("alias_reply_demonitor_self", {SelfReply, None('DOWN')}),

P11 = spawn(T, fun() -> receive {reply_to, A} -> receive send_now -> A ! late end, Idle() end end),
A11 = monitor(process, P11, [{alias, demonitor}]),
P11 ! {reply_to, A11},
Out("alias_demonitor", demonitor(A11)),
P11 ! send_now,
Out("alias_demonitor_mailbox", None(late)),
P11 ! stop,

Local = spawn(fun() -> receive {exit, R} -> exit(R) end end),
spawn(T, fun() ->
              Ref = monitor(process, Local),
              Self ! reverse_monitoring,
              receive {'DOWN', Ref, process, Obj, R} -> Self ! {reverse_down, Obj =:= Local, R}
              after 5000 -> Self ! {reverse_down, timeout} end
          end),
receive reverse_monitoring -> ok end,
timer:sleep(200),
Local ! {exit, local_gone},
Out("reverse_monitor", receive {reverse_down, Same, Rr} -> {Same, Rr}; {reverse_down, X} -> X after 6000 -> timeout end),

Out("connected", lists:member(T, nodes())),
halt().
"#;

const TARGET: &str = "receive after 60000 -> ok end, halt().";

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
    let cookie = "monitor_alias_cookie";
    let binary = |dream: bool| {
        if dream {
            support::dream_bin()
        } else {
            otp.join("bin/erl")
        }
    };
    let target_name = format!("mon_target_{label}");
    let mut target = node_command(&binary(target_dream), target_dream, otp, epmd_port)
        .args(["-noshell", "-sname", &target_name, "-setcookie", cookie])
        .args(["-eval", TARGET])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("start the target");
    wait_registered(otp, epmd_port, &target_name);
    let target_node = format!("{target_name}@{}", short_host_name(otp));
    let holder = node_command(&binary(holder_dream), holder_dream, otp, epmd_port)
        .args(["-noshell", "-sname", &format!("mon_holder_{label}")])
        .args(["-setcookie", cookie])
        .args(["-eval", &HOLDER.replace("$T", &target_node)])
        .stderr(Stdio::null())
        .output()
        .expect("run the holder");
    let _ = target.kill();
    let _ = target.wait();
    String::from_utf8_lossy(&holder.stdout)
        .lines()
        .map(str::trim)
        .filter(|l| l.contains('='))
        .map(str::to_owned)
        .collect()
}

#[test]
fn remote_monitors_demonitors_and_aliases_match_otp() {
    let otp = support::otp_root().expect("requires the mise-pinned OTP 29.0.5");
    let oracle = run_pair(&otp, false, false, "otp");
    assert_eq!(
        oracle.len(),
        16,
        "the pinned oracle must complete the battery: {oracle:?}"
    );
    assert_eq!(oracle.last().map(String::as_str), Some("connected=true"));
    for (holder_dream, target_dream, label) in [(true, false, "dholder"), (false, true, "dtarget")]
    {
        assert_eq!(
            run_pair(&otp, holder_dream, target_dream, label),
            oracle,
            "{label}: DREAM must monitor, demonitor and alias across nodes as OTP does"
        );
    }
}
