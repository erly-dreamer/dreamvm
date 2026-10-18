-module(classic_descriptor_lifecycle).
-export([replacement/0, ignore/0, owned/0, active_ignore/0, caller_exit/0, header/0]).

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

owned() -> owned(false),owned(true).
owned(Pending) ->
    {ok,L1}=gen_tcp:listen(0,[binary,{active,false}]), {ok,P1}=inet:port(L1),
    {ok,W}=prim_inet:open(tcp,inet,stream,[{mode,binary},{active,false}]),
    ok=prim_inet:connect(W,{127,0,0,1},P1,3000), {ok,A1}=gen_tcp:accept(L1,3000),
    {ok,F1}=prim_inet:getfd(W), {L2,C2,A2,F2}=pair(),
    Ref=case Pending of true -> {ok,R}=prim_inet:async_recv(W,0,1000),R; false -> none end,
    [1]=port_control(W,16#03f1a30d,<<1,1,F2:32,1:32>>),
    Names={prim_inet:sockname(W) =:= prim_inet:sockname(C2),
           prim_inet:peername(W) =:= prim_inet:peername(C2)},
    ok=gen_tcp:send(A2,<<"replacement">>),
    ok=gen_tcp:send(A1,<<"original">>),
    Read=case Pending of
        true -> receive {inet_async,W,Ref,Value} -> Value after 3000 -> missing end;
        false -> prim_inet:recv(W,0,3000)
    end,
    %% Restore the selected ordinal before close, so OTP can withdraw its
    %% original subscription. FDOPEN still leaves it prebound, not owned.
    [1]=port_control(W,16#03f1a30d,<<1,1,F1:32,1:32>>),
    ok=prim_inet:close(W),
    {ok,Old}=prim_inet:fdopen(tcp,inet,stream,F1),
    ok=prim_inet:setopts(Old,[{mode,binary},{active,false}]),
    OldRead=prim_inet:recv(Old,0,3000),
    ok=gen_tcp:send(C2,<<"donor-stays">>), {ok,<<"donor-stays">>}=gen_tcp:recv(A2,0,3000),
    io:format("OWNED_~p=~0p~n",[Pending,{Read,Names,OldRead,prim_inet:getfd(C2) =:= {ok,F2}}]),
    prim_inet:close(Old),gen_tcp:close(A1),gen_tcp:close(L1),clean(L2,C2,A2).

active_ignore() ->
    {L,C,A,Fd}=pair(), {ok,W}=prim_inet:fdopen(tcp,inet,stream,Fd),
    ok=prim_inet:setopts(W,[{mode,binary},{active,true}]),
    ok=prim_inet:ignorefd(W,true), ok=gen_tcp:send(A,<<"active">>),
    Before=receive {tcp,W,_} -> early after 100 -> gated end,
    ok=prim_inet:ignorefd(W,false),
    After=receive {tcp,W,Value} -> Value after 3000 -> missing end,
    Duplicate=receive {tcp,W,_} -> duplicate after 0 -> none end,
    io:format("IGNORE_ACTIVE=~0p~n",[{Before,After,Duplicate}]),
    ok=prim_inet:close(W),
    ok=gen_tcp:send(C,<<"still-open">>), {ok,<<"still-open">>}=gen_tcp:recv(A,0,3000),
    clean(L,C,A).

caller_exit() ->
    {L1,C1,A1,F1}=pair(), {L2,C2,A2,F2}=pair(),
    {ok,W}=prim_inet:fdopen(tcp,inet,stream,F1),
    ok=prim_inet:setopts(W,[{mode,binary},{active,false}]),
    Parent=self(),
    {Reader,Monitor}=spawn_monitor(fun() ->
        {ok,Ref}=prim_inet:async_recv(W,0,1000),
        Parent ! {admitted,self(),Ref}, receive done -> ok end
    end),
    Ref=receive {admitted,Reader,R} -> R after 3000 -> error(not_admitted) end,
    exit(Reader,kill), receive {'DOWN',Monitor,process,Reader,killed} -> ok after 3000 -> error(no_down) end,
    [1]=port_control(W,16#03f1a30d,<<1,1,F2:32,1:32>>),
    StillPending=prim_inet:async_recv(W,0,100),
    ok=gen_tcp:send(A2,<<"accepted-before-exit">>),ok=gen_tcp:send(A1,<<"old-ready">>),
    %% Sending a following marker and receiving exactly the marker witnesses
    %% completion of the original caller-independent operation first.
    Completed=wait_available(W,1000),
    ok=gen_tcp:send(A2,<<"following">>),
    Read=prim_inet:recv(W,0,3000),
    NoReply=receive {inet_async,W,Ref,_} -> wrong_recipient after 0 -> true end,
    [1]=port_control(W,16#03f1a30d,<<1,1,F1:32,1:32>>),ok=prim_inet:close(W),
    io:format("CALLER_EXIT=~0p~n",[{StillPending,Completed,Read,NoReply}]),
    clean(L1,C1,A1),clean(L2,C2,A2).

wait_available(_W,0) -> error(receive_slot_not_released);
wait_available(W,N) ->
    case prim_inet:getstat(W,[recv_oct]) of
        {ok,[{recv_oct,0}]} -> receive after 1 -> wait_available(W,N-1) end;
        {ok,[{recv_oct,Count}]} when Count > 0 -> true
    end.

header() ->
    {L1,C1,A1,F1}=pair(), {L2,C2,A2,F2}=pair(),
    {ok,W}=prim_inet:fdopen(tcp,inet,stream,F1),
    ok=prim_inet:setopts(W,[{mode,binary},{active,false}]),
    {ok,Ref}=prim_inet:async_recv(W,0,1000),
    Refused=port_control(W,16#03f1a30d,<<2,1,F2:32,1:32>>),
    Kept=prim_inet:getfd(W) =:= {ok,F1},
    ok=gen_tcp:send(A1,<<"kept">>),
    Original=receive {inet_async,W,Ref,V} -> V after 3000 -> missing end,
    %% With bound=false, inet_ctl_fdopen records the supplied family/type
    %% without validating them against the donor's actual socket address.
    [1]=port_control(W,16#03f1a30d,<<2,1,F2:32,0:32>>),
    Type=port_control(W,16#03f1a30f,<<>>),
    io:format("FD_HEADER=~0p~n",[{Refused,Kept,Original,Type,
        prim_inet:sockname(W) =:= prim_inet:sockname(C2)}]),
    [1]=port_control(W,16#03f1a30d,<<1,1,F1:32,1:32>>),ok=prim_inet:close(W),
    clean(L1,C1,A1),clean(L2,C2,A2).
