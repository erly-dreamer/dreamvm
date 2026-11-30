//! Differential sweep for direct prim_inet:open/3,4 linked-driver legacy interface/service queries
//! and simple ctl_cmd opcodes vs the pinned OTP.

#[allow(unused_imports)]
use crate::support;

use std::path::Path;
use std::process::Command;
use std::time::Duration;
use support::{TempFile, assert_result_lines_match, tempfile};

fn write_escript(tag: &str, body: &str) -> TempFile {
    tempfile(&format!("prim-inet-open-{tag}"), ".escript", body)
}

fn probe_lines(stdout: &str) -> Vec<String> {
    stdout
        .lines()
        .filter(|line| line.contains('='))
        .map(str::to_string)
        .collect()
}

fn run_otp(otp_root: &Path, script: &Path) -> support::Run {
    let mut cmd = Command::new(support::tool_bin(otp_root, "escript"));
    cmd.arg(script);
    support::run_bounded(cmd, Duration::from_secs(30))
}

fn run_dream(otp_root: &Path, script: &Path) -> support::Run {
    let mut cmd = Command::new(support::dream_bin());
    cmd.arg("escript")
        .arg(script)
        .env("DREAMVM_OTP_ROOT", otp_root)
        .env("RUST_LOG", "off");
    support::run_bounded(cmd, Duration::from_secs(30))
}

const BATTERY: &str = r#"#!/usr/bin/env escript
%%! -noshell

main(_) ->
    Pr = fun(Tag, V) -> io:format("~s=~0tp~n", [Tag, V]) end,

    %% 1. Unopened TCP driver port
    P1 = open_port({spawn_driver, "tcp_inet"}, [binary]),
    Pr("u_peername", prim_inet:peername(P1)),
    Pr("u_sockname", prim_inet:sockname(P1)),
    Pr("u_socknames", prim_inet:socknames(P1)),
    Pr("u_peernames", prim_inet:peernames(P1)),
    Pr("u_getstat", prim_inet:getstat(P1, [recv_cnt])),
    {ok, Hostname} = prim_inet:gethostname(P1),
    Pr("u_hostname_valid", is_list(Hostname) andalso Hostname =/= []),
    Pr("u_servbyname", prim_inet:getservbyname(P1, "http", "tcp")),
    Pr("u_servbyport", prim_inet:getservbyport(P1, 80, "tcp")),
    Pr("u_getiflist", prim_inet:getiflist(P1)),
    Pr("u_getifaddrs", prim_inet:getifaddrs(P1)),
    Pr("u_ifget", prim_inet:ifget(P1, "lo", [flags])),
    Pr("u_ifset", prim_inet:ifset(P1, "lo", [{flags, [up]}])),
    Pr("u_unrecv", prim_inet:unrecv(P1, <<"test">>)),
    Pr("u_tcp_getstatus", prim_inet:getstatus(P1)),
    catch erlang:port_close(P1),

    %% 2. Unopened UDP driver port
    P2 = open_port({spawn_driver, "udp_inet"}, [binary]),
    Pr("u_udp_unrecv", prim_inet:unrecv(P2, <<"test">>)),
    Pr("u_udp_getstatus", prim_inet:getstatus(P2)),
    catch erlang:port_close(P2),

    %% 3. Open unpromoted driver ports via prim_inet:open/3
    {ok, T1} = prim_inet:open(tcp, inet, stream),
    Pr("open_tcp_getstatus", prim_inet:getstatus(T1)),
    catch erlang:port_close(T1),
    {ok, T2} = prim_inet:open(udp, inet, dgram),
    Pr("open_udp_getstatus", prim_inet:getstatus(T2)),
    catch erlang:port_close(T2),

    %% 4. Live TCP listener and connected client
    {ok, L} = gen_tcp:listen(0, [{ip, {127,0,0,1}}]),
    {ok, LPort} = inet:port(L),
    Pr("l_getstat", prim_inet:getstat(L, [recv_cnt])),
    Pr("l_getstatus", prim_inet:getstatus(L)),
    {ok, [{{127,0,0,1}, LPort2}]} = prim_inet:socknames(L),
    Pr("l_socknames_matches", LPort2 =:= LPort),
    Pr("l_peernames", prim_inet:peernames(L)),
    {ok, LHst} = prim_inet:gethostname(L),
    Pr("l_hostname_valid", is_list(LHst) andalso LHst =/= []),
    Pr("l_servbyname", prim_inet:getservbyname(L, "http", "tcp")),
    {ok, IfList} = prim_inet:getiflist(L),
    Pr("l_iflist_has_lo", lists:member("lo", IfList)),
    {ok, [{flags, LoFlags}]} = prim_inet:ifget(L, "lo", [flags]),
    Pr("l_ifget_lo_loopback", lists:member(loopback, LoFlags)),

    {ok, C} = gen_tcp:connect({127,0,0,1}, LPort, []),
    {ok, S} = gen_tcp:accept(L),
    Pr("c_getstatus", prim_inet:getstatus(C)),
    Pr("s_getstatus", prim_inet:getstatus(S)),
    Pr("c_peernames_matches", prim_inet:peernames(C) =:= {ok, [{{127,0,0,1}, LPort}]}),
    {ok, [{{127,0,0,1}, CPort}]} = prim_inet:socknames(C),
    Pr("c_socknames_valid", is_integer(CPort) andalso CPort > 0),
    Pr("c_setsockname", prim_inet:setsockname(C, {{10,0,0,1}, 1234})),
    {ok, [{{127,0,0,1}, CPort2}]} = prim_inet:socknames(C),
    Pr("c_socknames_override_matches_original", CPort2 =:= CPort),
    Pr("c_sockname_override", prim_inet:sockname(C)),
    Pr("c_setpeername", prim_inet:setpeername(C, {{10,0,0,2}, 5678})),
    {ok, [{{127,0,0,1}, LPort3}]} = prim_inet:peernames(C),
    Pr("c_peernames_override_matches_listen", LPort3 =:= LPort),
    Pr("c_peername_override", prim_inet:peername(C)),
    Pr("c_unrecv", prim_inet:unrecv(C, <<"prefix_">>)),

    gen_tcp:close(C),
    gen_tcp:close(S),
    gen_tcp:close(L),

    %% 5. Live UDP sockets (unconnected and connected)
    {ok, U1} = gen_udp:open(0, [binary, {active, false}]),
    {ok, U1Port} = inet:port(U1),
    Pr("u_open_getstatus", prim_inet:getstatus(U1)),
    {ok, U2} = gen_udp:open(0, [binary, {active, false}]),
    ok = gen_udp:connect(U1, {127,0,0,1}, U1Port),
    Pr("u_conn_getstatus", prim_inet:getstatus(U1)),
    gen_udp:close(U1),
    gen_udp:close(U2),
    halt(0).
"#;

#[test]
fn prim_inet_open_ctl_cmd_matches_otp() {
    let Some(otp_root) = support::otp_root() else {
        eprintln!("skip: prim_inet_open_ctl_cmd_matches_otp requires the mise.toml-pinned OTP");
        return;
    };

    let script = write_escript("battery", BATTERY);

    let otp_run = run_otp(&otp_root, &script);
    assert!(
        !otp_run.timed_out,
        "OTP escript timed out; stderr:\n{}",
        otp_run.stderr
    );
    assert_eq!(
        otp_run.code(),
        0,
        "OTP escript failed; stderr:\n{}\nstdout:\n{}",
        otp_run.stderr,
        otp_run.stdout
    );
    let otp_lines = probe_lines(&otp_run.stdout);
    assert!(
        !otp_lines.is_empty(),
        "OTP produced no probe lines; raw stdout:\n{}",
        otp_run.stdout
    );

    let dream_run = run_dream(&otp_root, &script);
    assert!(
        !dream_run.timed_out,
        "dreamvm escript timed out; stderr:\n{}\nstdout:\n{}",
        dream_run.stderr, dream_run.stdout
    );
    assert_eq!(
        dream_run.code(),
        0,
        "dreamvm escript failed; stderr:\n{}\nstdout:\n{}",
        dream_run.stderr,
        dream_run.stdout
    );
    let dream_lines = probe_lines(&dream_run.stdout);

    assert_result_lines_match(
        &dream_lines,
        &otp_lines,
        &dream_run.stderr,
        "prim_inet linked-driver ctl_cmd legacy interface queries",
    );
}
