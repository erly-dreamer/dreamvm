//! Real OTP wrappers exercise native metadata and linked inet descriptors.

mod support;

use std::process::{Command, Output};
use support::{executable_tempfile, otp_root};

const OPEN_PROBE: &str = r#"#!/usr/bin/env escript
%%! -noshell
main(_) ->
    lists:foreach(fun({Protocol,Type}) ->
        {ok,S} = prim_inet:open(Protocol,inet,Type),
        Owner = erlang:port_info(S,connected),
        {ok,P} = prim_inet:bind(S,{127,0,0,1},0),
        Name = prim_inet:sockname(S),
        io:format("OPEN_~p=~0p~n", [Protocol,{is_port(S),
            Owner =:= {connected,self()},P > 0,Name =:= {ok,{{127,0,0,1},P}},
            prim_inet:close(S),erlang:port_info(S) =:= undefined}]),
        {ok,S4} = prim_inet:open(Protocol,inet,Type,[{active,false},{mode,binary}]),
        io:format("OPTS_~p=~0p~n", [Protocol,
            prim_inet:getopts(S4,[active,mode])]),
        prim_inet:close(S4)
    end,[{tcp,stream},{udp,dgram}]),
    io:format("BAD_OPTS=~0p~n",[prim_inet:open(tcp,inet,stream,[{active,invalid}])]).
"#;

const CONNECT_PROBE: &str = r#"#!/usr/bin/env escript
%%! -noshell
main(_) ->
    {ok,L} = gen_tcp:listen(0,[binary,{active,false}]),
    {ok,P} = inet:port(L),
    {ok,S} = prim_inet:open(tcp,inet,stream,[{mode,binary}]),
    Result = try prim_inet:connect(S,{127,0,0,1},P,3000)
             catch C:R -> {C,R} end,
    io:format("CONNECT=~0p~n",[Result]),
    case Result of
        ok -> {ok,A} = gen_tcp:accept(L,3000),
              ok = gen_tcp:send(A,<<"linked">>),
              io:format("RECV=~0p~n",[prim_inet:recv(S,0,3000)]),
              gen_tcp:close(A);
        _ -> ok
    end,
    prim_inet:close(S),gen_tcp:close(L).
"#;

const DATAGRAM_PROBE: &str = r#"#!/usr/bin/env escript
%%! -noshell
main(_) ->
    {ok,U} = gen_udp:open(0,[binary,{active,false}]),
    {ok,P} = inet:port(U),
    {ok,S} = prim_inet:open(udp,inet,dgram,[{mode,binary}]),
    {ok,SP} = prim_inet:bind(S,{127,0,0,1},0),
    Result = try prim_inet:sendto(S,{{127,0,0,1},P},[],<<"linked-udp">>)
             catch C:R -> {C,R} end,
    io:format("SENDTO=~0p~n",[Result]),
    case Result of
        ok -> {ok,{_,SP,<<"linked-udp">>}} = gen_udp:recv(U,0,3000),
              ok = gen_udp:send(U,{127,0,0,1},SP,<<"udp-reply">>),
              io:format("RECVFROM=~0p~n",[case prim_inet:recvfrom(S,0,3000) of
                  {ok,{{127,0,0,1},P,<<"udp-reply">>}} -> exact;
                  Other -> Other end]);
        _ -> ok
    end,
    prim_inet:close(S),gen_udp:close(U).
"#;

fn run_probe(source: &str, dream: bool) -> Output {
    let otp = otp_root().expect("pinned OTP is required for linked inet controls");
    let script = executable_tempfile("classic-driver", ".escript", source);
    let mut command = Command::new("timeout");
    command.arg("30s");
    if dream {
        command.arg(env!("CARGO_BIN_EXE_dreamvm")).arg("escript");
    } else {
        command.arg(otp.join("bin/escript"));
    }
    command
        .arg(&*script)
        .env("DREAM_OTP_ROOT", otp)
        .env("DREAM_LOG", "off")
        .env("RUST_LOG", "off");
    command.output().expect("run original linked inet probe")
}

fn verdict(output: &Output) -> String {
    assert!(
        output.status.success(),
        "status: {}\nstdout: {}\nstderr: {}",
        output.status,
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout)
        .lines()
        .filter(|line| line.contains('='))
        .collect::<Vec<_>>()
        .join("\n")
}

#[test]
fn linked_prim_inet_open_preserves_descriptor_options_and_close() {
    let stock = verdict(&run_probe(OPEN_PROBE, false));
    assert_eq!(
        stock,
        concat!(
            "OPEN_tcp={true,true,true,true,ok,true}\n",
            "OPTS_tcp={ok,[{active,false},{mode,binary}]}\n",
            "OPEN_udp={true,true,true,true,ok,true}\n",
            "OPTS_udp={ok,[{active,false},{mode,binary}]}\n",
            "BAD_OPTS={error,einval}"
        )
    );
    assert_eq!(verdict(&run_probe(OPEN_PROBE, true)), stock);
}

#[test]
fn linked_prim_inet_connect_and_receive_use_original_descriptor() {
    let stock = verdict(&run_probe(CONNECT_PROBE, false));
    assert_eq!(stock, "CONNECT=ok\nRECV={ok,<<\"linked\">>}");
    assert_eq!(verdict(&run_probe(CONNECT_PROBE, true)), stock);
}

#[test]
fn linked_prim_inet_datagram_commands_use_original_descriptor() {
    let stock = verdict(&run_probe(DATAGRAM_PROBE, false));
    assert_eq!(stock, "SENDTO=ok\nRECVFROM=exact");
    assert_eq!(verdict(&run_probe(DATAGRAM_PROBE, true)), stock);
}
