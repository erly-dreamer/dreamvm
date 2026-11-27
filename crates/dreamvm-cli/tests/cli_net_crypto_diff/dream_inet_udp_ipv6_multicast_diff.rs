//! Differential coverage for classic IPv6 UDP multicast membership and
//! outbound-interface selection.

#[allow(unused_imports)]
use crate::support;

use std::path::Path;
use std::process::Command;

use support::{TempFile, dream_bin, executable_tempfile, otp_root, tool_bin};

const PROBE: &str = r#"#!/usr/bin/env escript
%%! -noshell

main(_) ->
    {ok, Index} = net:if_name2index("lo"),
    Group = {16#ff02,0,0,0,0,0,0,16#114},
    {ok, Socket} = gen_udp:open(0, [inet6, {active, false}]),
    RawBefore = inet:getopts(Socket, [{raw, 41, 17, 4}]),
    Join = inet:setopts(Socket, [{add_membership, {Group, Index}}]),
    SetInterface = inet:setopts(Socket, [{multicast_if, Index}]),
    RawAfter = inet:getopts(Socket, [{raw, 41, 17, 4}]),
    Leave = inet:setopts(Socket, [{drop_membership, {Group, Index}}]),
    BadMembership = inet:setopts(Socket, [{add_membership, {Group, any}}]),
    BadInterface = inet:setopts(
        Socket, [{multicast_if, {0,0,0,0,0,0,0,1}}]),
    BadV4Shape = inet:setopts(
        Socket, [{add_membership, {{239,1,2,3}, {0,0,0,0}}}]),
    {ok, V4} = gen_udp:open(0, [inet, {active, false}]),
    WrongFamily = inet:setopts(V4, [{add_membership, {Group, Index}}]),
    io:format("result=~0p~n", [
        {RawBefore, Join, SetInterface, RawAfter, Leave,
         BadMembership, BadInterface, BadV4Shape, WrongFamily}
    ]),
    gen_udp:close(V4),
    gen_udp:close(Socket),
    halt(0).
"#;

fn write_probe() -> TempFile {
    executable_tempfile("inet-udp-ipv6-multicast", ".escript", PROBE)
}

fn run(command: &Path, prefix: &[&str], script: &Path, otp_root: &Path) -> Vec<String> {
    let output = Command::new(command)
        .args(prefix)
        .arg(script)
        .env("DREAMVM_OTP_ROOT", otp_root)
        .env("RUST_LOG", "off")
        .output()
        .expect("run IPv6 UDP multicast probe");
    assert!(
        output.status.success(),
        "IPv6 UDP multicast probe failed: status={:?}\nstdout={}\nstderr={}",
        output.status,
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout)
        .lines()
        .filter(|line| line.starts_with("result="))
        .map(str::to_owned)
        .collect()
}

#[test]
#[cfg(all(
    any(target_os = "linux", target_os = "android"),
    target_endian = "little"
))]
fn classic_ipv6_udp_multicast_matches_otp() {
    let Some(otp_root) = otp_root() else {
        return;
    };
    let probe = write_probe();
    let otp = run(&tool_bin(&otp_root, "escript"), &[], &probe, &otp_root);
    let expected = [
        "result={{ok,[{raw,41,17,<<0,0,0,0>>}]},ok,ok,{ok,[{raw,41,17,<<0,0,0,0>>}]},ok,{error,einval},{error,einval},{error,einval},{error,einval}}",
    ];
    assert_eq!(otp, expected, "pinned OTP IPv6 multicast baseline changed");

    let dream = run(&dream_bin(), &["escript"], &probe, &otp_root);
    assert_eq!(
        dream, otp,
        "DREAM IPv6 UDP multicast behavior diverged from OTP"
    );
}
