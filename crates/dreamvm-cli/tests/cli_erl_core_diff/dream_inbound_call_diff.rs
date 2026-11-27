//! Two-node differential: calls an OTP node makes into the node under test over a
//! connection the OTP node opened, against pinned OTP 29.0.5.
//!
//! # What it proves
//!
//! `gen_server:call/3`, `rpc:call/4`, `erpc:call/4` and `net_adm:ping/1` all
//! answer the caller through an alias, an OTP pid reference with five ids
//! (`ERTS_PID_REF_NUMBERS`, `erts/emulator/beam/erl_term.h`). The node under test
//! must keep every id of a received reference and send it back intact, or OTP
//! never matches the reply. The probe also checks a plain alias reply, how the
//! node under test prints the alias (`#Ref<Channel.N4.N3.N2.N1.N0>`; the channel
//! number is VM-local, so it is reduced away) and that it compares equal to itself.
//!
//! # Topology
//!
//! The node under test (OTP `erl`, then `dreamvm erl`) starts with `-sname` and
//! writes a ready file once its `-eval` runs; a fresh OTP caller then dials it.

use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use dreamvm_test::toolchain::{SpawnedEpmd, free_port};

#[allow(unused_imports)]
use crate::support;

fn target_eval(ready: &Path) -> String {
    format!(
        "register(probe, self()), ok = file:write_file(\"{}\", <<\"ready\">>), \
         receive {{alias, Caller, Alias}} -> \
             [_ | Ids] = string:split(lists:droplast(ref_to_list(Alias) -- \"#Ref<\"), \".\", all), \
             Caller ! {{shape, length(Ids), Alias =:= Alias}}, \
             Alias ! {{by_alias, ok}} \
         after 30000 -> ok end, \
         receive stop -> ok after 30000 -> ok end, \
         halt().",
        ready.display()
    )
}

fn caller_eval(target: &str) -> String {
    format!(
        "true = net_kernel:connect_node('{target}'), \
         A = erlang:alias([reply]), \
         {{probe, '{target}'}} ! {{alias, self(), A}}, \
         Shape = receive {{shape, N, Eq}} -> {{N, Eq}} after 5000 -> timeout end, \
         AliasReply = receive {{by_alias, R}} -> R after 5000 -> timeout end, \
         Ping = net_adm:ping('{target}'), \
         Rpc = rpc:call('{target}', erlang, node, [], 5000) =:= '{target}', \
         Erpc = (catch erpc:call('{target}', erlang, length, [[a, b]], 5000)), \
         Call = (catch gen_server:call({{net_kernel, '{target}'}}, {{is_auth, node()}}, 5000)), \
         {{probe, '{target}'}} ! stop, \
         io:format(\"CALLS=~w~n\", [{{Shape, AliasReply, Ping, Rpc, Erpc, Call}}]), \
         halt()."
    )
}

#[test]
fn otp_initiated_calls_into_the_node_under_test_match_otp() {
    let otp = support::otp_root().expect("requires the mise-pinned OTP 29.0.5");
    let epmd_port = free_port();
    let _epmd = SpawnedEpmd::start(&otp, epmd_port).expect("private EPMD");
    let cookie = "inbound_call_cookie";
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
    let scratch = tempfile::tempdir().expect("scratch directory");

    let mut results = Vec::new();
    for (who, name, binary, prefix) in [
        ("OTP", "inbound_otp", otp.join("bin/erl"), None),
        ("DREAM", "inbound_dream", support::dream_bin(), Some("erl")),
    ] {
        let ready = scratch.path().join(format!("{name}.ready"));
        let mut command = Command::new(binary);
        command.args(prefix);
        let mut target = command
            .env("ERL_EPMD_PORT", epmd_port.to_string())
            .env("DREAMVM_OTP_ROOT", &otp)
            .env("RUST_LOG", "off")
            .args(["-noshell", "-sname", name, "-setcookie", cookie])
            .args(["-eval", &target_eval(&ready)])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("start the node under test");
        let deadline = Instant::now() + Duration::from_secs(60);
        while !ready.exists() {
            assert!(
                Instant::now() < deadline,
                "{who}: the node under test never became ready"
            );
            std::thread::sleep(Duration::from_millis(50));
        }
        let caller = Command::new(otp.join("bin/erl"))
            .env("ERL_EPMD_PORT", epmd_port.to_string())
            .args([
                "-noshell",
                "-sname",
                &format!("{name}_caller"),
                "-setcookie",
                cookie,
            ])
            .args(["-eval", &caller_eval(&format!("{name}@{host}"))])
            .stdin(Stdio::null())
            .output()
            .expect("run the OTP caller");
        let _ = target.wait();
        let out = String::from_utf8_lossy(&caller.stdout).into_owned();
        results.push(
            out.lines()
                .find_map(|l| l.strip_prefix("CALLS="))
                .unwrap_or_else(|| panic!("{who}: the caller printed no CALLS= line: {out:?}"))
                .to_owned(),
        );
    }

    assert_eq!(
        results[0], "{{5,true},ok,pong,true,2,yes}",
        "OTP sanity: the probe measures what it claims"
    );
    assert_eq!(
        results[1], results[0],
        "calls into DREAM must answer as OTP's do"
    );
}
