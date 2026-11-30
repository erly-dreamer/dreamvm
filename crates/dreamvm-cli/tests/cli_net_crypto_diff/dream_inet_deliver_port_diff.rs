//! Differential coverage for classic inet's `{deliver, port}` data shape.
//!
//! OTP routes active data through the ordinary port protocol when this option
//! is selected. TCP data becomes `{Socket, {data, Payload}}`; close and passive
//! notifications keep their normal inet tags. A passive receive pending when
//! the data arrives stays pending, and its timeout no longer fires. UDP exposes the inet driver's
//! raw address prefix before the datagram payload, shaped by `mode` and
//! `header`. The option is live and can switch back to term delivery.

#[allow(unused_imports)]
use crate::support;

use std::path::Path;
use std::process::Command;
use std::time::Duration;

use support::{TempFile, dream_bin, executable_tempfile, otp_root, tool_bin};

const PROBE: &str = r#"#!/usr/bin/env escript
%%! -noshell

main(_) ->
    open_time(),
    tcp(),
    passive(),
    udp(),
    halt(0).

tcp() ->
    {ok,L} = gen_tcp:listen(0, [list,{active,false},{reuseaddr,true}]),
    {ok,P} = inet:port(L),
    Parent = self(),
    Client = spawn(fun() ->
        {ok,C} = gen_tcp:connect({127,0,0,1}, P,
                                 [binary,{active,false}], 3000),
        Parent ! {client,self(),C},
        client_loop(C, Parent)
    end),
    {ok,S} = gen_tcp:accept(L, 3000),
    receive {client,Client,C} -> ok end,
    {ok,[{deliver,Default}]} = inet:getopts(S, [deliver]),

    ok = inet:setopts(S, [{deliver,port},{active,once}]),
    Client ! {send,<<"abc">>},
    await_sent(),
    Port = receive M1 -> tcp_data(M1,S) after 3000 -> timeout end,

    ok = inet:setopts(S, [{deliver,term},{active,once}]),
    Client ! {send,<<"def">>},
    await_sent(),
    Term = receive M2 -> tcp_data(M2,S) after 3000 -> timeout end,

    ok = inet:setopts(S, [{packet,2},{deliver,port},{active,1}]),
    Client ! {send,<<0,3,"ghi">>},
    await_sent(),
    Framed = receive M3 -> tcp_data(M3,S) after 3000 -> timeout end,
    Passive = receive {tcp_passive,S} -> tcp_passive after 3000 -> timeout end,

    ok = inet:setopts(S, [{packet,http},{deliver,port},{active,once}]),
    Client ! {send,<<"GET / HTTP/1.1\r\n">>},
    await_sent(),
    Http = receive M4 -> tcp_data(M4,S) after 3000 -> timeout end,

    ok = inet:setopts(S, [{packet,raw},{active,true}]),
    Client ! close,
    Closed = receive {tcp_closed,S} -> tcp_closed after 3000 -> timeout end,
    io:format("tcp=~w/~w/~w/~w/~w/~w/~w~n",
              [Default,Port,Term,Framed,Passive,Http,Closed]),
    gen_tcp:close(S), gen_tcp:close(C), gen_tcp:close(L).

client_loop(C, Parent) ->
    receive
        {send,Data} -> Parent ! {sent,gen_tcp:send(C,Data)}, client_loop(C,Parent);
        close -> gen_tcp:close(C)
    end.

await_sent() -> receive {sent,ok} -> ok after 3000 -> exit(send_timeout) end.

tcp_data({S,{data,"GET / HTTP/1.1\r\n"}}, S) -> port_http;
tcp_data({S,{data,Data}}, S) -> {port_data,Data};
tcp_data({tcp,S,Data}, S) -> {tcp,Data};
tcp_data(Other, _) -> Other.

%% A passive receive armed before the data arrives: the data goes to the
%% owner as port data, the receive stays pending, and its timer stops, so
%% nothing answers it after the original deadline. Closing the socket ends it.
passive() ->
    {ok,L} = gen_tcp:listen(0, [binary,{active,false},{reuseaddr,true}]),
    {ok,P} = inet:port(L),
    {ok,C} = gen_tcp:connect({127,0,0,1}, P, [binary,{active,false}], 3000),
    {ok,S} = gen_tcp:accept(L, 3000),
    ok = inet:setopts(S, [{deliver,port}]),
    {ok,Ref} = prim_inet:async_recv(S, 0, 2000),
    ok = gen_tcp:send(C, <<"x">>),
    Data = receive {S,{data,D}} -> {port_data,D} after 3000 -> timeout end,
    Late = receive {inet_async,S,Ref,R} -> R after 2500 -> none end,
    gen_tcp:close(S),
    Closed = receive {inet_async,S,Ref,R2} -> R2 after 3000 -> none end,
    io:format("passive=~w/~w/~w~n", [Data,Late,Closed]),
    gen_tcp:close(C), gen_tcp:close(L).

udp() ->
    {ok,U} = gen_udp:open(0, [list,{active,false}]),
    {ok,P} = inet:port(U),
    {ok,C} = gen_udp:open(0, [binary,{active,false}]),
    {ok,CP} = inet:port(C),

    ok = inet:setopts(U, [{deliver,port},{active,once}]),
    ok = gen_udp:send(C, {127,0,0,1}, P, <<"abc">>),
    List = receive M1 -> udp_port(M1,U,CP,"abc") after 3000 -> timeout end,

    ok = inet:setopts(U, [binary,{header,0},{active,once}]),
    ok = gen_udp:send(C, {127,0,0,1}, P, <<"def">>),
    Binary = receive M2 -> udp_port(M2,U,CP,<<"def">>) after 3000 -> timeout end,

    ok = inet:setopts(U, [{header,2},{active,once}]),
    ok = gen_udp:send(C, {127,0,0,1}, P, <<"ghi">>),
    Header = receive M3 -> udp_header(M3,U,CP) after 3000 -> timeout end,

    ok = inet:setopts(U, [{deliver,term},{header,0},{active,once}]),
    ok = gen_udp:send(C, {127,0,0,1}, P, <<"jkl">>),
    Term = receive
        {udp,U,{127,0,0,1},CP,<<"jkl">>} -> udp
    after 3000 -> timeout
    end,
    io:format("udp=~w/~w/~w/~w~n", [List,Binary,Header,Term]),
    gen_udp:close(C), gen_udp:close(U).

udp_port({U,{data,[1,Hi,Lo,127,0,0,1|Data]}}, U, Port, Data) ->
    {port_data,list,(Hi bsl 8) bor Lo =:= Port};
udp_port({U,{data,<<1,Hi,Lo,127,0,0,1,Data/binary>>}}, U, Port, Data) ->
    {port_data,binary,(Hi bsl 8) bor Lo =:= Port};
udp_port(Other, _, _, _) -> Other.

udp_header({U,{data,[1,Hi|<<Lo,127,0,0,1,"ghi">>]}}, U, Port) ->
    {port_data,header,(Hi bsl 8) bor Lo =:= Port};
udp_header(Other, _, _) -> Other.

open_time() ->
    {ok,L} = gen_tcp:listen(0, [{active,false},{reuseaddr,true}]),
    {ok,P} = inet:port(L),
    Parent = self(),
    spawn(fun() ->
        {ok,A} = gen_tcp:accept(L,3000),
        Parent ! {accepted,gen_tcp:send(A,<<"open">>)},
        receive stop -> gen_tcp:close(A) end
    end),
    {ok,S} = gen_tcp:connect({127,0,0,1},P,
                             [list,{deliver,port},{active,once}],3000),
    receive {accepted,ok} -> ok end,
    Tcp = receive {S,{data,"open"}} -> tcp after 3000 -> timeout end,
    gen_tcp:close(S), gen_tcp:close(L),

    {ok,U} = gen_udp:open(0,[binary,{deliver,port},{active,once}]),
    {ok,UP} = inet:port(U),
    {ok,C} = gen_udp:open(0,[binary,{active,false}]),
    {ok,CP} = inet:port(C),
    ok = gen_udp:send(C,{127,0,0,1},UP,<<"open">>),
    Udp = receive M -> udp_port(M,U,CP,<<"open">>) after 3000 -> timeout end,
    io:format("open=~w/~w~n",[Tcp,Udp]),
    gen_udp:close(C), gen_udp:close(U).
"#;

fn run_both(otp_root: &Path, script: &Path) -> (String, String) {
    let otp = support::output_bounded(
        Command::new(tool_bin(otp_root, "escript")).arg(script),
        Duration::from_secs(30),
    );
    let dream = support::output_bounded(
        Command::new(dream_bin())
            .arg("escript")
            .arg(script)
            .env("DREAMVM_OTP_ROOT", otp_root)
            .env("RUST_LOG", "off"),
        Duration::from_secs(60),
    );
    assert!(otp.status.success(), "OTP probe failed: {otp:?}");
    assert!(dream.status.success(), "DREAM probe failed: {dream:?}");
    (
        String::from_utf8_lossy(&otp.stdout).into_owned(),
        String::from_utf8_lossy(&dream.stdout).into_owned(),
    )
}

fn write_probe() -> TempFile {
    executable_tempfile("inet-deliver-port", ".escript", PROBE)
}

#[test]
fn classic_inet_deliver_port_matches_otp() {
    let Some(otp_root) = otp_root() else {
        return;
    };
    let script = write_probe();
    let (otp, dream) = run_both(&otp_root, &script);

    assert_eq!(
        otp.lines().collect::<Vec<_>>(),
        [
            "open=tcp/{port_data,binary,true}",
            "tcp=term/{port_data,[97,98,99]}/{tcp,[100,101,102]}/{port_data,[103,104,105]}/tcp_passive/port_http/tcp_closed",
            "passive={port_data,[120]}/none/{error,closed}",
            "udp={port_data,list,true}/{port_data,binary,true}/{port_data,header,true}/udp",
        ],
        "pinned OTP deliver-port baseline changed"
    );
    assert_eq!(dream, otp, "DREAM deliver-port behavior diverged from OTP");
}
