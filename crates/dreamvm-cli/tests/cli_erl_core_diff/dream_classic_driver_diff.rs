//! Real OTP wrappers exercise native metadata and linked inet descriptors.

#[allow(unused_imports)]
use crate::support;

use std::process::{Command, Output};
use std::time::Duration;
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
        ok = prim_inet:close(S4)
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

const LISTEN_PROBE: &str = r#"#!/usr/bin/env escript
%%! -noshell
main(_) ->
    {ok,L} = prim_inet:open(tcp,inet,stream,[{mode,binary},{active,false}]),
    {ok,LFd} = prim_inet:getfd(L), true = is_integer(LFd),
    {ok,P} = prim_inet:bind(L,{127,0,0,1},0),
    ok = prim_inet:listen(L,5),
    Parent = self(),
    Client = spawn(fun() ->
        {ok,C} = gen_tcp:connect({127,0,0,1},P,[binary,{active,false}],3000),
        ok = gen_tcp:send(C,<<"listener">>),
        Parent ! {client,self()}, receive close -> gen_tcp:close(C) end
    end),
    Result = prim_inet:accept(L,3000),
    case Result of
        {ok,A} ->
            {ok,AFd} = prim_inet:getfd(A), true = is_integer(AFd), true = (AFd =/= LFd),
            io:format("LISTEN=~0p~n",[{is_port(A),prim_inet:recv(A,0,3000),
                erlang:port_info(L,connected) =:= {connected,self()},prim_inet:getfd(L) =:= {ok,LFd}}]),
            prim_inet:close(A);
        Error -> io:format("LISTEN=~0p~n",[Error])
    end,
    receive {client,Client} -> ok after 3000 -> error(no_client) end,
    ClientRef = monitor(process,Client), Client ! close,
    receive {'DOWN',ClientRef,process,Client,normal} -> ok
    after 3000 -> error(no_client_exit) end,
    prim_inet:close(L).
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

const NUMERIC_ACTIVE_PROBE: &str = r#"#!/usr/bin/env escript
%%! -noshell
main(_) ->
    lists:foreach(fun({Protocol,Type,Tag}) ->
        {ok,S} = prim_inet:open(Protocol,inet,Type,[{mode,binary},{active,2}]),
        Initial = prim_inet:getopts(S,[active,mode]),
        ok = prim_inet:setopts(S,[{active,-1}]),
        Reduced = prim_inet:getopts(S,[active]),
        ok = prim_inet:setopts(S,[{active,-2}]),
        Notice = receive {Tag,S} -> exact after 3000 -> missing end,
        Passive = prim_inet:getopts(S,[active]),
        ok = prim_inet:setopts(S,[{active,32767}]),
        Overflow = prim_inet:setopts(S,[{active,1}]),
        Preserved = prim_inet:getopts(S,[active]),
        io:format("NUMERIC_~p=~0p~n",[Protocol,{Initial,Reduced,Notice,Passive,Overflow,Preserved}]),
        prim_inet:close(S)
    end,[{tcp,stream,tcp_passive},{udp,dgram,udp_passive}]),
    {ok,L} = gen_tcp:listen(0,[binary,{active,false},{packet,2}]),
    {ok,P} = inet:port(L),
    {ok,C} = prim_inet:open(tcp,inet,stream,[{mode,binary},{packet,2},{active,2}]),
    ok = prim_inet:connect(C,{127,0,0,1},P,3000),
    {ok,A} = gen_tcp:accept(L,3000),
    ok = gen_tcp:send(A,<<"one">>), ok = gen_tcp:send(A,<<"two">>),
    One = receive {tcp,C,<<"one">>} -> exact after 3000 -> missing end,
    Two = receive {tcp,C,<<"two">>} -> exact after 3000 -> missing end,
    End = receive {tcp_passive,C} -> exact after 3000 -> missing end,
    io:format("ACTIVE_CONNECT=~0p~n",[{One,Two,End,prim_inet:getopts(C,[active])}]),
    prim_inet:close(C), gen_tcp:close(A), gen_tcp:close(L).
"#;

const RAW_RECEIVE_LIFECYCLE_PROBE: &str = r#"#!/usr/bin/env escript
%%! -noshell
main(_) ->
    {ok,L} = gen_tcp:listen(0,[binary,{active,false}]),
    {ok,P} = inet:port(L),
    {ok,S} = prim_inet:open(tcp,inet,stream,[{mode,binary},{active,false}]),
    ok = prim_inet:connect(S,{127,0,0,1},P,3000),
    {ok,A} = gen_tcp:accept(L,3000),
    exercise(tcp,S,fun(T) -> prim_inet:recv(S,0,T) end,fun(B) -> gen_tcp:send(A,B) end),
    gen_tcp:close(A), gen_tcp:close(L),
    {ok,U} = prim_inet:open(udp,inet,dgram,[{mode,binary},{active,false}]),
    {ok,UP} = prim_inet:bind(U,{127,0,0,1},0),
    {ok,Peer} = gen_udp:open(0,[binary,{active,false}]),
    exercise(udp,U,fun(T) -> case prim_inet:recvfrom(U,0,T) of
        {ok,{_,_,B}} -> {ok,B}; Other -> Other end end,
        fun(B) -> gen_udp:send(Peer,{127,0,0,1},UP,B) end),
    gen_udp:close(Peer).
%% The raw driver's token proves admission before the parent competes.
%% A waiting process can still be parked in port_control's Home handoff.
accepted(tcp,S,Parent) ->
    {ok,Token} = prim_inet:async_recv(S,0,-1),
    Parent ! {admitted,self()}, await_result(tcp,S,Token);
accepted(udp,S,Parent) ->
    [1,R1,R0] = erlang:port_control(S,16#03f1a33c,<<16#ffffffff:32,0:32>>),
    Token = R1*256+R0,
    Parent ! {admitted,self()}, await_result(udp,S,Token).
await_result(Tag,S,Token) ->
    receive
        {inet_async,S,Token,{ok,[_Family,_P1,_P0,_A,_B,_C,_D|Bytes]}}
          when Tag =:= udp -> {ok,Bytes};
        {inet_async,S,Token,Result} -> Result;
        {'EXIT',S,_} -> {error,closed}
    end.
admitted(P) -> receive {admitted,P} -> ok after 3000 -> error(no_admission) end.
exercise(Tag,S,Recv,Send) ->
    Parent = self(),
    First = spawn(fun() -> Parent ! {first,accepted(Tag,S,Parent)} end),
    admitted(First), Busy = Recv(100),
    ok = Send(<<"first">>),
    Original = receive {first,V} -> V after 3000 -> missing end,
    Timeout = Recv(0), ok = Send(<<"next">>), Reuse = Recv(3000),
    io:format("RAW_~p_SLOT=~0p~n",[Tag,{Busy,Original,Timeout,Reuse}]),
    Dead = spawn(fun() -> accepted(Tag,S,Parent) end), admitted(Dead),
    Ref = monitor(process,Dead), exit(Dead,kill),
    receive {'DOWN',Ref,process,Dead,killed} -> ok after 3000 -> error(no_down) end,
    OrphanBusy = Recv(100), ok = Send(<<"orphan">>), timer:sleep(100),
    Discarded = Recv(100),
    io:format("RAW_~p_ORPHAN=~0p~n",[Tag,{OrphanBusy,Discarded}]),
    Owner = spawn(fun() -> receive {attach,Socket} ->
        ok = prim_inet:attach(Socket), Parent ! {owned,self()}, receive stop -> ok end
    end end),
    OwnerRef = monitor(process,Owner), ok = prim_inet:detach(S), Owner ! {attach,S},
    receive {owned,Owner} -> ok after 3000 -> error(no_transfer) end,
    Last = spawn(fun() -> Parent ! {last,accepted(Tag,S,Parent)} end), admitted(Last),
    exit(Owner,kill),
    receive {'DOWN',OwnerRef,process,Owner,killed} -> ok after 3000 -> error(no_owner_down) end,
    Closed = receive {last,V2} -> V2 after 3000 -> missing end,
    io:format("RAW_~p_OWNER_CLOSE=~0p~n",[Tag,Closed]).
"#;

const TYPE_PROBE: &str = r#"#!/usr/bin/env escript
%%! -noshell
main(_) ->
 {ok,L} = gen_tcp:listen(0,[binary,{active,false}]), {ok,P} = inet:port(L),
 {ok,S} = prim_inet:open(tcp,inet,stream,[{mode,binary},{active,false}]),
 {ok,Fd} = prim_inet:getfd(S), true = is_integer(Fd), ok = prim_inet:connect(S,{127,0,0,1},P,3000),
 {ok,A} = gen_tcp:accept(L,3000),
 io:format("CONNECTED=~0p~n",[{prim_inet:gettype(S),prim_inet:getfd(S) =:= {ok,Fd}}]),
 prim_inet:close(S),gen_tcp:close(A),gen_tcp:close(L),
 {ok,U} = prim_inet:open(udp,inet,dgram,[{mode,binary},{active,false}]),
 {ok,UFd} = prim_inet:getfd(U), true = is_integer(UFd), {ok,_} = prim_inet:bind(U,{127,0,0,1},0),
 io:format("DATAGRAM=~0p~n",[{prim_inet:gettype(U),prim_inet:getfd(U) =:= {ok,UFd}}]),
 prim_inet:close(U).
"#;

const KERNEL_OPTIONS_PROBE: &str = r#"#!/usr/bin/env escript
%%! -noshell
main(_) ->
 {ok,S}=prim_inet:open(tcp,inet,stream,[{reuseaddr,true},{nodelay,true}]),
 io:format("OPEN=~0p~n",[prim_inet:getopts(S,[reuseaddr,nodelay])]),
 ok=prim_inet:setopts(S,[{reuseaddr,true},{nodelay,true}]),
 io:format("SET=~0p~n",[prim_inet:getopts(S,[reuseaddr,nodelay])]),
 R=erlang:port_control(S,16#03f1a307,<<10,0:32,16,1:32>>),
 io:format("PREFIX=~0p~n",[{R,prim_inet:getopts(S,[reuseaddr,nodelay])}]),
 prim_inet:close(S).
"#;

const DATAGRAM_CONNECT_PROBE: &str = r#"#!/usr/bin/env escript
%%! -noshell
main(_) ->
    {ok,Peer} = gen_udp:open(0,[binary,{active,false}]),
    {ok,P} = inet:port(Peer),
    {ok,S} = prim_inet:open(udp,inet,dgram,[{mode,binary},{active,false}]),
    {ok,SP} = prim_inet:bind(S,{127,0,0,1},0),
    {ok,Fd} = prim_inet:getfd(S), true = is_integer(Fd),
    [1,R1,R0] = erlang:port_control(S,16#03f1a33c,<<16#ffffffff:32,0:32>>),
    Ref = R1*256+R0,
    Result = prim_inet:connect(S,{127,0,0,1},P),
    io:format("UDP_CONNECT=~0p~n",[Result]),
    case Result of
        ok ->
            ok = gen_udp:send(Peer,{127,0,0,1},SP,<<"peer">>),
            Received = receive
                {inet_async,S,Ref,{ok,[_Family,_P1,_P0,_A,_B,_C,_D|<<"peer">>]}} -> exact
                after 3000 -> missing
            end,
            io:format("UDP_CONNECTED=~0p~n",[{prim_inet:peername(S) =:= {ok,{{127,0,0,1},P}},
                prim_inet:getfd(S) =:= {ok,Fd},Received}]);
        _ -> ok
    end,
    prim_inet:close(S),gen_udp:close(Peer).
"#;

/// `peer:start` with a TCP control connection listens and accepts through the
/// origin's `tcp_inet` port (`prim_inet:async_accept`).
const PEER_TCP_PROBE: &str = r#"#!/usr/bin/env escript
%%! -noshell
main(_) ->
    {ok,Peer,_Node} = peer:start(#{name => peer:random_name(), connection => 0}),
    Sum = peer:call(Peer, erlang, '+', [1, 2]),
    io:format("PEER=~0p~n", [{Sum, peer:stop(Peer)}]).
"#;

fn run_probe(source: &str, dream: bool) -> Output {
    let otp = otp_root().expect("pinned OTP is required for linked inet controls");
    let script = executable_tempfile("classic-driver", ".escript", source);
    let mut command = if dream {
        let mut command = Command::new(env!("CARGO_BIN_EXE_dreamvm"));
        command.arg("escript");
        command
    } else {
        Command::new(otp.join("bin/escript"))
    };
    command
        .arg(&*script)
        .env("DREAMVM_OTP_ROOT", otp)
        .env("DREAMVM_LOG", "off")
        .env("RUST_LOG", "off");
    support::output_bounded(&mut command, Duration::from_secs(30))
}

fn verdict(output: &Output) -> String {
    assert!(
        output.status.success(),
        "status: {}\nstdout: {}\nstderr: {}",
        output.status,
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    // Verdict rows are `LABEL=value` with an upper-case label; anything else
    // on stdout stays out of the comparison.
    String::from_utf8_lossy(&output.stdout)
        .lines()
        .filter(|line| {
            line.split_once('=').is_some_and(|(label, _)| {
                label.starts_with(|c: char| c.is_ascii_uppercase())
                    && label
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b == b'_')
            })
        })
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
fn linked_prim_inet_connect_and_receive_round_trip() {
    let stock = verdict(&run_probe(CONNECT_PROBE, false));
    assert_eq!(stock, "CONNECT=ok\nRECV={ok,<<\"linked\">>}");
    assert_eq!(verdict(&run_probe(CONNECT_PROBE, true)), stock);
}

#[test]
fn linked_prim_inet_datagram_sendto_and_recvfrom_round_trip() {
    let stock = verdict(&run_probe(DATAGRAM_PROBE, false));
    assert_eq!(stock, "SENDTO=ok\nRECVFROM=exact");
    assert_eq!(verdict(&run_probe(DATAGRAM_PROBE, true)), stock);
}

#[test]
fn linked_prim_inet_numeric_active_survives_backing_transition() {
    let stock = verdict(&run_probe(NUMERIC_ACTIVE_PROBE, false));
    for protocol in ["tcp", "udp"] {
        assert!(stock.contains(&format!(
            "NUMERIC_{protocol}={{{{ok,[{{active,2}},{{mode,binary}}]}},{{ok,[{{active,1}}]}},exact,{{ok,[{{active,false}}]}},{{error,einval}},{{ok,[{{active,32767}}]}}}}"
        )), "{stock}");
    }
    assert!(
        stock.contains("ACTIVE_CONNECT={exact,exact,exact,{ok,[{active,false}]}}"),
        "{stock}"
    );
    assert_eq!(verdict(&run_probe(NUMERIC_ACTIVE_PROBE, true)), stock);
}

#[test]
fn linked_prim_inet_receive_preserves_caller_death_and_owner_close() {
    let stock = verdict(&run_probe(RAW_RECEIVE_LIFECYCLE_PROBE, false));
    for protocol in ["tcp", "udp"] {
        assert!(stock.contains(&format!("RAW_{protocol}_SLOT={{{{error,ealready}},{{ok,<<\"first\">>}},{{error,timeout}},{{ok,<<\"next\">>}}}}")), "{stock}");
        assert!(
            stock.contains(&format!(
                "RAW_{protocol}_ORPHAN={{{{error,ealready}},{{error,timeout}}}}"
            )),
            "{stock}"
        );
        assert!(
            stock.contains(&format!("RAW_{protocol}_OWNER_CLOSE={{error,closed}}")),
            "{stock}"
        );
    }
    assert_eq!(
        verdict(&run_probe(RAW_RECEIVE_LIFECYCLE_PROBE, true)),
        stock
    );
}

#[test]
fn linked_prim_inet_listen_accept_retains_original_port() {
    let stock = verdict(&run_probe(LISTEN_PROBE, false));
    assert_eq!(stock, "LISTEN={true,{ok,<<\"listener\">>},true,true}");
    assert_eq!(verdict(&run_probe(LISTEN_PROBE, true)), stock);
}

#[test]
fn linked_prim_inet_type_and_descriptor_survive_backing_transition() {
    let stock = verdict(&run_probe(TYPE_PROBE, false));
    assert_eq!(
        stock,
        "CONNECTED={{ok,{inet,stream}},true}\nDATAGRAM={{ok,{inet,dgram}},true}"
    );
    assert_eq!(verdict(&run_probe(TYPE_PROBE, true)), stock);
}

#[test]
fn linked_prim_inet_kernel_options_follow_open_and_error_prefix() {
    let stock = verdict(&run_probe(KERNEL_OPTIONS_PROBE, false));
    assert_eq!(
        stock,
        concat!(
            "OPEN={ok,[{reuseaddr,false},{nodelay,false}]}\n",
            "SET={ok,[{reuseaddr,true},{nodelay,true}]}\n",
            "PREFIX={[0,101,105,110,118,97,108],{ok,[{reuseaddr,true},{nodelay,false}]}}"
        )
    );
    assert_eq!(verdict(&run_probe(KERNEL_OPTIONS_PROBE, true)), stock);
}

#[test]
fn linked_prim_inet_datagram_connect_preserves_accepted_receive() {
    let stock = verdict(&run_probe(DATAGRAM_CONNECT_PROBE, false));
    assert_eq!(stock, "UDP_CONNECT=ok\nUDP_CONNECTED={true,true,exact}");
    assert_eq!(verdict(&run_probe(DATAGRAM_CONNECT_PROBE, true)), stock);
}

#[test]
fn linked_prim_inet_unbound_datagram_connect_preserves_descriptor() {
    const SOURCE: &str = r#"#!/usr/bin/env escript
%%! -noshell
main(_) ->
    {ok,Peer} = gen_udp:open(0,[binary,{active,false}]),
    {ok,P} = inet:port(Peer),
    {ok,S} = prim_inet:open(udp,inet,dgram,[{mode,binary},{active,false}]),
    {ok,Fd} = prim_inet:getfd(S), true = is_integer(Fd),
    Result = prim_inet:connect(S,{127,0,0,1},P),
    io:format("UDP_CONNECT=~0p~n",[Result]),
    case Result of
        ok ->
            {ok,{_,SP}} = prim_inet:sockname(S),
            [1,R1,R0] = erlang:port_control(S,16#03f1a33c,<<16#ffffffff:32,0:32>>),
            Ref = R1*256+R0,
            ok = gen_udp:send(Peer,{127,0,0,1},SP,<<"peer">>),
            Received = receive
                {inet_async,S,Ref,{ok,[_Family,_P1,_P0,_A,_B,_C,_D|<<"peer">>]}} -> exact
                after 3000 -> missing
            end,
            io:format("UDP_CONNECTED=~0p~n",[{prim_inet:peername(S) =:= {ok,{{127,0,0,1},P}},
                prim_inet:getfd(S) =:= {ok,Fd},Received}]);
        _ -> ok
    end,
    prim_inet:close(S),gen_udp:close(Peer).
"#;
    let stock = verdict(&run_probe(SOURCE, false));
    assert_eq!(stock, "UDP_CONNECT=ok\nUDP_CONNECTED={true,true,exact}");
    assert_eq!(verdict(&run_probe(SOURCE, true)), stock);
}

#[test]
fn linked_prim_inet_getfd_preserves_open_and_closed_query_shapes() {
    const SOURCE: &str = r#"#!/usr/bin/env escript
%%! -noshell
main(_) ->
    lists:foreach(fun({Driver,Type,Proto,Tag}) ->
        S = erlang:open_port({spawn_driver,Driver},[binary]),
        Unopened = prim_inet:getfd(S),
        [1] = erlang:port_control(S,16#03f1a301,<<1,Type,Proto>>),
        {ok,Fd} = prim_inet:getfd(S), true = is_integer(Fd),
        [1,B0,B1,B2,B3] = erlang:port_control(S,16#03f1a30e,<<91,92,93>>),
        <<Encoded:32>> = <<B0,B1,B2,B3>>,
        ok = prim_inet:close(S),
        io:format("GETFD_~p=~0p~n",[Tag,{Unopened,is_integer(Fd),Encoded =:= Fd,prim_inet:getfd(S)}])
    end,[{"tcp_inet",1,1,tcp},{"udp_inet",2,2,udp}]).
"#;
    let stock = verdict(&run_probe(SOURCE, false));
    assert_eq!(
        stock,
        concat!(
            "GETFD_tcp={{error,einval},true,true,{error,einval}}\n",
            "GETFD_udp={{error,einval},true,true,{error,einval}}",
        )
    );
    assert_eq!(verdict(&run_probe(SOURCE, true)), stock);
}

#[test]
fn linked_prim_inet_fdopen_keeps_external_descriptor_alive() {
    const SOURCE: &str = r#"#!/usr/bin/env escript
%%! -noshell
main(_) ->
    {ok,L} = gen_tcp:listen(0,[binary,{active,false}]),
    {ok,P} = inet:port(L),
    {ok,C} = gen_tcp:connect({127,0,0,1},P,[binary,{active,false}],3000),
    {ok,A} = gen_tcp:accept(L,3000),
    {ok,Fd} = prim_inet:getfd(C), true = is_integer(Fd),
    {ok,W} = prim_inet:fdopen(tcp,inet,stream,Fd),
    true = (prim_inet:getfd(W) =:= {ok,Fd}),
    ok = prim_inet:setopts(W,[{mode,binary},{active,false}]),
    ok = gen_tcp:send(A,<<"wrapper">>),
    {ok,<<"wrapper">>} = prim_inet:recv(W,0,3000),
    ok = prim_inet:send(W,<<"reply">>),
    {ok,<<"reply">>} = gen_tcp:recv(A,0,3000),
    ok = prim_inet:close(W),
    ok = gen_tcp:send(C,<<"still-open">>),
    {ok,<<"still-open">>} = gen_tcp:recv(A,0,3000),
    ok = gen_tcp:send(A,<<"not-shutdown">>),
    {ok,<<"not-shutdown">>} = gen_tcp:recv(C,0,3000),
    io:format("FDOPEN_TCP=~0p~n",[{is_port(W),prim_inet:getfd(C) =:= {ok,Fd},erlang:port_info(W) =:= undefined}]),
    gen_tcp:close(C),gen_tcp:close(A),gen_tcp:close(L),
    {ok,U} = gen_udp:open(0,[binary,{active,false}]),
    {ok,UFd} = prim_inet:getfd(U), true = is_integer(UFd),
    {ok,UW} = prim_inet:fdopen(udp,inet,dgram,UFd),
    true = (prim_inet:getfd(UW) =:= {ok,UFd}),
    ok = prim_inet:setopts(UW,[{mode,binary},{active,false}]),
    {ok,UP} = inet:port(U),
    {ok,Peer} = gen_udp:open(0,[binary,{active,false}]),
    ok = gen_udp:send(Peer,{127,0,0,1},UP,<<"udp-wrapper">>),
    {ok,{_,_,<<"udp-wrapper">>}} = prim_inet:recvfrom(UW,0,3000),
    ok = prim_inet:close(UW),
    ok = gen_udp:send(Peer,{127,0,0,1},UP,<<"udp-open">>),
    {ok,{_,_,<<"udp-open">>}} = gen_udp:recv(U,0,3000),
    io:format("FDOPEN_UDP=~0p~n",[{prim_inet:getfd(U) =:= {ok,UFd},erlang:port_info(UW) =:= undefined}]),
    gen_udp:close(U),gen_udp:close(Peer).
"#;
    let stock = verdict(&run_probe(SOURCE, false));
    assert_eq!(stock, "FDOPEN_TCP={true,true,true}\nFDOPEN_UDP={true,true}");
    assert_eq!(verdict(&run_probe(SOURCE, true)), stock);
}

#[test]
fn linked_prim_inet_fdopen_preserves_external_close_lifecycle() {
    const SOURCE: &str = r#"#!/usr/bin/env escript
%%! -noshell
main(_) ->
    {L,C,A,Fd} = pair(),
    {ok,W} = prim_inet:fdopen(tcp,inet,stream,Fd),
    ok = prim_inet:setopts(W,[{mode,binary},{active,false},{linger,{true,0}}]),
    {ok,Ref} = prim_inet:async_recv(W,0,3000),
    ok = prim_inet:close(W),
    Closed = receive {inet_async,W,Ref,Result} -> Result after 3000 -> error(no_closed_reply) end,
    ok = gen_tcp:send(C,<<"after-close">>),
    {ok,<<"after-close">>} = gen_tcp:recv(A,0,3000),
    ok = gen_tcp:send(A,<<"no-linger-shutdown">>),
    {ok,<<"no-linger-shutdown">>} = gen_tcp:recv(C,0,3000),
    %% Sampled once W has closed and two later round trips have completed.
    NoDuplicate = receive {inet_async,W,Ref,_} -> false after 0 -> true end,
    io:format("FD_PENDING_CLOSE=~0p~n",[{Closed,NoDuplicate,prim_inet:getfd(C) =:= {ok,Fd}}]),
    clean(L,C,A),
    {L2,C2,A2,Fd2} = pair(), Parent = self(),
    {Child,M} = spawn_monitor(fun() ->
        {ok,W2} = prim_inet:fdopen(tcp,inet,stream,Fd2),
        Parent ! {wrapper,self(),W2}, receive never -> ok end
    end),
    W2 = receive {wrapper,Child,Handle} -> Handle after 3000 -> error(no_wrapper) end,
    PM = monitor(port,W2), exit(Child,kill),
    receive {'DOWN',M,process,Child,killed} -> ok after 3000 -> error(no_child_exit) end,
    PortReason = receive {'DOWN',PM,port,W2,Reason} -> Reason after 3000 -> error(no_port_exit) end,
    ok = gen_tcp:send(C2,<<"owner-gone">>),
    {ok,<<"owner-gone">>} = gen_tcp:recv(A2,0,3000),
    ok = gen_tcp:send(A2,<<"donor-stays">>),
    {ok,<<"donor-stays">>} = gen_tcp:recv(C2,0,3000),
    io:format("FD_OWNER_EXIT=~0p~n",[{PortReason,prim_inet:getfd(C2) =:= {ok,Fd2},erlang:port_info(W2) =:= undefined}]),
    clean(L2,C2,A2),
    {L3,C3,A3,Fd3} = pair(),
    {ok,W3} = prim_inet:fdopen(tcp,inet,stream,Fd3),
    ok = prim_inet:setopts(W3,[{mode,binary},{active,false}]),
    ok = gen_tcp:close(A3),
    End = prim_inet:recv(W3,0,3000),
    Send = prim_inet:send(W3,<<"after-peer-close">>),
    io:format("FD_PEER_CLOSE=~0p~n",[{End,Send,prim_inet:getfd(C3) =:= {ok,Fd3}}]),
    prim_inet:close(W3), gen_tcp:close(C3), gen_tcp:close(L3).
pair() ->
    {ok,L} = gen_tcp:listen(0,[binary,{active,false}]),
    {ok,P} = inet:port(L),
    {ok,C} = gen_tcp:connect({127,0,0,1},P,[binary,{active,false}],3000),
    {ok,A} = gen_tcp:accept(L,3000),
    {ok,Fd} = prim_inet:getfd(C), true = is_integer(Fd),
    {L,C,A,Fd}.
clean(L,C,A) -> gen_tcp:close(C),gen_tcp:close(A),gen_tcp:close(L).
"#;
    let stock = verdict(&run_probe(SOURCE, false));
    assert_eq!(
        stock,
        concat!(
            "FD_PENDING_CLOSE={{error,closed},true,true}\n",
            "FD_OWNER_EXIT={killed,true,true}\n",
            "FD_PEER_CLOSE={{error,closed},ok,true}"
        )
    );
    assert_eq!(verdict(&run_probe(SOURCE, true)), stock);
}

#[test]
fn linked_prim_inet_fdopen_keeps_read_side_after_write_failure() {
    const SOURCE: &str = r#"#!/usr/bin/env escript
%%! -noshell
main(_) ->
    {ok,L}=gen_tcp:listen(0,[binary,{active,false}]), {ok,P}=inet:port(L),
    {ok,C}=gen_tcp:connect({127,0,0,1},P,[binary,{active,false}],3000),
    {ok,A}=gen_tcp:accept(L,3000), {ok,Fd}=prim_inet:getfd(C), true=is_integer(Fd),
    {ok,W}=prim_inet:fdopen(tcp,inet,stream,Fd),
    ok=prim_inet:setopts(W,[{mode,binary},{active,false}]),
    ok=prim_inet:shutdown(C,write),
    First=prim_inet:send(W,<<"closed-write">>),
    Second=prim_inet:send(W,<<"closed-again">>),
    ok=gen_tcp:send(A,<<"read-stays-open">>),
    Read=prim_inet:recv(W,0,3000),
    io:format("FD_WRITE_TERMINAL=~0p~n",[{First,Second,Read,prim_inet:getfd(W) =:= {ok,Fd}}]),
    prim_inet:close(W),gen_tcp:close(C),gen_tcp:close(A),gen_tcp:close(L).
"#;
    let stock = verdict(&run_probe(SOURCE, false));
    assert_eq!(
        stock,
        "FD_WRITE_TERMINAL={{error,closed},{error,closed},{ok,<<\"read-stays-open\">>},true}"
    );
    assert_eq!(verdict(&run_probe(SOURCE, true)), stock);
}

#[test]
fn linked_prim_inet_fdopen_retains_unconnected_setup_owner() {
    const SOURCE: &str = r#"#!/usr/bin/env escript
%%! -noshell
main(_) ->
    {ok,Raw}=socket:open(inet,stream,tcp), {ok,Fd}=socket:getopt(Raw,otp,fd), true=is_integer(Fd),
    {ok,W}=prim_inet:fdopen(tcp,inet,stream,Fd,false),
    ok=prim_inet:setopts(W,[{mode,binary},{active,false},{reuseaddr,true}]),
    {ok,P}=prim_inet:bind(W,{127,0,0,1},0),
    ok=prim_inet:listen(W,5), {ok,{{127,0,0,1},P}}=prim_inet:sockname(W),
    {ok,C}=gen_tcp:connect({127,0,0,1},P,[binary,{active,false}],3000),
    {ok,A}=prim_inet:accept(W,3000), ok=gen_tcp:send(C,<<"external-listener">>),
    {ok,<<"external-listener">>}=prim_inet:recv(A,0,3000),
    ok=prim_inet:close(A),ok=prim_inet:close(W),
    io:format("FD_LISTENER=~0p~n",[{socket:getopt(Raw,socket,type),socket:getopt(Raw,otp,fd) =:= {ok,Fd}}]),
    gen_tcp:close(C),socket:close(Raw),
    {ok,L}=gen_tcp:listen(0,[binary,{active,false}]), {ok,LP}=inet:port(L),
    {ok,RawC}=socket:open(inet,stream,tcp), {ok,CFd}=socket:getopt(RawC,otp,fd),
    {ok,CW}=prim_inet:fdopen(tcp,inet,stream,CFd,false),
    ok=prim_inet:setopts(CW,[{mode,binary},{active,false}]),
    ok=prim_inet:connect(CW,{127,0,0,1},LP,3000), {ok,CA}=gen_tcp:accept(L,3000),
    ok=gen_tcp:send(CA,<<"external-connect">>), {ok,<<"external-connect">>}=prim_inet:recv(CW,0,3000),
    ok=prim_inet:close(CW),
    io:format("FD_CONNECT=~0p~n",[{socket:getopt(RawC,socket,type),socket:getopt(RawC,otp,fd) =:= {ok,CFd}}]),
    gen_tcp:close(CA),gen_tcp:close(L),socket:close(RawC),
    {ok,RawU}=socket:open(inet,dgram,udp), {ok,UFd}=socket:getopt(RawU,otp,fd),
    {ok,UW}=prim_inet:fdopen(udp,inet,dgram,UFd,false),
    ok=prim_inet:setopts(UW,[{mode,binary},{active,false}]),
    {ok,UP}=prim_inet:bind(UW,{127,0,0,1},0),
    {ok,U}=gen_udp:open(0,[binary,{active,false}]),
    ok=gen_udp:send(U,{127,0,0,1},UP,<<"external-bind">>),
    {ok,{_,_,<<"external-bind">>}}=prim_inet:recvfrom(UW,0,3000),
    ok=prim_inet:close(UW),
    io:format("FD_DATAGRAM_BIND=~0p~n",[{socket:getopt(RawU,socket,type),socket:getopt(RawU,otp,fd) =:= {ok,UFd}}]),
    gen_udp:close(U),socket:close(RawU).
"#;
    let stock = verdict(&run_probe(SOURCE, false));
    assert_eq!(
        stock,
        concat!(
            "FD_LISTENER={{ok,stream},true}\n",
            "FD_CONNECT={{ok,stream},true}\n",
            "FD_DATAGRAM_BIND={{ok,dgram},true}"
        )
    );
    assert_eq!(verdict(&run_probe(SOURCE, true)), stock);
}

// Copy only this committed module: the fixture directory also contains modules
// whose names intentionally overlap OTP's boot modules.
fn run_descriptor_fixture(function: &str, dream: bool) -> Output {
    let otp = otp_root().expect("pinned OTP is required for descriptor lifecycle controls");
    let code = tempfile::tempdir().expect("descriptor fixture code directory");
    std::fs::copy(
        dreamvm_test_support::fixtures::fixture_path("classic_descriptor_lifecycle"),
        code.path().join("classic_descriptor_lifecycle.beam"),
    )
    .expect("stage the original committed descriptor fixture");
    let mut command = if dream {
        let mut command = Command::new(env!("CARGO_BIN_EXE_dreamvm"));
        command.arg("erl");
        command
    } else {
        Command::new(otp.join("bin/erl"))
    };
    command
        .args(["-noshell", "-pa"])
        .arg(code.path())
        .args([
            "-s",
            "classic_descriptor_lifecycle",
            function,
            "-s",
            "init",
            "stop",
        ])
        .env("DREAMVM_OTP_ROOT", otp)
        .env("DREAMVM_LOG", "off")
        .env("RUST_LOG", "off");
    support::output_bounded(&mut command, Duration::from_secs(30))
}

#[test]
fn linked_prim_inet_fdopen_replaces_descriptor_with_pending_readiness() {
    let stock = verdict(&run_descriptor_fixture("replacement", false));
    assert_eq!(
        stock,
        concat!(
            "REPLACE_false={{error,timeout},{ok,<<\"new-donor\">>},true,true}\n",
            "REPLACE_true={{ok,<<\"new-donor\">>},consumed,true,true}"
        )
    );
    assert_eq!(verdict(&run_descriptor_fixture("replacement", true)), stock);
}

#[test]
fn linked_prim_inet_ignorefd_retains_passive_receive_and_donor() {
    let stock = verdict(&run_descriptor_fixture("ignore", false));
    assert_eq!(
        stock,
        "IGNORE_PASSIVE={ok,{error,einval},{error,timeout},ok,{ok,<<\"ignored\">>},{error,einval}}"
    );
    assert_eq!(verdict(&run_descriptor_fixture("ignore", true)), stock);
}

#[test]
fn linked_prim_inet_fdopen_preserves_replaced_owned_connection() {
    let stock = verdict(&run_descriptor_fixture("owned", false));
    assert_eq!(
        stock,
        concat!(
            "OWNED_false={{ok,<<\"replacement\">>},{true,true},{ok,<<\"original\">>},true}\n",
            "OWNED_true={{ok,<<\"replacement\">>},{true,true},{ok,<<\"original\">>},true}"
        )
    );
    assert_eq!(verdict(&run_descriptor_fixture("owned", true)), stock);
}

#[test]
fn linked_prim_inet_ignorefd_gates_active_delivery() {
    let stock = verdict(&run_descriptor_fixture("active_ignore", false));
    assert_eq!(stock, "IGNORE_ACTIVE={gated,<<\"active\">>,none}");
    assert_eq!(
        verdict(&run_descriptor_fixture("active_ignore", true)),
        stock
    );
}

#[test]
fn linked_prim_inet_replacement_receive_survives_original_waiter_exit() {
    let stock = verdict(&run_descriptor_fixture("caller_exit", false));
    assert_eq!(
        stock,
        "CALLER_EXIT={{error,ealready},true,{ok,<<\"following\">>},true}"
    );
    assert_eq!(verdict(&run_descriptor_fixture("caller_exit", true)), stock);
}

#[test]
fn linked_prim_inet_fdopen_retains_its_admitted_header() {
    let stock = verdict(&run_descriptor_fixture("header", false));
    assert_eq!(
        stock,
        "FD_HEADER={[0,101,105,110,118,97,108],true,{ok,<<\"kept\">>},[1,0,0,0,2,0,0,0,1],true}"
    );
    assert_eq!(verdict(&run_descriptor_fixture("header", true)), stock);
}

#[test]
fn linked_prim_inet_descriptor_roles_roundtrip_original_port() {
    let stock = verdict(&run_descriptor_fixture("roles", false));
    assert_eq!(
        stock,
        concat!(
            "ROLE_open={{true,true},{ok,<<\"replacement\">>},{ok,<<\"original\">>},true}\n",
            "ROLE_listener={{true,true},{ok,<<\"replacement\">>},{ok,<<\"original\">>},true}"
        )
    );
    assert_eq!(verdict(&run_descriptor_fixture("roles", true)), stock);
}

#[test]
fn linked_prim_inet_descriptor_roles_keep_original_accept_token() {
    let stock = verdict(&run_descriptor_fixture("pending_accept", false));
    assert_eq!(
        stock,
        concat!(
            "ACCEPT_ROLE_false={waiting,{ok,<<\"replacement\">>}}\n",
            "ACCEPT_ROLE_true={unchecked,{ok,<<\"replacement\">>}}"
        )
    );
    assert_eq!(
        verdict(&run_descriptor_fixture("pending_accept", true)),
        stock
    );
}

#[test]
fn linked_prim_inet_descriptor_roles_preserve_datagram_token() {
    let stock = verdict(&run_descriptor_fixture("datagram", false));
    assert_eq!(
        stock,
        concat!(
            "DATAGRAM_ROLE_false={{error,timeout},{ok,<<\"replacement\">>},true,true}\n",
            "DATAGRAM_ROLE_true={{ok,<<\"replacement\">>,true},consumed,true,true}"
        )
    );
    assert_eq!(verdict(&run_descriptor_fixture("datagram", true)), stock);
}

#[test]
fn linked_prim_inet_descriptor_roles_inherit_current_accept_options() {
    let stock = verdict(&run_descriptor_fixture("accept_options", false));
    assert_eq!(
        stock,
        "ACCEPT_OPTIONS={{ok,[{mode,binary},{packet,2},{active,false}]},{ok,<<\"one\">>}}"
    );
    assert_eq!(
        verdict(&run_descriptor_fixture("accept_options", true)),
        stock
    );
}

#[test]
fn linked_prim_inet_descriptor_roles_preserve_actual_read_selection() {
    let stock = verdict(&run_descriptor_fixture("active_roles", false));
    assert_eq!(
        stock,
        concat!(
            "ACTIVE_LISTENER_ROLE={true,quiet,quiet,<<\"replacement\">>}\n",
            "ACTIVE_OPEN_ROLE={quiet,true,<<\"original\">>}"
        )
    );
    assert_eq!(
        verdict(&run_descriptor_fixture("active_roles", true)),
        stock
    );
}

#[test]
fn linked_prim_inet_descriptor_roles_park_existing_active_read_in_open_role() {
    let stock = verdict(&run_descriptor_fixture("active_open_role", false));
    assert_eq!(stock, "ACTIVE_OPEN_ROLE={quiet,true,<<\"original\">>}");
    assert_eq!(
        verdict(&run_descriptor_fixture("active_open_role", true)),
        stock
    );
}

#[test]
fn linked_prim_inet_descriptor_roles_keep_accept_token_during_active_delivery() {
    let stock = verdict(&run_descriptor_fixture("active_pending_accept", false));
    assert_eq!(
        stock,
        concat!(
            "ACTIVE_ACCEPT_passive={quiet,{tcp,<<\"replacement\">>},{ok,<<\"second\">>},{ok,<<\"donor\">>}}\n",
            "ACTIVE_ACCEPT_close={quiet,{tcp,<<\"replacement\">>},missing,{ok,<<\"donor\">>}}"
        )
    );
    assert_eq!(
        verdict(&run_descriptor_fixture("active_pending_accept", true)),
        stock
    );
}

#[test]
fn linked_prim_inet_active_rearm_retains_original_accept_selection() {
    let stock = verdict(&run_descriptor_fixture(
        "active_rearm_pending_accept",
        false,
    ));
    assert_eq!(
        stock,
        "ACTIVE_REARM_ACCEPT={{tcp,<<\"fresh\">>},quiet,{ok,<<\"retained\">>},{ok,<<\"donor\">>}}"
    );
    assert_eq!(
        verdict(&run_descriptor_fixture("active_rearm_pending_accept", true)),
        stock
    );
}

#[test]
fn linked_prim_inet_descriptor_roles_preserve_multi_accept_timers() {
    let stock = verdict(&run_descriptor_fixture("multi_pending_accept", false));
    assert_eq!(
        stock,
        "MULTI_ROLE={{error,timeout},{error,timeout},[1,0,0,0,9],[0,101,110,111,116,99,111,110,110],{ok,<<\"donor\">>}}"
    );
    assert_eq!(
        verdict(&run_descriptor_fixture("multi_pending_accept", true)),
        stock
    );
}

#[test]
fn classic_port_accept_and_receive_use_original_loaded_backend() {
    let stock = verdict(&run_descriptor_fixture("wrapper_backend", false));
    assert_eq!(
        stock,
        concat!(
            "WRAPPER_BACKEND={{{backend_accept,true,0},{backend_recv,true,2,0}},",
            "{{backend_accept,true,0},{backend_recv,true,2,0}},",
            "{{backend_accept,true,0},{backend_recv,true,2,0}},{undef,undef},{undef,undef}}"
        )
    );
    assert_eq!(
        verdict(&run_descriptor_fixture("wrapper_backend", true)),
        stock
    );
}

#[test]
fn classic_udp_receive_uses_original_loaded_backend() {
    let stock = verdict(&run_descriptor_fixture("wrapper_udp_backend", false));
    assert_eq!(
        stock,
        concat!(
            "WRAPPER_UDP_BACKEND={",
            "{{backend_recv2,true,2},{backend_recv,true,3,0}},",
            "{{backend_recv2,true,4},{backend_recv,true,5,0}},",
            "{{backend_recv2,true,6},{backend_recv,true,7,0}},",
            "{undef,undef},{undef,undef},true}"
        )
    );
    assert_eq!(
        verdict(&run_descriptor_fixture("wrapper_udp_backend", true)),
        stock
    );
}

#[test]
fn linked_prim_inet_setopts_settles_buffered_input_before_reply() {
    let stock = verdict(&run_descriptor_fixture("setopts_input", false));
    assert_eq!(
        stock,
        concat!(
            "SETOPTS_buffered={quiet,<<\"held\">>,{ok,[{active,true}]}}\n",
            "SETOPTS_once={quiet,<<\"held\">>,{ok,[{active,false}]}}",
        )
    );
    assert_eq!(
        verdict(&run_descriptor_fixture("setopts_input", true)),
        stock
    );
}

/// Linux Unix-stream backpressure distinguishes the original old write event
/// from the newly selected TCP connect source without ACK-driven readiness.
#[cfg(target_os = "linux")]
#[test]
fn linked_prim_inet_connect_uses_original_ready_output_and_current_role() {
    let stock = verdict(&run_descriptor_fixture("connect_output", false));
    assert_eq!(
        stock,
        concat!(
            "CONNECT_OUTPUT_false={{error,timeout},{error,enotconn},true}\n",
            "CONNECT_OUTPUT_true={ok,{error,enotconn},true}",
        )
    );
    assert_eq!(
        verdict(&run_descriptor_fixture("connect_output", true)),
        stock
    );
}

/// Infinity preserves the busy-send alarm, whose expiry dispatches through
/// the current Connecting role and the original CONNECT token.
#[cfg(target_os = "linux")]
#[test]
fn classic_tcp_connect_inherits_the_original_busy_send_alarm() {
    let stock = verdict(&run_descriptor_fixture("connect_inherited_alarm", false));
    assert_eq!(
        stock,
        concat!(
            "INHERITED_BUSY_ALARM={ok,{error,timeout},pending,{queue_size,0},{error,enotconn},true}\n",
            "INHERITED_BUSY_DONOR=true",
        )
    );
    assert_eq!(
        verdict(&run_descriptor_fixture("connect_inherited_alarm", true)),
        stock
    );
}

/// A passive prebound timeout-close clears queued output without terminalizing
/// the borrowed descriptor or preventing a later callback on the same Port.
#[cfg(target_os = "linux")]
#[test]
fn classic_tcp_timeout_close_preserves_borrowed_descriptor_and_reuse() {
    let stock = verdict(&run_descriptor_fixture("timeout_close", false));
    assert_eq!(
        stock,
        concat!(
            "TIMEOUT_CLOSE={{error,timeout},{queue_size,0},true,true,ok}\n",
            "TIMEOUT_CLOSE_DONOR=true",
        )
    );
    assert_eq!(
        verdict(&run_descriptor_fixture("timeout_close", true)),
        stock
    );
}

/// Active timeout-close emits one closed notice per descriptor lifetime. A
/// driver exit unlinks its connected owner and still signals other real links.
#[cfg(target_os = "linux")]
#[test]
fn classic_tcp_active_timeout_close_preserves_notice_and_exit_contract() {
    let stock = verdict(&run_descriptor_fixture("timeout_active", false));
    assert_eq!(
        stock,
        concat!(
            "TIMEOUT_ACTIVE_false={[{reply,{error,timeout}},closed],{error,timeout},false,true}\n",
            "TIMEOUT_ACTIVE_DONOR_false=true\n",
            "TIMEOUT_ACTIVE_true={[{reply,{error,timeout}},closed,{down,normal}],normal,true,true,true}\n",
            "TIMEOUT_ACTIVE_DONOR_true=true",
        )
    );
    assert_eq!(
        verdict(&run_descriptor_fixture("timeout_active", true)),
        stock
    );
}

/// A first empty driver queue acknowledges EAGAIN; a later busy append waits
/// for the original low watermark while preserving the accepted byte order.
#[cfg(target_os = "linux")]
#[test]
fn classic_tcp_output_replies_at_original_queue_admission_and_low_watermark() {
    let stock = verdict(&run_descriptor_fixture("output_reply", false));
    assert_eq!(
        stock,
        "OUTPUT_REPLY={ok,{error,timeout},false,quiet,ok,true}"
    );
    assert_eq!(
        verdict(&run_descriptor_fixture("output_reply", true)),
        stock
    );
}

/// Both controls enter the same real TCP busy phase as the output-reply law.
/// The original busy reply stays separate from the later suspended command.
#[cfg(target_os = "linux")]
#[test]
fn classic_tcp_busy_command_preserves_trapped_exit_and_same_call_site() {
    let stock = verdict(&run_descriptor_fixture("output_command_trapped", false));
    assert_eq!(
        stock,
        "OUTPUT_COMMAND_trapped={ok,{error,timeout},false,quiet,ok,ok}"
    );
    assert_eq!(
        verdict(&run_descriptor_fixture("output_command_trapped", true)),
        stock
    );
}

#[cfg(target_os = "linux")]
#[test]
fn classic_tcp_busy_command_retires_after_caller_kill() {
    let stock = verdict(&run_descriptor_fixture("output_command_killed", false));
    assert_eq!(
        stock,
        "OUTPUT_COMMAND_killed={ok,{error,timeout},false,quiet,ok,killed}"
    );
    assert_eq!(
        verdict(&run_descriptor_fixture("output_command_killed", true)),
        stock
    );
}

/// Owned timeout-close retires the actual fd before same-Port FDOPEN reuse.
/// Metadata alone cannot prove release, so the peer must see exact bytes and EOF.
#[cfg(target_os = "linux")]
#[test]
fn classic_tcp_owned_timeout_close_releases_fd_before_same_port_reuse() {
    let stock = verdict(&run_descriptor_fixture("timeout_owned", false));
    assert_eq!(
        stock,
        concat!(
            "OWNED_TIMEOUT={{error,timeout},{queue_size,0},{error,einval},{ok,[]},true}\n",
            "OWNED_EOF=true\n",
            "OWNED_REUSE={true,{ok,<<\"new\">>},ok}\n",
            "OWNED_DONOR=true",
        )
    );
    assert_eq!(
        verdict(&run_descriptor_fixture("timeout_owned", true)),
        stock
    );
}

/// Owned active timeout-close releases its fd and preserves sticky notices.
#[cfg(target_os = "linux")]
#[test]
fn classic_tcp_owned_active_timeout_close_preserves_notice_and_reuse() {
    let stock = verdict(&run_descriptor_fixture("timeout_owned_active", false));
    assert_eq!(
        stock,
        concat!(
            "OWNED_ACTIVE_EVENTS_false=[{reply,{error,timeout}},closed]\n",
            "OWNED_ACTIVE_false={{{error,einval},{ok,[]},true},{error,timeout},false,true,{ok,<<\"new\">>},ok,true}\n",
            "OWNED_ACTIVE_EVENTS_true=[{reply,{error,timeout}},closed,{down,normal}]\n",
            "OWNED_ACTIVE_true={normal,true,true,true}",
        )
    );
    assert_eq!(
        verdict(&run_descriptor_fixture("timeout_owned_active", true)),
        stock
    );
}

/// The driver linger flag survives FDOPEN independently of donor SO_LINGER.
#[cfg(target_os = "linux")]
#[test]
fn classic_tcp_fdopen_preserves_driver_linger_flush_policy() {
    let stock = verdict(&run_descriptor_fixture("linger_flush", false));
    assert_eq!(
        stock,
        "LINGER_QUEUE={true,true}\nLINGER_FLUSH={true,true,true}"
    );
    assert_eq!(
        verdict(&run_descriptor_fixture("linger_flush", true)),
        stock
    );
}

/// Original kill discards the tail; a literal killed reason flushes it.
#[cfg(target_os = "linux")]
#[test]
fn classic_tcp_original_kill_discards_output_without_conflating_killed() {
    let stock = verdict(&run_descriptor_fixture("kill_flush", false));
    assert_eq!(
        stock,
        concat!(
            "KILL_EVENTS_kill={killed,killed}\n",
            "KILL_BYTES_kill=true\n",
            "KILL_EVENTS_killed={killed,killed}\n",
            "KILL_BYTES_killed=true",
        )
    );
    assert_eq!(verdict(&run_descriptor_fixture("kill_flush", true)), stock);
}

/// A withdrawn Port remains queryable until its accepted output drains.
#[cfg(target_os = "linux")]
#[test]
fn classic_tcp_closing_port_keeps_query_lifetime_until_output_drains() {
    let stock = verdict(&run_descriptor_fixture("closing_flush", false));
    assert_eq!(
        stock,
        "CLOSING_PENDING={true,true,true,true}\nCLOSING_DRAINED={true,true}"
    );
    assert_eq!(
        verdict(&run_descriptor_fixture("closing_flush", true)),
        stock
    );
}

#[cfg(target_os = "linux")]
#[test]
fn classic_tcp_timeout_buffer_counts_completed_frames_after_fdopen() {
    let stock = verdict(&run_descriptor_fixture("timeout_input", false));
    assert_eq!(
        stock,
        r#"TIMEOUT_INPUT={{ok,[{recv_oct,0},{recv_cnt,0}]},{ok,<<"held\n">>},{ok,[{recv_oct,5},{recv_cnt,1}]},true,true}"#
    );
    assert_eq!(
        verdict(&run_descriptor_fixture("timeout_input", true)),
        stock
    );
}

#[test]
fn classic_tcp_receive_statistics_follow_frames_across_mode_changes() {
    let stock = verdict(&run_descriptor_fixture("frame_stats", false));
    assert_eq!(
        stock,
        concat!(
            r#"FRAME_STATS={{ok,[{recv_oct,5},{recv_cnt,1}]},{ok,[{recv_oct,10},{recv_cnt,2}]},"#,
            r#"{ok,[{recv_oct,10},{recv_cnt,2}]},<<"held">>,{ok,[{recv_oct,14},{recv_cnt,3}]},"#,
            r#"{ok,[{recv_oct,14},{recv_cnt,3}]},{ok,[{recv_oct,32},{recv_cnt,5}]}}"#,
        )
    );
    assert_eq!(verdict(&run_descriptor_fixture("frame_stats", true)), stock);
}

/// A `peer` node reached over its TCP control connection answers a call and
/// stops; which inet backend carries that connection is not observed here.
#[test]
fn peer_tcp_connection_round_trips_a_call_and_stop() {
    let stock = verdict(&run_probe(PEER_TCP_PROBE, false));
    assert_eq!(stock, "PEER={3,ok}");
    assert_eq!(verdict(&run_probe(PEER_TCP_PROBE, true)), stock);
}
