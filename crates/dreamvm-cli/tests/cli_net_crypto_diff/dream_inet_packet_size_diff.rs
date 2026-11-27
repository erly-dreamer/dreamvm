//! Differential coverage for classic inet's framed TCP `packet_size` limit.
//!
//! OTP's inet driver passes `packet_size` to `packet_get_length`. A non-zero
//! value limits the packet body declared by length-bearing modes and the whole
//! line in line-oriented modes. An oversized packet closes the read side with
//! `emsgsize`: with the default `exit_on_close = true`, passive receives
//! subsequently return `enotconn`; with `exit_on_close = false`, later receives
//! time out while writes remain live. Active sockets deliver `tcp_error`
//! followed by `tcp_closed`.

#[allow(unused_imports)]
use crate::support;

use std::path::Path;
use std::process::Command;

use support::{TempFile, dream_bin, executable_tempfile, otp_root, tool_bin};

const PROBE: &str = r#"#!/usr/bin/env escript
%%! -noshell

main(_) ->
    passive(inet, {127,0,0,1}, []),
    passive_exit_on_close_false(),
    active_line(),
    option_change(),
    udp_rejects_option(),
    halt(0).

pair(Address, ListenOpts, ServerOpts, ClientOpts) ->
    {ok, L} = gen_tcp:listen(0, ListenOpts ++ [{reuseaddr,true}|ServerOpts]),
    {ok, Port} = inet:port(L),
    Parent = self(),
    spawn(fun() ->
        {ok, C} = gen_tcp:connect(Address, Port, ListenOpts ++ ClientOpts, 3000),
        Parent ! {client,C},
        receive stop -> gen_tcp:close(C) end
    end),
    {ok, S} = gen_tcp:accept(L, 3000),
    receive {client,C} -> ok end,
    {L,S,C}.

passive(Label, Address, FamilyOpts) ->
    {L,S,C} = pair(Address, FamilyOpts,
                   [binary,{active,false},{packet,2},{packet_size,3}],
                   [binary,{active,false},{packet,raw}]),
    ok = gen_tcp:send(C, <<0,4,"abcd">>),
    R1 = gen_tcp:recv(S, 0, 3000),
    R2 = gen_tcp:recv(S, 0, 100),
    W = gen_tcp:send(S, <<"x">>),
    io:format("~w=~w/~w/~w~n", [Label,R1,R2,W]),
    gen_tcp:close(S), gen_tcp:close(C), gen_tcp:close(L).

passive_exit_on_close_false() ->
    {L,S,C} = pair({127,0,0,1}, [],
                   [binary,{active,false},{packet,2},{packet_size,3},
                    {exit_on_close,false}],
                   [binary,{active,false},{packet,raw}]),
    ok = gen_tcp:send(C, <<0,4,"abcd">>),
    R1 = gen_tcp:recv(S, 0, 3000),
    R2 = gen_tcp:recv(S, 0, 100),
    R3 = gen_tcp:recv(S, 0, 100),
    W = gen_tcp:send(S, <<"x">>),
    io:format("exit_false=~w/~w/~w/~w~n", [R1,R2,R3,W]),
    gen_tcp:close(S), gen_tcp:close(C), gen_tcp:close(L).

active_line() ->
    {L,S,C} = pair({127,0,0,1}, [],
                   [binary,{active,true},{packet,line},{packet_size,3}],
                   [binary,{active,false},{packet,raw}]),
    ok = gen_tcp:send(C, <<"abcd\n">>),
    M1 = receive X1 -> X1 after 3000 -> timeout end,
    M2 = receive X2 -> X2 after 3000 -> timeout end,
    io:format("active=~w/~w~n", [scrub(M1,S),scrub(M2,S)]),
    gen_tcp:close(S), gen_tcp:close(C), gen_tcp:close(L).

option_change() ->
    {L,S,C} = pair({127,0,0,1}, [],
                   [binary,{active,false},{packet,2},{packet_size,8}],
                   [binary,{active,false},{packet,raw}]),
    ok = gen_tcp:send(C, <<0,4,"abcd">>),
    A = gen_tcp:recv(S, 0, 3000),
    ok = inet:setopts(S, [{packet_size,3}]),
    ok = gen_tcp:send(C, <<0,4,"efgh">>),
    B = gen_tcp:recv(S, 0, 3000),
    io:format("change=~w/~w~n", [A,B]),
    gen_tcp:close(S), gen_tcp:close(C), gen_tcp:close(L).

udp_rejects_option() ->
    Open = try gen_udp:open(0, [binary,{active,false},{packet_size,3}]) of
               Value -> Value
           catch
               error:badarg -> badarg;
               exit:badarg -> badarg
           end,
    {ok,S} = gen_udp:open(0, [binary,{active,false}]),
    {ok,P} = inet:port(S),
    {ok,C} = gen_udp:open(0, [binary,{active,false}]),
    Set = inet:setopts(S, [{packet_size,3}]),
    ok = gen_udp:send(C, {127,0,0,1}, P, <<"abcd">>),
    {ok,{_,_,Data}} = gen_udp:recv(S, 0, 3000),
    io:format("udp=~w/~w/~w~n", [Open,Set,byte_size(Data)]),
    gen_udp:close(C), gen_udp:close(S).

scrub({Tag,S,Reason}, S) -> {Tag,socket,Reason};
scrub({Tag,S}, S) -> {Tag,socket};
scrub(Value, _) -> Value.
"#;

fn run_both(otp_root: &Path, script: &Path) -> (String, String) {
    let otp = Command::new(tool_bin(otp_root, "escript"))
        .arg(script)
        .output()
        .expect("run OTP packet_size probe");
    let dream = Command::new(dream_bin())
        .arg("escript")
        .arg(script)
        .env("DREAMVM_OTP_ROOT", otp_root)
        .env("RUST_LOG", "off")
        .output()
        .expect("run DREAM packet_size probe");
    assert!(otp.status.success(), "OTP probe failed: {otp:?}");
    assert!(dream.status.success(), "DREAM probe failed: {dream:?}");
    (
        String::from_utf8_lossy(&otp.stdout).into_owned(),
        String::from_utf8_lossy(&dream.stdout).into_owned(),
    )
}

fn write_probe() -> TempFile {
    executable_tempfile("inet-packet-size", ".escript", PROBE)
}

#[test]
fn active_framing_error_fifo_matches_otp() {
    let Some(otp_root) = otp_root() else {
        return;
    };
    let script = write_probe();
    let (otp, dream) = run_both(&otp_root, &script);
    let active = |output: &str| {
        output
            .lines()
            .find(|line| line.starts_with("active="))
            .expect("packet-size probe must report the active terminal sequence")
            .to_owned()
    };
    let otp_active = active(&otp);
    let dream_active = active(&dream);
    assert_eq!(
        otp_active, "active={tcp_error,socket,emsgsize}/{tcp_closed,socket}",
        "pinned OTP active terminal sequence changed",
    );
    assert_eq!(
        dream_active, otp_active,
        "DREAM active socket terminals diverged from OTP",
    );
}

#[test]
fn framed_tcp_packet_size_matches_otp() {
    let Some(otp_root) = otp_root() else {
        return;
    };
    let script = write_probe();
    let (otp, dream) = run_both(&otp_root, &script);

    assert_eq!(
        otp.lines().collect::<Vec<_>>(),
        [
            "inet={error,emsgsize}/{error,enotconn}/{error,enotconn}",
            "exit_false={error,emsgsize}/{error,timeout}/{error,timeout}/ok",
            "active={tcp_error,socket,emsgsize}/{tcp_closed,socket}",
            "change={ok,<<97,98,99,100>>}/{error,emsgsize}",
            "udp=badarg/ok/4",
        ],
        "pinned OTP packet_size baseline changed"
    );
    assert_eq!(dream, otp, "DREAM packet_size behavior diverged from OTP");
}
