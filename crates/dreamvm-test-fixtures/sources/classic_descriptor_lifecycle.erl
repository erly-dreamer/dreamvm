-module(classic_descriptor_lifecycle).
-export([replacement/0, ignore/0]).

replacement() -> run(false),run(true).
run(OldReady) ->
    {L1,C1,A1,F1}=pair(), {L2,C2,A2,F2}=pair(),
    {ok,W}=prim_inet:fdopen(tcp,inet,stream,F1),
    ok=prim_inet:setopts(W,[{mode,binary},{active,false}]),
    {ok,Ref}=prim_inet:async_recv(W,0,1000),
    [1]=erlang:port_control(W,16#03f1a30d,<<1,1,F2:32,1:32>>),
    true=(prim_inet:getfd(W) =:= {ok,F2}),
    ok=gen_tcp:send(A2,<<"new-donor">>),
    case OldReady of true -> ok=gen_tcp:send(A1,<<"old-donor">>); false -> ok end,
    Original=receive {inet_async,W,Ref,Value} -> Value after 3000 -> missing end,
    Later=case Original of
        {ok,<<"new-donor">>} -> consumed;
        _ -> prim_inet:recv(W,0,3000)
    end,
    receive {inet_async,W,Ref,_} -> error(duplicate_reply) after 0 -> ok end,
    %% Restore the originally selected descriptor before wrapper cleanup.
    %% OTP FDOPEN does not withdraw its previous readiness subscription.
    [1]=erlang:port_control(W,16#03f1a30d,<<1,1,F1:32,1:32>>),
    ok=prim_inet:close(W),
    ok=gen_tcp:send(C1,<<"old-stays">>), {ok,<<"old-stays">>}=gen_tcp:recv(A1,0,3000),
    ok=gen_tcp:send(C2,<<"new-stays">>), {ok,<<"new-stays">>}=gen_tcp:recv(A2,0,3000),
    io:format("REPLACE_~p=~0p~n",[OldReady,{Original,Later,
        prim_inet:getfd(C1) =:= {ok,F1},prim_inet:getfd(C2) =:= {ok,F2}}]),
    clean(L1,C1,A1),clean(L2,C2,A2).
pair() ->
    {ok,L}=gen_tcp:listen(0,[binary,{active,false}]), {ok,P}=inet:port(L),
    {ok,C}=gen_tcp:connect({127,0,0,1},P,[binary,{active,false}],3000),
    {ok,A}=gen_tcp:accept(L,3000), {ok,Fd}=prim_inet:getfd(C), true=is_integer(Fd),
    {L,C,A,Fd}.
clean(L,C,A) -> gen_tcp:close(C),gen_tcp:close(A),gen_tcp:close(L).

ignore() ->
    {L,C,A,Fd}=pair(),
    {ok,W}=prim_inet:fdopen(tcp,inet,stream,Fd),
    ok=prim_inet:setopts(W,[{mode,binary},{active,false}]),
    First=prim_inet:ignorefd(W,true),
    Again=prim_inet:ignorefd(W,true),
    ok=gen_tcp:send(A,<<"ignored">>),
    WhileIgnored=prim_inet:recv(W,0,100),
    Resume=prim_inet:ignorefd(W,false),
    Read=prim_inet:recv(W,0,3000),
    AgainResume=prim_inet:ignorefd(W,false),
    io:format("IGNORE_PASSIVE=~0p~n",[{First,Again,WhileIgnored,Resume,Read,AgainResume}]),
    ok=prim_inet:close(W),
    ok=gen_tcp:send(C,<<"donor">>), {ok,<<"donor">>}=gen_tcp:recv(A,0,3000),
    clean(L,C,A).
