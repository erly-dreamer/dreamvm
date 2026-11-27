//! Two-node differential: group leaders across a distribution connection,
//! against pinned OTP 29.0.5.
//!
//! # What it proves
//!
//! - A process spawned on the node under test by a remote requester runs under
//!   the requester's group leader (`DOP_SPAWN_REQUEST` carries it), so its
//!   `io:format/1` prints on the requester, and keeps doing so after the child
//!   collects garbage.
//! - `group_leader/2` from the requester onto a process of the node under test
//!   (`DOP_GROUP_LEADER`) redirects that process's output the same way.
//!   A `spawn_request/5` back to the requester from that process carries the
//!   remote group leader out in its `DOP_SPAWN_REQUEST`, so the child prints on
//!   the requester too.
//! - A remotely spawned fun that closes over a tuple and dies of an uncaught error
//!   leaves the node under test running, and its error report goes where OTP
//!   sends it. The report carries the requester's group leader, a remote pid.
//! - A spawn refused at the process limit answers `system_limit`, and OTP's
//!   "Too many processes" report (`erl_process.c:12538`) goes to the system
//!   logger with the requester's group leader, so it appears where OTP shows it.
//!
//! # Topology
//!
//! A fresh OTP requester `R` per run; its stdout is the observable. The node
//! under test (OTP `erl`, then `dreamvm erl`) starts distribution, dials `R`, and
//! answers `R`'s requests over that connection.

use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use dreamvm_test::toolchain::{SpawnedEpmd, free_port};

#[allow(unused_imports)]
use crate::support;

const REQUESTER: &str = "register(relay, self()), \
    receive {go, Target, Printer, Main} -> \
        Me = self(), \
        spawn(Target, fun() -> io:format(\"GL_CHILD_OUTPUT~n\"), \
                               _ = lists:sum(lists:seq(1, 300000)), erlang:garbage_collect(), \
                               io:format(\"GL_CHILD_AFTER_GC~n\"), Me ! child_done end), \
        receive child_done -> ok after 8000 -> io:format(\"GL_CHILD_TIMEOUT~n\") end, \
        Env = {crash_env, 1}, \
        spawn(Target, fun() -> element(5, Env) end), \
        timer:sleep(1000), \
        io:format(\"GL_CRASH_TARGET=~p~n\", [net_adm:ping(Target)]), \
        true = group_leader(group_leader(), Printer), \
        Printer ! print_now, \
        receive printed -> ok after 8000 -> io:format(\"GL_SET_TIMEOUT~n\") end, \
        Main ! {fill, self()}, \
        receive filled -> ok after 8000 -> io:format(\"FILL_TIMEOUT~n\") end, \
        R = spawn_request(Target, erlang, node, [], []), \
        receive {spawn_reply, R, error, E} -> io:format(\"LIMIT_REPLY=~p~n\", [E]); \
                {spawn_reply, R, ok, _} -> io:format(\"LIMIT_REPLY=ok~n\") \
        after 8000 -> io:format(\"LIMIT_REPLY=timeout~n\") end, \
        timer:sleep(1500), \
        Main ! done \
    after 30000 -> io:format(\"NO_TARGET~n\") end, \
    halt().";

fn target_eval(name: &str, requester: &str) -> String {
    format!(
        "{{ok,_}} = net_kernel:start([{name}, shortnames]), \
         pong = net_adm:ping('{requester}'), \
         Main = self(), \
         Printer = spawn(fun() -> receive print_now -> io:format(\"GL_SET_OUTPUT~n\"), \
             R = spawn_request('{requester}', io, format, [\"GL_OUTBOUND_SPAWN_OUTPUT~n\"], [monitor]), \
             receive {{spawn_reply, R, ok, _}} -> \
                         receive {{'DOWN', R, process, _, _}} -> ok after 8000 -> ok end; \
                     {{spawn_reply, R, error, E}} -> io:format(\"GL_OUTBOUND_SPAWN_ERROR=~p~n\", [E]) \
             after 8000 -> io:format(\"GL_OUTBOUND_SPAWN_TIMEOUT~n\") end, \
                                  {{relay, '{requester}'}} ! printed end end), \
         {{relay, '{requester}'}} ! {{go, node(), Printer, Main}}, \
         receive {{fill, From}} -> \
             Park = fun() -> receive stop -> ok end end, \
             Fill = fun F(Acc) -> try spawn(Park) of P -> F([P | Acc]) \
                                  catch error:system_limit -> Acc end end, \
             Parked = Fill([]), \
             From ! filled, \
             receive done -> [P ! stop || P <- Parked] after 20000 -> ok end \
         after 20000 -> ok end, \
         halt()."
    )
}

/// The requester-side observations, plus whether the target printed the report itself.
fn observe(requester_out: &str, target_out: &str) -> Vec<String> {
    let mut seen: Vec<String> = requester_out
        .lines()
        .map(str::trim)
        .filter(|l| {
            l.starts_with("GL_")
                || l.starts_with("LIMIT_REPLY=")
                || l.starts_with("FILL_")
                || l.starts_with("NO_TARGET")
        })
        .map(str::to_owned)
        .collect();
    seen.push(format!(
        "REPORT_ON_REQUESTER={}",
        requester_out.contains("Too many processes")
    ));
    seen.push(format!(
        "REPORT_ON_TARGET={}",
        target_out.contains("Too many processes")
    ));
    // The uncaught error of a remotely spawned fun is reported with the requester's
    // (remote) group leader, which the target must copy into the report intact.
    seen.push(format!(
        "CRASH_REPORT_ON_REQUESTER={}",
        requester_out.contains("{crash_env,1}")
    ));
    seen.push(format!(
        "CRASH_REPORT_ON_TARGET={}",
        target_out.contains("{crash_env,1}")
    ));
    seen
}

#[test]
fn remote_group_leaders_route_output_and_reports_like_otp() {
    let otp = support::otp_root().expect("requires the mise-pinned OTP 29.0.5");
    let epmd_port = free_port();
    let _epmd = SpawnedEpmd::start(&otp, epmd_port).expect("private EPMD");
    let cookie = "group_leader_cookie";
    let host = String::from_utf8_lossy(
        &Command::new(otp.join("bin/erl"))
            .args([
                "-noshell",
                "-eval",
                "io:format(\"~s\",[element(2,inet:gethostname())]), halt().",
            ])
            .stdin(Stdio::null())
            .output()
            .expect("resolve the host name")
            .stdout,
    )
    .trim()
    .to_owned();

    let mut results = Vec::new();
    for (who, target, binary, prefix) in [
        ("OTP", "gl_target_otp", otp.join("bin/erl"), None),
        (
            "DREAM",
            "gl_target_dream",
            support::dream_bin(),
            Some("erl"),
        ),
    ] {
        let requester_name = format!("gl_requester_{}", who.to_lowercase());
        let requester_node = format!("{requester_name}@{host}");
        let requester = Command::new(otp.join("bin/erl"))
            .env("ERL_EPMD_PORT", epmd_port.to_string())
            .args(["-noshell", "-sname", &requester_name, "-setcookie", cookie])
            .args(["-eval", REQUESTER])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .expect("start the OTP requester");

        // The requester must be registered before the target dials it.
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
            if String::from_utf8_lossy(&names.stdout).contains(&requester_name) {
                break;
            }
            assert!(
                Instant::now() < deadline,
                "{who}: the requester never registered"
            );
            std::thread::sleep(Duration::from_millis(100));
        }

        let mut command = Command::new(binary);
        command.args(prefix);
        let target_out = command
            .env("ERL_EPMD_PORT", epmd_port.to_string())
            .env("DREAMVM_OTP_ROOT", &otp)
            .env("RUST_LOG", "off")
            .args(["+P", "1024", "-noshell", "-setcookie", cookie])
            .args(["-eval", &target_eval(target, &requester_node)])
            .stdin(Stdio::null())
            .output()
            .expect("run the node under test");
        let requester_out = requester
            .wait_with_output()
            .expect("collect the requester output");
        results.push(observe(
            &String::from_utf8_lossy(&requester_out.stdout),
            &format!(
                "{}{}",
                String::from_utf8_lossy(&target_out.stdout),
                String::from_utf8_lossy(&target_out.stderr)
            ),
        ));
    }

    assert!(
        results[0].contains(&"GL_CHILD_OUTPUT".to_owned())
            && results[0].contains(&"LIMIT_REPLY=system_limit".to_owned()),
        "OTP sanity: the probe measures what it claims: {:?}",
        results[0]
    );
    assert_eq!(
        results[1], results[0],
        "DREAM must route remote group-leader output and reports as OTP does"
    );
}
