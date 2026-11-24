-module(classic_descriptor_lifecycle).
-export([frame_stats/0,timeout_input/0,closing_flush/0,kill_flush/0,linger_flush/0,timeout_owned_active/0,timeout_owned/0,replacement/0, ignore/0, owned/0, active_ignore/0, caller_exit/0, header/0, roles/0, pending_accept/0, datagram/0, accept_options/0, active_roles/0, active_open_role/0, active_pending_accept/0, active_rearm_pending_accept/0, multi_pending_accept/0, setopts_input/0, connect_output/0, connect_inherited_alarm/0, timeout_close/0, timeout_active/0, output_reply/0, output_command_trapped/0, output_command_killed/0, wrapper_backend/0, wrapper_udp_backend/0, accept/2, recv/2, recv/3, invoke_accept/3, invoke_recv/4, invoke_recv2/3]).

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
    {ok,Old}=prim_inet:fdopen(tcp,inet,stream,F1),
    ok=prim_inet:setopts(Old,[{mode,binary},{active,false}]),
    OldRead=prim_inet:recv(Old,0,3000),
    %% Restore the selected ordinal before close, so OTP can withdraw its
    %% original subscription. FDOPEN still leaves it prebound, not owned.
    [1]=port_control(W,16#03f1a30d,<<1,1,F1:32,1:32>>),
    ok=prim_inet:close(W),
    ok=gen_tcp:send(A1,<<"still-open">>), {ok,<<"still-open">>}=prim_inet:recv(Old,0,3000),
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

roles() -> role(open),role(listener).
role(Kind) ->
    {W,OriginalPort}=case Kind of
        open -> {ok,S}=prim_inet:open(tcp,inet,stream,[binary,{active,false}]),{S,none};
        listener -> {ok,S}=gen_tcp:listen(0,[binary,{active,false}]),{ok,P}=inet:port(S),{S,P}
    end,
    {ok,F0}=prim_inet:getfd(W), {L,C,A,F}=pair(),
    [1]=port_control(W,16#03f1a30d,<<1,1,F:32,1:32>>),
    Names={prim_inet:sockname(W) =:= prim_inet:sockname(C),
           prim_inet:peername(W) =:= prim_inet:peername(C)},
    ok=gen_tcp:send(A,<<"replacement">>),Read=prim_inet:recv(W,0,3000),
    [1]=port_control(W,16#03f1a30d,<<1,1,F0:32,1:32>>),
    Restored=case Kind of
        open ->
            {ok,OldL}=gen_tcp:listen(0,[binary,{active,false}]),{ok,OldP}=inet:port(OldL),
            ok=prim_inet:connect(W,{127,0,0,1},OldP,3000),
            {ok,OldA}=gen_tcp:accept(OldL,3000),
            ok=gen_tcp:send(OldA,<<"original">>),OriginalRead=prim_inet:recv(W,0,3000),
            gen_tcp:close(OldA),gen_tcp:close(OldL),OriginalRead;
        listener ->
            ok=prim_inet:listen(W,5),
            {ok,OldC}=gen_tcp:connect({127,0,0,1},OriginalPort,[binary,{active,false}],3000),
            {ok,OldA}=prim_inet:accept(W,3000),
            ok=gen_tcp:send(OldC,<<"original">>),OriginalRead=prim_inet:recv(OldA,0,3000),
            prim_inet:close(OldA),gen_tcp:close(OldC),OriginalRead
    end,
    io:format("ROLE_~p=~0p~n",[Kind,{Names,Read,Restored,prim_inet:getfd(W) =:= {ok,F0}}]),
    prim_inet:close(W),clean(L,C,A).

pending_accept() -> pending_accept(false),pending_accept(true).
pending_accept(Immediate) ->
    {ok,W}=gen_tcp:listen(0,[binary,{active,false}]),
    {ok,P0}=inet:port(W),{ok,F0}=prim_inet:getfd(W),{L,C,A,F}=pair(),
    {ok,Ref}=prim_inet:async_accept(W,1000),
    [1]=port_control(W,16#03f1a30d,<<1,1,F:32,1:32>>),
    ok=gen_tcp:send(A,<<"replacement">>),
    %% tcp_inet_timeout dispatches on the current descriptor state. After
    %% FDOPEN selects CONNECTED, the old single-accept timer does not consume
    %% its token. The old readiness event later selects tcp_recv instead.
    Before=case Immediate of
        true -> unchecked;
        false -> receive {inet_async,W,Ref,V0} -> {early,V0} after 3000 -> waiting end
    end,
    {ok,OldC}=gen_tcp:connect({127,0,0,1},P0,[binary,{active,false}],3000),
    Original=receive {inet_async,W,Ref,V} -> V after 3000 -> missing end,
    io:format("ACCEPT_ROLE_~p=~0p~n",[Immediate,{Before,Original}]),
    [1]=port_control(W,16#03f1a30d,<<1,1,F0:32,1:32>>),
    prim_inet:close(W),gen_tcp:close(OldC),clean(L,C,A).

datagram() -> datagram(false),datagram(true).
datagram(OldReady) ->
    {ok,W}=gen_udp:open(0,[binary,{active,false}]),
    {ok,P0}=inet:port(W),{ok,F0}=prim_inet:getfd(W),OriginalName=prim_inet:sockname(W),
    {ok,Donor}=gen_udp:open(0,[binary,{active,false}]),
    {ok,P}=inet:port(Donor),{ok,F}=prim_inet:getfd(Donor),
    {ok,Sender}=gen_udp:open(0,[binary,{active,false}]),{ok,SenderPort}=inet:port(Sender),
    [1,R1,R0]=port_control(W,16#03f1a33c,<<1000:32,0:32>>),Ref=(R1 bsl 8) bor R0,
    [1]=port_control(W,16#03f1a30d,<<1,2,F:32,1:32>>),
    ok=gen_udp:send(Sender,{127,0,0,1},P,<<"replacement">>),
    case OldReady of true -> ok=gen_udp:send(Sender,{127,0,0,1},P0,<<"original">>); false -> ok end,
    Original=receive
        {inet_async,W,Ref,{ok,[1,H,L,127,0,0,1|Data]}} ->
            {ok,iolist_to_binary(Data),((H bsl 8) bor L) =:= SenderPort};
        {inet_async,W,Ref,Error} -> Error
    after 3000 -> missing end,
    Later=case Original of
        {ok,<<"replacement">>,true} -> consumed;
        _ -> {ok,{{127,0,0,1},SenderPort,Data2}}=prim_inet:recvfrom(W,0,3000),{ok,Data2}
    end,
    Names=prim_inet:sockname(W) =:= prim_inet:sockname(Donor),
    [1]=port_control(W,16#03f1a30d,<<1,2,F0:32,1:32>>),
    %% Restore the selected ordinal before close. No assertion is made here
    %% about unsolicited callbacks after the original receive has retired.
    Restored=prim_inet:sockname(W) =:= OriginalName,
    prim_inet:close(W),
    ok=gen_udp:send(Sender,{127,0,0,1},P,<<"donor-stays">>),
    {ok,{{127,0,0,1},SenderPort,<<"donor-stays">>}}=gen_udp:recv(Donor,0,3000),
    io:format("DATAGRAM_ROLE_~p=~0p~n",[OldReady,{Original,Later,Names,Restored}]),
    gen_udp:close(Sender),gen_udp:close(Donor).

accept_options() ->
    {ok,L}=gen_tcp:listen(0,[list,{active,true},{packet,0}]),{ok,P}=inet:port(L),
    {ok,Ref}=prim_inet:async_accept(L,3000),
    %% tcp_inet_copy inherits the current framing at the accepted callback.
    %% Active is applied later by the loaded accept_opts wrapper, not by the
    %% raw async_accept result itself.
    ok=prim_inet:setopts(L,[{mode,binary},{packet,2}]),
    {ok,C}=gen_tcp:connect({127,0,0,1},P,[binary,{active,false}],3000),
    S=receive {inet_async,L,Ref,{ok,Accepted}} -> Accepted after 3000 -> error(missing_accept) end,
    Options=prim_inet:getopts(S,[mode,packet,active]),
    ok=gen_tcp:send(C,<<0,3,"one">>),Read=prim_inet:recv(S,0,3000),
    io:format("ACCEPT_OPTIONS=~0p~n",[{Options,Read}]),
    prim_inet:close(S),gen_tcp:close(C),gen_tcp:close(L).

active_roles() -> active_listener_role(),active_open_role().
active_listener_role() ->
    {ok,W}=gen_tcp:listen(0,[binary,{active,true}]),{L,C,A,F}=pair(),
    [1]=port_control(W,16#03f1a30d,<<1,1,F:32,1:32>>),
    {ok,[{active,Active}]}=prim_inet:getopts(W,[active]),
    ok=gen_tcp:send(A,<<"replacement">>),
    Before=receive {tcp,W,V0} -> {early,V0} after 100 -> quiet end,
    %% An unchanged active setting does not create a new READ selection.
    ok=prim_inet:setopts(W,[{active,true}]),
    Same=receive {tcp,W,V1} -> {early,V1} after 100 -> quiet end,
    ok=prim_inet:setopts(W,[{active,false}]),ok=prim_inet:setopts(W,[{active,true}]),
    Read=receive {tcp,W,V2} -> V2 after 3000 -> missing end,
    io:format("ACTIVE_LISTENER_ROLE=~0p~n",[{Active,Before,Same,Read}]),
    prim_inet:close(W),clean(L,C,A).
active_open_role() ->
    {L,W,A,F}=pair(),ok=prim_inet:setopts(W,[{active,true}]),
    {ok,Open}=prim_inet:open(tcp,inet,stream,[binary,{active,false}]),{ok,F0}=prim_inet:getfd(Open),
    [1]=port_control(W,16#03f1a30d,<<1,1,F0:32,1:32>>),
    ok=gen_tcp:send(A,<<"original">>),
    Before=receive
        {tcp,W,V0} -> {early,V0}; {tcp_error,W,Why} -> {error,Why}; {tcp_closed,W} -> closed
    after 100 -> quiet end,
    Live=is_list(erlang:port_info(W)),
    [1]=port_control(W,16#03f1a30d,<<1,1,F:32,1:32>>),
    Read=receive {tcp,W,V1} -> V1 after 3000 -> missing end,
    io:format("ACTIVE_OPEN_ROLE=~0p~n",[{Before,Live,Read}]),
    prim_inet:close(Open),clean(L,W,A).

active_pending_accept() -> active_pending_accept(passive),active_pending_accept(close).
active_pending_accept(NextMode) ->
    {ok,W}=gen_tcp:listen(0,[binary,{active,true}]),
    {ok,P0}=inet:port(W),{ok,F0}=prim_inet:getfd(W),{L,C,A,F}=pair(),
    {ok,Ref}=prim_inet:async_accept(W,1000),
    [1]=port_control(W,16#03f1a30d,<<1,1,F:32,1:32>>),
    ok=gen_tcp:send(A,<<"replacement">>),
    Before=receive X0 -> {early,X0} after 100 -> quiet end,
    {ok,OldC}=gen_tcp:connect({127,0,0,1},P0,[binary,{active,false}],3000),
    Input=receive
        {tcp,W,Bytes} -> {tcp,Bytes}; {inet_async,W,Ref,V0} -> {async,V0};
        Other0 -> {other,Other0}
    after 3000 -> missing end,
    ok=prim_inet:setopts(W,[{active,false}]),
    %% Active input leaves the original accept token in the driver's opt seat.
    [0|"ealready"]=port_control(W,16#03f1a32a,<<0:32,0:32>>),
    Next=case NextMode of
        passive ->
            ok=gen_tcp:send(A,<<"second">>),
            Reply=receive {inet_async,W,Ref,V1} -> V1; Other1 -> {other,Other1}
                after 3000 -> missing end,
            [1]=port_control(W,16#03f1a30d,<<1,1,F0:32,1:32>>),
            prim_inet:close(W),Reply;
        close ->
            [1]=port_control(W,16#03f1a30d,<<1,1,F0:32,1:32>>),
            prim_inet:close(W),
            receive {inet_async,W,Ref,V2} -> V2; Other2 -> {other,Other2}
                after 3000 -> missing end
    end,
    ok=gen_tcp:send(A,<<"donor">>),Donor=gen_tcp:recv(C,0,3000),
    io:format("ACTIVE_ACCEPT_~p=~0p~n",[NextMode,{Before,Input,Next,Donor}]),
    gen_tcp:close(OldC),clean(L,C,A).

%% Fresh active input selects the replacement without withdrawing the old
%% listener event. Passive restoration leaves that old event serving its token.
active_rearm_pending_accept() ->
    {ok,W}=gen_tcp:listen(0,[binary,{active,false}]),
    {ok,P0}=inet:port(W),{ok,F0}=prim_inet:getfd(W),{L,C,A,F}=pair(),
    {ok,Ref}=prim_inet:async_accept(W,1000),
    [1]=port_control(W,16#03f1a30d,<<1,1,F:32,1:32>>),
    ok=prim_inet:setopts(W,[{active,true}]),
    ok=gen_tcp:send(A,<<"fresh">>),
    Fresh=receive {tcp,W,B0} -> {tcp,B0}; Other0 -> {other,Other0}
        after 3000 -> missing end,
    ok=prim_inet:setopts(W,[{active,false}]),
    [0|"ealready"]=port_control(W,16#03f1a32a,<<0:32,0:32>>),
    ok=gen_tcp:send(A,<<"retained">>),
    Quiet=receive Early -> {early,Early} after 100 -> quiet end,
    {ok,OldC}=gen_tcp:connect({127,0,0,1},P0,[binary,{active,false}],3000),
    Retained=receive {inet_async,W,Ref,V} -> V; Other1 -> {other,Other1}
        after 3000 -> missing end,
    [1]=port_control(W,16#03f1a30d,<<1,1,F0:32,1:32>>),
    prim_inet:close(W),
    ok=gen_tcp:send(A,<<"donor">>),Donor=gen_tcp:recv(C,0,3000),
    io:format("ACTIVE_REARM_ACCEPT=~0p~n",[{Fresh,Quiet,Retained,Donor}]),
    gen_tcp:close(OldC),clean(L,C,A).

%% Multi-accept timers retain their own callbacks after current-role FDOPEN.
%% The last callback restores LISTENING even though the donor is connected.
multi_pending_accept() ->
    {ok,W}=gen_tcp:listen(0,[binary,{active,false}]),
    {ok,F0}=prim_inet:getfd(W), {L,C,A,F}=pair(),
    {ok,R1}=prim_inet:async_accept(W,1000),
    {ok,R2}=prim_inet:async_accept(W,1500),
    [1]=port_control(W,16#03f1a30d,<<1,1,F:32,1:32>>),
    First=receive {inet_async,W,R1,V1}->V1 after 3000->missing end,
    Second=receive {inet_async,W,R2,V2}->V2 after 3000->missing end,
    Status=port_control(W,16#03f1a310,<<>>),
    Read=port_control(W,16#03f1a32a,<<1000:32,0:32>>),
    [1]=port_control(W,16#03f1a30d,<<1,1,F0:32,1:32>>),
    ok=prim_inet:close(W), ok=gen_tcp:send(A,<<"donor">>),
    Donor=gen_tcp:recv(C,0,3000),
    io:format("MULTI_ROLE=~0p~n",[{First,Second,Status,Read,Donor}]),
    clean(L,C,A).


%% Timeout preserves an incomplete frame; the donor observes no kernel bytes.
setopts_input() -> setopts_input(buffered),setopts_input(once).
setopts_input(Kind) ->
    {L,C,A,F}=pair(),
    {ok,W}=prim_inet:fdopen(tcp,inet,stream,F),
    ok=prim_inet:setopts(W,[{mode,binary},{packet,line},{active,false}]),
    ok=gen_tcp:send(A,<<"held">>),
    {error,timeout}=prim_inet:recv(W,0,100),
    {error,timeout}=gen_tcp:recv(C,0,0),
    ok=prim_inet:setopts(W,[{active,true}]),
    Before=receive {tcp,W,_} -> unexpected_frame after 0 -> quiet end,
    case Kind of
        buffered -> ok=prim_inet:setopts(W,[{packet,0}]);
        once ->
            ok=prim_inet:setopts(W,[{active,false},{packet,0}]),
            ok=prim_inet:setopts(W,[{active,once}])
    end,
    Delivered=receive {tcp,W,Data} -> Data after 0 -> missing end,
    Mode=prim_inet:getopts(W,[active]),
    ok=prim_inet:close(W),
    io:format("SETOPTS_~p=~0p~n",[Kind,{Before,Delivered,Mode}]),
    clean(L,C,A).

%% Canonical Port calls retain inet_db's current backend selection.
wrapper_backend() ->
    {ok,L}=gen_tcp:listen(0,[binary,{active,false}]),
    Original=erlang:port_get_data(L),
    true=erlang:port_set_data(L,?MODULE),
    Direct={gen_tcp:accept(L,0),gen_tcp:recv(L,2,0)},
    AcceptFun=fun gen_tcp:accept/2,
    RecvFun=fun gen_tcp:recv/3,
    Fun={invoke_accept(AcceptFun,L,0),invoke_recv(RecvFun,L,2,0)},
    Dynamic={wrapper_apply(gen_tcp,accept,[L,0]),
             wrapper_apply(gen_tcp,recv,[L,2,0])},
    true=erlang:port_set_data(L,classic_descriptor_missing_backend),
    Missing={missing_backend(accept,[L,0]),
             missing_backend(recv,[L,2,0])},
    true=erlang:port_set_data(L,Original),
    Paths=code:get_path(),
    code:unstick_mod(gen_tcp),
    code:delete(gen_tcp),
    code:purge(gen_tcp),
    true=code:set_path([]),
    Absent=try
        {missing_wrapper(accept,[L,0]),missing_wrapper(recv,[L,2,0])}
    after
        true=code:set_path(Paths)
    end,
    ok=gen_tcp:close(L),
    io:format("WRAPPER_BACKEND=~0p~n",[{Direct,Fun,Dynamic,Missing,Absent}]).

%% UDP Port receives select the actual backend before consuming any packet.
wrapper_udp_backend() ->
    {ok,S}=gen_udp:open(0,[binary,{active,false}]),{ok,P}=inet:port(S),
    {ok,Sender}=gen_udp:open(0,[binary,{active,false}]),
    Original=erlang:port_get_data(S),
    ok=gen_udp:send(Sender,{127,0,0,1},P,<<"kept">>),
    try
        true=erlang:port_set_data(S,?MODULE),
        Direct={gen_udp:recv(S,2),gen_udp:recv(S,3,0)},
        {{backend_recv2,true,2},{backend_recv,true,3,0}}=Direct,
        Recv2=fun gen_udp:recv/2,Recv3=fun gen_udp:recv/3,
        Fun={invoke_recv2(Recv2,S,4),invoke_recv(Recv3,S,5,0)},
        Dynamic={wrapper_apply(gen_udp,recv,[S,6]),
                 wrapper_apply(gen_udp,recv,[S,7,0])},
        true=erlang:port_set_data(S,classic_descriptor_missing_backend),
        Missing={udp_missing_backend([S,8]),udp_missing_backend([S,9,0])},
        true=erlang:port_set_data(S,Original),
        Paths=code:get_path(),
        code:unstick_mod(gen_udp),code:delete(gen_udp),code:purge(gen_udp),
        true=code:set_path([]),
        Absent=try
            {udp_missing_wrapper([S,10]),udp_missing_wrapper([S,11,0])}
        after
            true=code:set_path(Paths)
        end,
        {ok,{{127,0,0,1},_,<<"kept">>}}=gen_udp:recv(S,0,3000),
        io:format("WRAPPER_UDP_BACKEND=~0p~n",[{Direct,Fun,Dynamic,Missing,Absent,true}])
    after
        true=erlang:port_set_data(S,Original),
        gen_udp:close(S),gen_udp:close(Sender)
    end.

udp_missing_backend(Arguments) ->
    try wrapper_apply(gen_udp,recv,Arguments) of
        Unexpected -> {unexpected_return,Unexpected}
    catch
        error:undef:Stack ->
            [{classic_descriptor_missing_backend,recv,Arguments,[]}|_]=Stack,
            undef
    end.

udp_missing_wrapper(Arguments) ->
    try wrapper_apply(gen_udp,recv,Arguments) of
        Unexpected -> {unexpected_return,Unexpected}
    catch
        error:undef:Stack ->
            [{gen_udp,recv,Arguments,[]}|_]=Stack,
            undef
    end.

%% Unknown exported parameters retain real call_fun instructions.
invoke_accept(Fun,Socket,Timeout) -> Fun(Socket,Timeout).
invoke_recv(Fun,Socket,Length,Timeout) -> Fun(Socket,Length,Timeout).
invoke_recv2(Fun,Socket,Length) -> Fun(Socket,Length).

wrapper_apply(Module,Function,Arguments) ->
    erlang:apply(Module,Function,Arguments).

missing_backend(Function,Arguments) ->
    try wrapper_apply(gen_tcp,Function,Arguments) of
        Unexpected -> {unexpected_return,Unexpected}
    catch
        error:undef:Stack ->
            [{classic_descriptor_missing_backend,Function,Arguments,[]}|_]=Stack,
            undef
    end.

missing_wrapper(Function,Arguments) ->
    try wrapper_apply(gen_tcp,Function,Arguments) of
        Unexpected -> {unexpected_return,Unexpected}
    catch
        error:undef:Stack ->
            [{gen_tcp,Function,Arguments,[]}|_]=Stack,
            undef
    end.

accept(Socket,Timeout) -> {backend_accept,is_port(Socket),Timeout}.
recv(Socket,Length) -> {backend_recv2,is_port(Socket),Length}.
recv(Socket,Length,Timeout) -> {backend_recv,is_port(Socket),Length,Timeout}.

%% An AF_UNIX donor keeps output blocked until its real peer reads. TCP ACKs
%% cannot make this old FD_WRITE selection ready on their own. A separate full
%% TCP backlog keeps the newly current CONNECT descriptor unready.
connect_output() -> connect_output_ready(false),connect_output_ready(true).
connect_output_ready(Ready) ->
    Total=1048576,
    Path=filename:join(filename:dirname(code:which(?MODULE)),
        "connect-output-"++integer_to_list(erlang:unique_integer([positive]))),
    {ok,L}=gen_tcp:listen(0,[binary,{active,false},{buffer,Total},{ifaddr,{local,Path}}]),
    {ok,C}=gen_tcp:connect({local,Path},0,[binary,{active,false}],3000),
    {ok,A}=gen_tcp:accept(L,3000),{ok,F}=prim_inet:getfd(C),Parent=self(),
    {Pid,M}=spawn_monitor(fun() ->
        {ok,W}=prim_inet:fdopen(tcp,local,stream,F),
        ok=prim_inet:setopts(W,[{mode,binary},{active,false},{sndbuf,1024}]),
        true=erlang:port_command(W,binary:copy(<<113>>,Total),[nosuspend]),
        {ok,S}=prim_inet:open(tcp,inet,stream,[binary,{active,false}]),
        {ok,F0}=prim_inet:getfd(S),
        [1]=erlang:port_control(W,16#03f1a30d,<<1,1,F0:32,1:32>>),
        {queue_size,Q}=erlang:port_info(W,queue_size),true=(Q>0 andalso Q<Total),
        Parent!{connect_armed,self(),W},receive connect_go->ok end,
        {ok,Full}=gen_tcp:listen(0,[binary,{active,false},{backlog,0}]),
        {ok,FP}=inet:port(Full),
        {ok,_Occupied}=gen_tcp:connect({127,0,0,1},FP,[binary,{active,false}],3000),
        [1,H,Lo]=erlang:port_control(W,16#03f1a303,<<1000:32,1,FP:16,127,0,0,1>>),
        Ref=(H bsl 8) bor Lo,
        Outcome=receive {inet_async,W,Ref,Value}->Value after 3000->missing end,
        Peer=prim_inet:peername(W),
        %% Restore the actual old selection before terminal owner retirement.
        %% Ordinary close can wait on the original busy output flag here.
        [1]=erlang:port_control(W,16#03f1a30d,<<5,1,F:32,1:32>>),
        Parent!{connect_result,self(),Outcome,Peer},receive connect_stop->ok end
    end),
    receive {connect_armed,Pid,W} ->
        PM=erlang:monitor(port,W),
        case Ready of
            true -> {ok,Old}=gen_tcp:recv(A,0,3000),true=(byte_size(Old)>0);
            false -> ok
        end,
        Pid!connect_go,
        {Outcome,Peer}=receive
            {connect_result,Pid,Value,Name}->{Value,Name}
        after 5000->error(connect_result_timeout) end,
        exit(Pid,kill),
        receive {'DOWN',M,process,Pid,killed}->ok after 3000->error(connect_owner_timeout) end,
        receive {'DOWN',PM,port,W,_}->ok after 3000->error(connect_port_timeout) end,
        ok=gen_tcp:send(C,<<"alive">>),
        ok=connect_output_alive(A,<<>>,Total+5),
        io:format("CONNECT_OUTPUT_~p=~0p~n",[Ready,{Outcome,Peer,true}])
    after 5000->error(connect_armed_timeout) end,
    gen_tcp:close(C),gen_tcp:close(A),gen_tcp:close(L),ok=file:delete(Path).

%% Owner teardown may flush or discard queued bytes. Cleanup validates the
%% original payload prefix and bounds it by the single admitted command before
%% observing the donor's marker; it does not assert a terminal flush policy.
connect_output_alive(A,Acc,Limit) ->
    case Acc of
        <<Prefix:(byte_size(Acc)-5)/binary,"alive">> when byte_size(Acc)>=5 ->
            true=(Prefix=:=binary:copy(<<113>>,byte_size(Prefix))),ok;
        _ ->
            true=(byte_size(Acc)<Limit),
            {ok,B}=gen_tcp:recv(A,0,3000),
            true=(byte_size(Acc)+byte_size(B)=<Limit),
            connect_output_alive(A,<<Acc/binary,B/binary>>,Limit)
    end.

%% CONNECT infinity preserves the existing driver alarm. A busy-send timer
%% therefore enters tcp_inet_timeout through the current Connecting role,
%% not through its original connected send callback.
connect_inherited_alarm() ->
    Total=1048576,
    Path=filename:join(filename:dirname(code:which(?MODULE)),
        "busy-alarm-"++integer_to_list(erlang:unique_integer([positive]))),
    {ok,L}=gen_tcp:listen(0,[binary,{active,false},{buffer,Total},{ifaddr,{local,Path}}]),
    {ok,C}=gen_tcp:connect({local,Path},0,[binary,{active,false}],3000),
    {ok,A}=gen_tcp:accept(L,3000),{ok,F}=prim_inet:getfd(C),Parent=self(),
    {Pid,M}=spawn_monitor(fun() ->
        {ok,W}=prim_inet:fdopen(tcp,local,stream,F),
        ok=prim_inet:setopts(W,[{mode,binary},{active,false},{sndbuf,1024}]),
        {ok,S}=prim_inet:open(tcp,inet,stream,[binary,{active,false}]),
        {ok,F0}=prim_inet:getfd(S),
        {ok,Full}=gen_tcp:listen(0,[binary,{active,false},{backlog,0}]),
        {ok,FP}=inet:port(Full),
        {ok,_Occupied}=gen_tcp:connect({127,0,0,1},FP,[binary,{active,false}],3000),
        FirstRef=make_ref(),FirstTag=term_to_binary(FirstRef,[local]),
        true=erlang:port_command(W,[<<(byte_size(FirstTag)):16,FirstTag/binary>>,
            binary:copy(<<113>>,Total)],[nosuspend]),
        First=receive {inet_reply,W,V1,FirstRef}->V1 after 3000->missing end,
        ok=First,
        {queue_size,Q}=erlang:port_info(W,queue_size),true=(Q>0 andalso Q<Total),
        ok=prim_inet:setopts(W,[{high_watermark,1},{low_watermark,0},{send_timeout,1000}]),
        SendRef=make_ref(),SendTag=term_to_binary(SendRef,[local]),
        true=erlang:port_command(W,[<<(byte_size(SendTag)):16,SendTag/binary>>,<<"qqqq">>],[nosuspend]),
        false=erlang:port_command(W,<<>>,[nosuspend]),
        [1]=erlang:port_control(W,16#03f1a30d,<<1,1,F0:32,1:32>>),
        [1,H,Lo]=erlang:port_control(W,16#03f1a303,<<16#ffffffff:32,1,FP:16,127,0,0,1>>),
        Ref=(H bsl 8) bor Lo,Parent!{alarm_armed,self(),W},
        Outcome=receive {inet_async,W,Ref,V2}->V2 after 3000->missing end,
        SendReply=receive {inet_reply,W,V3,SendRef}->V3 after 0->pending end,
        Queue=erlang:port_info(W,queue_size),Peer=prim_inet:peername(W),
        TcpDonor=prim_inet:getfd(S) =:= {ok,F0},
        [1]=erlang:port_control(W,16#03f1a30d,<<5,1,F:32,1:32>>),
        Parent!{alarm_result,self(),{First,Outcome,SendReply,Queue,Peer,TcpDonor}},
        receive alarm_stop->ok end
    end),
    receive {alarm_armed,Pid,W} ->
        PM=monitor(port,W),
        Result=receive {alarm_result,Pid,Value}->Value
            after 5000->error(alarm_result_timeout) end,
        io:format("INHERITED_BUSY_ALARM=~0p~n",[Result]),
        exit(Pid,kill),
        receive {'DOWN',M,process,Pid,killed}->ok after 3000->error(alarm_owner_timeout) end,
        receive {'DOWN',PM,port,W,_}->ok after 3000->error(alarm_port_timeout) end,
        {ok,F}=prim_inet:getfd(C),ok=gen_tcp:send(C,<<"alive">>),
        ok=connect_output_alive(A,<<>>,Total+4+5),
        io:format("INHERITED_BUSY_DONOR=~0p~n",[true])
    after 5000->error(alarm_armed_timeout) end,
    gen_tcp:close(C),gen_tcp:close(A),gen_tcp:close(L),ok=file:delete(Path).

%% A passive prebound timeout-close clears this Port's queue and selection,
%% while erl_inet_close retains the borrowed descriptor and Connected state.
timeout_close() ->
    Total=1048576,
    Path=filename:join(filename:dirname(code:which(?MODULE)),
        "timeout-close-"++integer_to_list(erlang:unique_integer([positive]))),
    {ok,L}=gen_tcp:listen(0,[binary,{active,false},{buffer,Total},{ifaddr,{local,Path}}]),
    {ok,C}=gen_tcp:connect({local,Path},0,[binary,{active,false}],3000),
    {ok,A}=gen_tcp:accept(L,3000),{ok,F}=prim_inet:getfd(C),
    {ok,W}=prim_inet:fdopen(tcp,local,stream,F),
    ok=prim_inet:setopts(W,[{mode,binary},{active,false},{sndbuf,1024}]),
    Status=prim_inet:getstatus(W),
    FirstRef=make_ref(),FirstTag=term_to_binary(FirstRef,[local]),
    true=erlang:port_command(W,[<<(byte_size(FirstTag)):16,FirstTag/binary>>,
        binary:copy(<<113>>,Total)],[nosuspend]),
    ok=receive {inet_reply,W,V1,FirstRef}->V1 after 3000->missing end,
    {queue_size,Q}=erlang:port_info(W,queue_size),true=(Q>0 andalso Q<Total),
    Physical=Total-Q,
    ok=prim_inet:setopts(W,[{high_watermark,1},{low_watermark,0},
        {send_timeout,1000},{send_timeout_close,true}]),
    SendRef=make_ref(),SendTag=term_to_binary(SendRef,[local]),
    true=erlang:port_command(W,[<<(byte_size(SendTag)):16,SendTag/binary>>,<<"stale">>],[nosuspend]),
    false=erlang:port_command(W,<<>>,[nosuspend]),
    Reply=receive {inet_reply,W,V2,SendRef}->V2 after 3000->missing end,
    Queue=erlang:port_info(W,queue_size),Fd=prim_inet:getfd(W) =:= {ok,F},
    SameStatus=prim_inet:getstatus(W) =:= Status,
    ok=prim_inet:setopts(W,[{send_timeout,infinity},{send_timeout_close,false}]),
    NextRef=make_ref(),NextTag=term_to_binary(NextRef,[local]),
    true=erlang:port_command(W,[<<(byte_size(NextTag)):16,NextTag/binary>>,<<"alive">>]),
    Next=receive {inet_reply,W,V3,NextRef}->V3 after 3000->missing end,
    io:format("TIMEOUT_CLOSE=~0p~n",[{Reply,Queue,Fd,SameStatus,Next}]),
    ok=timeout_close_bytes(A,<<>>,Physical),
    ok=prim_inet:close(W),
    {ok,F}=prim_inet:getfd(C),ok=gen_tcp:send(C,<<"donor">>),
    {ok,<<"donor">>}=gen_tcp:recv(A,5,3000),
    io:format("TIMEOUT_CLOSE_DONOR=~0p~n",[true]),
    gen_tcp:close(C),gen_tcp:close(A),gen_tcp:close(L),ok=file:delete(Path).

%% Active timeout-close uses driver exit only when exit_on_close is true.
%% Keep the original queue physically blocked until its timeout callback.
timeout_active() ->
    OldTrap=process_flag(trap_exit,true),
    timeout_active(false),timeout_active(true),
    process_flag(trap_exit,OldTrap),ok.
timeout_active(Exit) ->
    Total=1048576,
    Path=filename:join(filename:dirname(code:which(?MODULE)),
        "ta-"++integer_to_list(erlang:unique_integer([positive]))),
    {ok,L}=gen_tcp:listen(0,[binary,{active,false},{buffer,Total},{ifaddr,{local,Path}}]),
    {ok,C}=gen_tcp:connect({local,Path},0,[binary,{active,false}],3000),
    {ok,A}=gen_tcp:accept(L,3000),{ok,F}=prim_inet:getfd(C),
    {ok,W}=prim_inet:fdopen(tcp,local,stream,F),
    M=monitor(port,W),
    Observer=case Exit of true->timeout_active_observer(W);false->none end,
    ok=prim_inet:setopts(W,[{mode,binary},{active,true},{sndbuf,1024},
        {exit_on_close,Exit},{high_watermark,1},{low_watermark,0},
        {send_timeout,1000},{send_timeout_close,true}]),
    {ok,[{active,true},{exit_on_close,Exit}]}=prim_inet:getopts(W,[active,exit_on_close]),
    Status=prim_inet:getstatus(W),
    {R,Physical}=timeout_active_busy(W,Total),true=(Physical>0),
    Events=timeout_active_events(W,R,M,case Exit of true->down;false->2 end,[]),
    case Exit of
        false ->
            Same=(prim_inet:getfd(W)=:={ok,F}) andalso
                (prim_inet:getstatus(W)=:=Status),
            {R2,Physical2}=timeout_active_busy(W,Total),
            Reply2=receive {inet_reply,W,V2,R2}->V2 after 3000->missing end,
            ClosedAgain=receive {tcp_closed,W}->true after 3000->false end,
            {queue_size,0}=erlang:port_info(W,queue_size),
            ok=prim_inet:setopts(W,[{active,false},{send_timeout,infinity},
                {send_timeout_close,false}]),
            AliveRef=make_ref(),AliveTag=term_to_binary(AliveRef,[local]),
            true=erlang:port_command(W,[<<(byte_size(AliveTag)):16,AliveTag/binary>>,<<"alive">>]),
            ok=receive {inet_reply,W,V3,AliveRef}->V3 after 3000->missing end,
            ok=timeout_close_bytes(A,<<>>,Physical+Physical2),
            io:format("TIMEOUT_ACTIVE_false=~0p~n",[{Events,Reply2,ClosedAgain,Same}]),
            ok=prim_inet:close(W);
        true ->
            Gone=(erlang:port_info(W)=:=undefined),
            {ObserverPid,ObserverRef}=Observer,
            LinkedExit=receive {active_timeout_exit,ObserverPid,Reason}->Reason
                after 3000->missing end,
            receive {'DOWN',ObserverRef,process,ObserverPid,normal}->ok
                after 3000->error(observer_did_not_retire) end,
            Bytes=timeout_active_drain(A,<<>>,Total+5),
            Discarded=(Bytes=:=binary:copy(<<113>>,Physical)),
            OwnerUnlinked=receive {'EXIT',W,_}->false after 0->true end,
            io:format("TIMEOUT_ACTIVE_true=~0p~n",[{Events,LinkedExit,Gone,Discarded,OwnerUnlinked}])
    end,
    {ok,F}=prim_inet:getfd(C),ok=gen_tcp:send(C,<<"donor">>),
    {ok,<<"donor">>}=gen_tcp:recv(A,5,3000),
    io:format("TIMEOUT_ACTIVE_DONOR_~p=~0p~n",[Exit,true]),
    gen_tcp:close(C),gen_tcp:close(A),gen_tcp:close(L),ok=file:delete(Path).

timeout_active_busy(W,Total) ->
    FirstRef=make_ref(),FirstTag=term_to_binary(FirstRef,[local]),
    true=erlang:port_command(W,[<<(byte_size(FirstTag)):16,FirstTag/binary>>,
        binary:copy(<<113>>,Total)],[nosuspend]),
    ok=receive {inet_reply,W,V1,FirstRef}->V1 after 3000->missing end,
    {queue_size,Q}=erlang:port_info(W,queue_size),true=(Q>0 andalso Q=<Total),
    R=make_ref(),Tag=term_to_binary(R,[local]),
    true=erlang:port_command(W,[<<(byte_size(Tag)):16,Tag/binary>>,<<"stale">>],[nosuspend]),
    false=erlang:port_command(W,<<>>,[nosuspend]),
    {R,Total-Q}.

timeout_active_events(_,_,_,0,Events) -> lists:reverse(Events);
timeout_active_events(W,R,M,N,Events) ->
    Event=receive
        {inet_reply,W,V,R}->{reply,V};
        {tcp_closed,W}->closed;
        {'EXIT',W,Reason}->{exit,Reason};
        {'DOWN',M,port,W,Reason}->{down,Reason}
    after 3000 -> error({missing_active_timeout_event,N,lists:reverse(Events),erlang:port_info(W,links)}) end,
    case {N,Event} of
        {down,{down,_}}->lists:reverse([Event|Events]);
        {down,_}->timeout_active_events(W,R,M,down,[Event|Events]);
        _->timeout_active_events(W,R,M,N-1,[Event|Events])
    end.

%% driver_exit unlinks the connected owner. A separate real link remains.
timeout_active_observer(W) ->
    Parent=self(),
    {P,M}=spawn_monitor(fun()->
        process_flag(trap_exit,true),true=link(W),Parent!{active_timeout_linked,self()},
        receive {'EXIT',W,Reason}->Parent!{active_timeout_exit,self(),Reason}
        after 3000->exit(missing_linked_exit) end
    end),
    receive {active_timeout_linked,P}->{P,M} after 3000->error(observer_not_linked) end.

timeout_active_drain(A,Acc,Expected) when byte_size(Acc)<Expected ->
    case gen_tcp:recv(A,0,3000) of
        {ok,B}->timeout_active_drain(A,<<Acc/binary,B/binary>>,Expected);
        {error,timeout}->Acc
    end;
timeout_active_drain(_,Acc,_) -> Acc.

timeout_close_bytes(A,Acc,Physical) ->
    case Acc of
        <<Prefix:Physical/binary,"alive">> ->
            true=(Prefix=:=binary:copy(<<113>>,Physical)),ok;
        _ ->
            true=(byte_size(Acc)<Physical+5),
            {ok,B}=gen_tcp:recv(A,0,3000),
            true=(byte_size(Acc)+byte_size(B)=<Physical+5),
            timeout_close_bytes(A,<<Acc/binary,B/binary>>,Physical)
    end.

%% A retired wrapper leaves its real Unix donor's kernel queue full. The
%% donor's own driver queue is still empty when its first command is admitted.
output_reply() -> output_reply(normal).
output_command_trapped() -> output_reply(trapped).
output_command_killed() -> output_reply(killed).
output_reply(Mode) ->
    Total=1048576,
    Path=filename:join(filename:dirname(code:which(?MODULE)),
        "output-reply-"++integer_to_list(erlang:unique_integer([positive]))),
    {ok,L}=gen_tcp:listen(0,[binary,{active,false},{buffer,Total},{ifaddr,{local,Path}}]),
    {ok,C}=gen_tcp:connect({local,Path},0,[binary,{active,false}],3000),
    {ok,A}=gen_tcp:accept(L,3000),{ok,F}=prim_inet:getfd(C),Parent=self(),
    {Writer,WM}=spawn_monitor(fun() ->
        {ok,W}=prim_inet:fdopen(tcp,local,stream,F),
        ok=prim_inet:setopts(W,[{mode,binary},{active,false},{sndbuf,1024}]),
        true=erlang:port_command(W,binary:copy(<<113>>,Total),[nosuspend]),
        {queue_size,Q}=erlang:port_info(W,queue_size),true=(Q>0 andalso Q<Total),
        %% Clear only this wrapper's queued tail using the original prebound
        %% CONNECT timeout. The donor's full kernel queue remains untouched.
        {ok,S}=prim_inet:open(tcp,inet,stream,[binary,{active,false}]),
        {ok,F0}=prim_inet:getfd(S),
        [1]=erlang:port_control(W,16#03f1a30d,<<1,1,F0:32,1:32>>),
        {ok,Full}=gen_tcp:listen(0,[binary,{active,false},{backlog,0}]),
        {ok,FP}=inet:port(Full),
        {ok,_Occupied}=gen_tcp:connect({127,0,0,1},FP,[binary,{active,false}],3000),
        [1,H,Lo]=erlang:port_control(W,16#03f1a303,<<1000:32,1,FP:16,127,0,0,1>>),
        Ref=(H bsl 8) bor Lo,
        receive {inet_async,W,Ref,{error,timeout}}->ok after 3000->error(fill_clear_timeout) end,
        [1]=erlang:port_control(W,16#03f1a30d,<<5,1,F:32,1:32>>),
        {queue_size,0}=erlang:port_info(W,queue_size),
        Parent!{output_filled,self(),W},receive stop->ok end
    end),
    receive {output_filled,Writer,W} ->
        PM=monitor(port,W),exit(Writer,kill),
        receive {'DOWN',WM,process,Writer,killed}->ok after 3000->error(fill_owner_timeout) end,
        receive {'DOWN',PM,port,W,_}->ok after 3000->error(fill_port_timeout) end
    after 3000->error(fill_timeout) end,
    First=gen_tcp:send(C,<<"one">>),
    ok=inet:setopts(C,[{high_watermark,1},{low_watermark,0},{send_timeout,0}]),
    Zero=gen_tcp:send(C,<<"two">>),
    ok=inet:setopts(C,[{send_timeout,infinity}]),
    {Sender,SM}=spawn_monitor(fun() ->
        Ref=monitor(port,C),Tag=term_to_binary(Ref,[local]),
        true=erlang:port_command(C,[<<(byte_size(Tag)):16,Tag/binary>>,<<"alive">>]),
        Parent!{output_busy,self()},
        Result=receive {inet_reply,C,Value,Ref}->Value after 3000->missing end,
        demonitor(Ref,[flush]),Parent!{output_reply,self(),Result}
    end),
    receive {output_busy,Sender}->ok after 3000->error(busy_admission_timeout) end,
    NoSuspend=erlang:port_command(C,<<>>,[nosuspend]),
    Quiet=receive {output_reply,Sender,Early}->{early,Early} after 0->quiet end,
    %% The original busy append remains separately owned by Sender. A new
    %% ordinary command parks before its callback can replace that reply.
    Command=case Mode of
        normal -> none;
        _ ->
            {CW,CM}=spawn_monitor(fun() ->
                process_flag(trap_exit,true),
                output_command_repeat(C,3),
                receive {'EXIT',Parent,busy_exit}->ok
                after 3000->error(command_exit_missing) end,
                Parent!{command_done,self()}
            end),
            ok=output_command_suspended(CW,erlang:monotonic_time(millisecond)+3000),
            case Mode of
                trapped -> true=exit(CW,busy_exit);
                killed ->
                    true=exit(CW,kill),
                    receive {'DOWN',CM,process,CW,killed}->ok
                    after 3000->error(command_kill_missing) end
            end,
            {CW,CM}
    end,
    Tail=case Mode of
        trapped -> <<"onetwoaliveretryretryretry">>;
        _ -> <<"onetwoalive">>
    end,
    ok=output_reply_bytes(A,<<>>,Total+byte_size(Tail),Tail),
    CommandResult=case {Mode,Command} of
        {normal,none} -> none;
        {killed,_} -> killed;
        {trapped,{CW1,CM1}} ->
            receive {command_done,CW1}->ok after 3000->error(command_done_missing) end,
            receive {'DOWN',CM1,process,CW1,normal}->ok
            after 3000->error(command_retirement_missing) end
    end,
    Result=receive {output_reply,Sender,Value}->Value after 3000->missing end,
    receive {'DOWN',SM,process,Sender,normal}->ok after 3000->error(sender_timeout) end,
    case Mode of
        normal -> io:format("OUTPUT_REPLY=~0p~n",[{First,Zero,NoSuspend,Quiet,Result,true}]);
        _ -> io:format("OUTPUT_COMMAND_~p=~0p~n",[Mode,{First,Zero,NoSuspend,Quiet,Result,CommandResult}])
    end,
    gen_tcp:close(C),gen_tcp:close(A),gen_tcp:close(L),ok=file:delete(Path).

output_command_repeat(_,0) -> ok;
output_command_repeat(C,N) ->
    ok=gen_tcp:send(C,<<"retry">>),
    output_command_repeat(C,N-1).

output_command_suspended(W,D) ->
    case process_info(W,status) of
        {status,suspended} -> ok;
        Other ->
            case erlang:monotonic_time(millisecond)<D of
                true -> erlang:yield(),output_command_suspended(W,D);
                false -> error({command_not_suspended,Other})
            end
    end.

output_reply_bytes(A,Acc,Limit,Tail) ->
    Size=byte_size(Tail),
    case Acc of
        <<Prefix:(byte_size(Acc)-Size)/binary,Tail:Size/binary>> when byte_size(Acc)>=Size ->
            true=(Prefix=:=binary:copy(<<113>>,byte_size(Prefix))),ok;
        _ ->
            true=(byte_size(Acc)<Limit),
            {ok,B}=gen_tcp:recv(A,0,3000),
            true=(byte_size(Acc)+byte_size(B)=<Limit),
            output_reply_bytes(A,<<Acc/binary,B/binary>>,Limit,Tail)
    end.

%% An owned timeout must retire the actual fd while its Port stays reusable.
timeout_owned() ->
    Total=1048576,
    Path=filename:join(filename:dirname(code:which(?MODULE)),
        "owned-"++integer_to_list(erlang:unique_integer([positive]))),
    {ok,L}=gen_tcp:listen(0,[binary,{active,false},{buffer,Total},{ifaddr,{local,Path}}]),
    {ok,W}=gen_tcp:connect({local,Path},0,[binary,{active,false}],3000),
    {ok,A}=gen_tcp:accept(L,3000),
    ok=prim_inet:setopts(W,[{mode,binary},{active,false},{sndbuf,1024}]),
    FirstRef=make_ref(),FirstTag=term_to_binary(FirstRef,[local]),
    true=erlang:port_command(W,[<<(byte_size(FirstTag)):16,FirstTag/binary>>,
        binary:copy(<<113>>,Total)],[nosuspend]),
    ok=receive {inet_reply,W,V1,FirstRef}->V1 after 3000->missing end,
    {queue_size,Q}=erlang:port_info(W,queue_size),true=(Q>0 andalso Q<Total),
    Physical=Total-Q,
    ok=prim_inet:setopts(W,[{high_watermark,1},{low_watermark,0},
        {send_timeout,1000},{send_timeout_close,true}]),
    Ref=make_ref(),Tag=term_to_binary(Ref,[local]),
    true=erlang:port_command(W,[<<(byte_size(Tag)):16,Tag/binary>>,<<"stale">>],[nosuspend]),
    false=erlang:port_command(W,<<>>,[nosuspend]),
    Reply=receive {inet_reply,W,V2,Ref}->V2 after 3000->missing end,
    io:format("OWNED_TIMEOUT=~0p~n",[{Reply,erlang:port_info(W,queue_size),
        prim_inet:getfd(W),prim_inet:getstatus(W),erlang:port_info(W,connected)=:={connected,self()}}]),
    ok=timeout_owned_eof(A,<<>>,Physical),
    io:format("OWNED_EOF=true~n",[]),
    {L2,C2,A2,F2}=pair(),
    [1]=port_control(W,16#03f1a30d,<<1,1,F2:32,1:32>>),
    ok=gen_tcp:send(A2,<<"new">>),
    Read=prim_inet:recv(W,3,3000),
    NewRef=make_ref(),NewTag=term_to_binary(NewRef,[local]),
    true=erlang:port_command(W,[<<(byte_size(NewTag)):16,NewTag/binary>>,<<"alive">>]),
    Next=receive {inet_reply,W,V3,NewRef}->V3 after 3000->missing end,
    {ok,<<"alive">>}=gen_tcp:recv(A2,5,3000),
    io:format("OWNED_REUSE=~0p~n",[{prim_inet:getfd(W)=:={ok,F2},Read,Next}]),
    ok=prim_inet:close(W),
    {ok,F2}=prim_inet:getfd(C2),ok=gen_tcp:send(C2,<<"donor">>),
    {ok,<<"donor">>}=gen_tcp:recv(A2,5,3000),
    io:format("OWNED_DONOR=true~n",[]),
    clean(L2,C2,A2),gen_tcp:close(A),gen_tcp:close(L),ok=file:delete(Path).

timeout_owned_eof(A,Acc,Physical) ->
    case gen_tcp:recv(A,0,3000) of
        {ok,B}->
            true=(byte_size(Acc)+byte_size(B)=<Physical),
            timeout_owned_eof(A,<<Acc/binary,B/binary>>,Physical);
        {error,closed}->true=(Acc=:=binary:copy(<<113>>,Physical)),ok;
        Other->error({owned_peer_eof,Other,byte_size(Acc),Physical})
    end.

%% Owned timeout shares the original active notice/exit contract, but must
%% physically release its fd before a surviving Port can attach a donor.
timeout_owned_active() ->
    OldTrap=process_flag(trap_exit,true),
    timeout_owned_active(false),timeout_owned_active(true),
    process_flag(trap_exit,OldTrap),ok.

timeout_owned_active(Exit) ->
    Total=1048576,
    Path=filename:join(filename:dirname(code:which(?MODULE)),
        "oa-"++integer_to_list(erlang:unique_integer([positive]))),
    {ok,L}=gen_tcp:listen(0,[binary,{active,false},{buffer,Total},{ifaddr,{local,Path}}]),
    {ok,W}=gen_tcp:connect({local,Path},0,[binary,{active,false}],3000),
    {ok,A}=gen_tcp:accept(L,3000),
    M=monitor(port,W),
    Observer=case Exit of true->timeout_active_observer(W);false->none end,
    ok=prim_inet:setopts(W,[{mode,binary},{active,true},{sndbuf,1024},
        {exit_on_close,Exit},{high_watermark,1},{low_watermark,0},
        {send_timeout,1000},{send_timeout_close,true}]),
    {ok,[{active,true},{exit_on_close,Exit}]}=prim_inet:getopts(W,[active,exit_on_close]),
    {R,Physical}=timeout_active_busy(W,Total),true=(Physical>0),
    Events=timeout_active_events(W,R,M,case Exit of true->down;false->2 end,[]),
    io:format("OWNED_ACTIVE_EVENTS_~p=~0p~n",[Exit,Events]),
    case Exit of
        false ->
            Absent={prim_inet:getfd(W),prim_inet:getstatus(W),
                erlang:port_info(W,connected)=:={connected,self()}},
            ok=timeout_owned_eof(A,<<>>,Physical),
            Path2=Path++"-d",
            {ok,L2}=gen_tcp:listen(0,[binary,{active,false},{buffer,Total},{ifaddr,{local,Path2}}]),
            {ok,C2}=gen_tcp:connect({local,Path2},0,[binary,{active,false}],3000),
            {ok,A2}=gen_tcp:accept(L2,3000),{ok,F2}=prim_inet:getfd(C2),
            [1]=port_control(W,16#03f1a30d,<<5,1,F2:32,1:32>>),
            ok=prim_inet:setopts(W,[{sndbuf,1024}]),
            {R2,Physical2}=timeout_active_busy(W,Total),true=(Physical2>0),
            Reply2=receive {inet_reply,W,V2,R2}->V2 after 3000->missing end,
            ClosedAgain=receive {tcp_closed,W}->true after 3000->false end,
            {queue_size,0}=erlang:port_info(W,queue_size),
            SameFd=(prim_inet:getfd(W)=:={ok,F2}),
            ok=prim_inet:setopts(W,[{active,false},{send_timeout,infinity},
                {send_timeout_close,false}]),
            ok=gen_tcp:send(A2,<<"new">>),
            Read=prim_inet:recv(W,3,3000),
            NewRef=make_ref(),NewTag=term_to_binary(NewRef,[local]),
            true=erlang:port_command(W,[<<(byte_size(NewTag)):16,NewTag/binary>>,<<"alive">>]),
            Next=receive {inet_reply,W,V3,NewRef}->V3 after 3000->missing end,
            ok=timeout_close_bytes(A2,<<>>,Physical2),
            ok=prim_inet:close(W),
            {ok,F2}=prim_inet:getfd(C2),ok=gen_tcp:send(C2,<<"donor">>),
            {ok,<<"donor">>}=gen_tcp:recv(A2,5,3000),
            io:format("OWNED_ACTIVE_false=~0p~n",[{Absent,Reply2,ClosedAgain,SameFd,Read,Next,true}]),
            clean(L2,C2,A2),ok=file:delete(Path2);
        true ->
            Gone=(erlang:port_info(W)=:=undefined),
            {ObserverPid,ObserverRef}=Observer,
            LinkedExit=receive {active_timeout_exit,ObserverPid,Reason}->Reason
                after 3000->missing end,
            receive {'DOWN',ObserverRef,process,ObserverPid,normal}->ok
                after 3000->error(observer_did_not_retire) end,
            ok=timeout_owned_eof(A,<<>>,Physical),
            OwnerUnlinked=receive {'EXIT',W,_}->false after 0->true end,
            io:format("OWNED_ACTIVE_true=~0p~n",[{LinkedExit,Gone,OwnerUnlinked,true}])
    end,
    gen_tcp:close(A),gen_tcp:close(L),ok=file:delete(Path).

%% FDOPEN preserves the original driver linger flag, not the donor option.
linger_flush() ->
    Total=1048576,
    P=filename:join(filename:dirname(code:which(?MODULE)),"linger"),
    {L1,C1,A1,F1}=linger_pair(P++"1",Total),
    {L2,C2,A2,F2}=linger_pair(P++"2",Total),
    {ok,W}=prim_inet:fdopen(tcp,local,stream,F1),
    ok=prim_inet:setopts(W,[{mode,binary},{active,false},{linger,{false,0}}]),
    ok=prim_inet:setopts(C2,[{linger,{true,0}},{sndbuf,1024}]),
    [1]=port_control(W,16#03f1a30d,<<5,1,F2:32,1:32>>),
    {ok,[{linger,{true,0}}]}=prim_inet:getopts(W,[linger]),
    R=make_ref(),T=term_to_binary(R,[local]),
    true=erlang:port_command(W,[<<(byte_size(T)):16,T/binary>>,binary:copy(<<113>>,Total)],[nosuspend]),
    ok=receive {inet_reply,W,V,R}->V after 3000->missing end,
    {queue_size,Q}=erlang:port_info(W,queue_size),true=(Q>0 andalso Q<Total),
    io:format("LINGER_QUEUE=~0p~n",[{Q>0,Total-Q>0}]),
    M=monitor(port,W),ok=prim_inet:close(W),
    receive {'DOWN',M,port,W,normal}->ok after 3000->error(close_missing) end,
    ok=linger_bytes(A2,<<>>,Total,Total-Q),
    ok=gen_tcp:send(C1,<<"old">>),{ok,<<"old">>}=gen_tcp:recv(A1,3,3000),
    ok=gen_tcp:send(C2,<<"alive">>),{ok,<<"alive">>}=gen_tcp:recv(A2,5,3000),
    io:format("LINGER_FLUSH={true,true,true}~n",[]),
    clean(L1,C1,A1),clean(L2,C2,A2),ok=file:delete(P++"1"),ok=file:delete(P++"2").

linger_pair(P,Total) ->
    {ok,L}=gen_tcp:listen(0,[binary,{active,false},{buffer,Total},{ifaddr,{local,P}}]),
    {ok,C}=gen_tcp:connect({local,P},0,[binary,{active,false}],3000),
    {ok,A}=gen_tcp:accept(L,3000),{ok,F}=prim_inet:getfd(C),{L,C,A,F}.

linger_bytes(_A,Acc,Total,_Physical) when byte_size(Acc)=:=Total ->
    true=(Acc=:=binary:copy(<<113>>,Total)),ok;
linger_bytes(A,Acc,Total,Physical) ->
    case gen_tcp:recv(A,0,3000) of
        {ok,B}->true=(byte_size(Acc)+byte_size(B)=<Total),
            linger_bytes(A,<<Acc/binary,B/binary>>,Total,Physical);
        Other->error({linger_flush,Other,byte_size(Acc),Total,Physical})
    end.

%% Only the original kill cause bypasses flushing; delivered killed is shared.
kill_flush() ->
    Old=process_flag(trap_exit,true),
    kill_flush(kill),kill_flush(killed),
    process_flag(trap_exit,Old),ok.

kill_flush(Reason) ->
    Total=1048576,
    P=filename:join(filename:dirname(code:which(?MODULE)),
        "kill-"++atom_to_list(Reason)),
    {L,W,A,_F}=linger_pair(P,Total),
    ok=prim_inet:setopts(W,[{sndbuf,1024},{linger,{false,0}}]),
    R=make_ref(),T=term_to_binary(R,[local]),
    true=erlang:port_command(W,[<<(byte_size(T)):16,T/binary>>,binary:copy(<<113>>,Total)],[nosuspend]),
    ok=receive {inet_reply,W,V,R}->V after 3000->missing end,
    {queue_size,Q}=erlang:port_info(W,queue_size),true=(Q>0 andalso Q<Total),
    Physical=Total-Q,true=(Physical>0),
    M=monitor(port,W),true=exit(W,Reason),
    E=receive {'EXIT',W,ER}->ER after 3000->missing end,
    D=receive {'DOWN',M,port,W,DR}->DR after 3000->missing end,
    io:format("KILL_EVENTS_~p=~0p~n",[Reason,{E,D}]),
    Expected=case Reason of kill->Physical;killed->Total end,
    ok=timeout_owned_eof(A,<<>>,Expected),
    io:format("KILL_BYTES_~p=true~n",[Reason]),
    gen_tcp:close(A),gen_tcp:close(L),ok=file:delete(P).

closing_flush() ->
    Old=process_flag(trap_exit,true),
    Total=1048576,
    P=filename:join(filename:dirname(code:which(?MODULE)),"closing-flush"),
    {L,W,A,_F}=linger_pair(P,Total),
    ok=prim_inet:setopts(W,[{sndbuf,1024},{linger,{false,0}}]),
    R=make_ref(),T=term_to_binary(R,[local]),
    true=erlang:port_command(W,[<<(byte_size(T)):16,T/binary>>,binary:copy(<<113>>,Total)],[nosuspend]),
    ok=receive {inet_reply,W,V,R}->V after 3000->missing end,
    {queue_size,Q}=erlang:port_info(W,queue_size),true=(Q>0 andalso Q<Total),
    Physical=Total-Q,true=(Physical>0),
    M=monitor(port,W),true=exit(W,killed),
    killed=receive {'EXIT',W,ER}->ER after 3000->missing end,
    killed=receive {'DOWN',M,port,W,DR}->DR after 3000->missing end,
    Listed=lists:member(W,erlang:ports()),
    Info=erlang:port_info(W),
    Metadata=case Info of
        I when is_list(I) ->
            proplists:get_value(name,I)=:="tcp_inet" andalso
            proplists:get_value(connected,I)=:=self() andalso
            proplists:get_value(links,I)=:=[];
        _ -> false
    end,
    Queue=erlang:port_info(W,queue_size)=:={queue_size,Q},
    Withdrawn=try erlang:port_command(W,<<>>,[nosuspend]),false
        catch error:badarg -> true end,
    io:format("CLOSING_PENDING=~0p~n",[{Listed,Metadata,Queue,Withdrawn}]),
    ok=timeout_owned_eof(A,<<>>,Total),
    io:format("CLOSING_DRAINED=~0p~n",[{not lists:member(W,erlang:ports()),
        erlang:port_info(W)=:=undefined}]),
    gen_tcp:close(A),gen_tcp:close(L),ok=file:delete(P),
    process_flag(trap_exit,Old),ok.


timeout_input() ->
    {L1,C1,A1,F1}=pair(), {L2,C2,A2,F2}=pair(),
    {ok,W}=prim_inet:fdopen(tcp,inet,stream,F1),
    ok=prim_inet:setopts(W,[{mode,binary},{packet,line},{active,false}]),
    ok=gen_tcp:send(A1,<<"held">>),
    {error,timeout}=prim_inet:recv(W,0,100),
    {error,timeout}=gen_tcp:recv(C1,0,0),
    Before=inet:getstat(W,[recv_oct,recv_cnt]),
    [1]=port_control(W,16#03f1a30d,<<1,1,F2:32,1:32>>),
    {ok,Ref}=prim_inet:async_recv(W,0,3000),
    ok=gen_tcp:send(A2,<<"\n">>),
    Read=receive {inet_async,W,Ref,V}->V after 3000->missing end,
    After=inet:getstat(W,[recv_oct,recv_cnt]),
    [1]=port_control(W,16#03f1a30d,<<1,1,F1:32,1:32>>),
    ok=prim_inet:close(W),
    ok=gen_tcp:send(C1,<<"first-alive">>),
    {ok,<<"first-alive">>}=gen_tcp:recv(A1,0,3000),
    ok=gen_tcp:send(C2,<<"second-alive">>),
    {ok,<<"second-alive">>}=gen_tcp:recv(A2,0,3000),
    io:format("TIMEOUT_INPUT=~0p~n",[{Before,Read,After,
        prim_inet:getfd(C1)=:={ok,F1},prim_inet:getfd(C2)=:={ok,F2}}]),
    clean(L1,C1,A1),clean(L2,C2,A2).


frame_stats() ->
    {L,C,A,_F}=pair(),
    ok=prim_inet:setopts(C,[{mode,binary},{packet,2},{active,once}]),
    ok=gen_tcp:send(A,<<0,3,"one",0,3,"two">>),
    <<"one">>=receive {tcp,C,One}->One after 3000->missing end,
    First=inet:getstat(C,[recv_oct,recv_cnt]),
    {ok,<<"two">>}=prim_inet:recv(C,0,3000),
    Second=inet:getstat(C,[recv_oct,recv_cnt]),
    ok=prim_inet:setopts(C,[{packet,line}]),
    ok=gen_tcp:send(A,<<"held">>),
    {error,timeout}=prim_inet:recv(C,0,100),
    Partial=inet:getstat(C,[recv_oct,recv_cnt]),
    ok=prim_inet:setopts(C,[{packet,0},{active,once}]),
    Held=receive {tcp,C,H}->H after 0->missing end,
    Buffered=inet:getstat(C,[recv_oct,recv_cnt]),
    {ok,[{active,false}]}=prim_inet:getopts(C,[active]),
    ok=prim_inet:setopts(C,[{packet,http_bin}]),
    ok=gen_tcp:send(A,<<"GET /">>),
    {error,timeout}=prim_inet:recv(C,0,100),
    HttpPartial=inet:getstat(C,[recv_oct,recv_cnt]),
    ok=gen_tcp:send(A,<<" HTTP/1.1\r\n\r\n">>),
    {ok,{http_request,'GET',{abs_path,<<"/">>},{1,1}}}=prim_inet:recv(C,0,3000),
    {ok,http_eoh}=prim_inet:recv(C,0,3000),
    Http=inet:getstat(C,[recv_oct,recv_cnt]),
    io:format("FRAME_STATS=~0p~n",[{First,Second,Partial,Held,Buffered,HttpPartial,Http}]),
    clean(L,C,A).
