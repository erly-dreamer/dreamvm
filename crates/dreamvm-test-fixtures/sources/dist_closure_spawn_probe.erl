%% Two-node differential fixture for remote closure spawns (`DOP_SPAWN_REQUEST`
%% carrying `NEW_FUN_EXT` with captured immediates, heap terms, and module
%% literals) and dynamic `net_kernel:start` cross-node PID ordering.
-module(dist_closure_spawn_probe).
-export([
    relay/0,
    run_outbound_probes/2,
    verify_outbound_probes/2,
    print_bidirectional/2,
    print_dynamic_identity/2
]).

-define(RELAY, dist_closure_spawn_relay).
-define(TIMEOUT, 8000).

-define(LITERAL_MAP, #{
    lit_tag => remote_closure_literal,
    nested => {
        10,
        20,
        <<"0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef_literal_bin">>
    },
    atoms => [alpha, beta, gamma]
}).

relay() ->
    register(?RELAY, self()),
    relay_loop().

relay_loop() ->
    receive
        {ping_init, From, Ref} ->
            From ! {relay_reply, Ref, whereis(init)},
            relay_loop();
        {spawn_back, From, Ref, TargetNode, Seed} ->
            Res = run_outbound_probes(TargetNode, Seed),
            From ! {relay_reply, Ref, Res},
            relay_loop();
        {stop, From, Ref} ->
            From ! {relay_reply, Ref, stopped}
    end.

literal_payload() ->
    ?LITERAL_MAP.

heap_payload(Seed) ->
    Chunk = <<Seed:64, (Seed + 1):64, (Seed + 2):64, (Seed + 3):64>>,
    {
        heap_box,
        Seed + 100,
        #{seed => [Seed, Seed * 2]},
        <<Chunk/binary, Chunk/binary, Chunk/binary>>
    }.

verify_outbound_probes(TargetNode, Seed) ->
    case run_outbound_probes(TargetNode, Seed) of
        {
            {spawn_ok, true, true, {erlang, apply, 2}, true, true, true},
            {opt_normal, true, true, normal, normal},
            {opt_abnormal, true, true, true}
        } ->
            ok;
        Other ->
            erlang:error({unexpected_outbound_probes, Other})
    end.

run_outbound_probes(TargetNode, Seed) ->
    OldTrap = process_flag(trap_exit, true),
    try
        R1 = probe_spawn_closure(TargetNode, Seed),
        R2 = probe_spawn_opt_normal(TargetNode, Seed + 1),
        R3 = probe_spawn_opt_abnormal(TargetNode, Seed + 2),
        {R1, R2, R3}
    after
        process_flag(trap_exit, OldTrap)
    end.

probe_spawn_closure(TargetNode, Seed) ->
    Self = self(),
    Ref = make_ref(),
    ImmInt = Seed + 7,
    HeapBox = heap_payload(Seed),
    LitMap = literal_payload(),
    Fun = fun() ->
        {initial_call, InitCall} = process_info(self(), initial_call),
        Self ! {closure_ran, Ref, node(), InitCall, ImmInt, HeapBox, LitMap}
    end,
    Child = erlang:spawn(TargetNode, Fun),
    ChildOnTarget = (node(Child) =:= TargetNode),
    receive
        {closure_ran, Ref, RanNode, InitCall, GotImm, GotHeap, GotLit} ->
            drain_normal_exit(Child),
            {
                spawn_ok,
                ChildOnTarget,
                RanNode =:= TargetNode,
                InitCall,
                GotImm =:= ImmInt,
                GotHeap =:= HeapBox,
                GotLit =:= LitMap
            }
    after ?TIMEOUT ->
        {spawn_timeout, TargetNode}
    end.

drain_normal_exit(Pid) ->
    receive
        {'EXIT', Pid, _} -> ok
    after 0 ->
        ok
    end.

probe_spawn_opt_normal(TargetNode, Seed) ->
    Self = self(),
    Ref = make_ref(),
    HeapBox = heap_payload(Seed),
    LitMap = literal_payload(),
    Fun = fun() ->
        Self ! {opt_ran, Ref, {node(), HeapBox, LitMap}}
    end,
    {Child, Mon} = erlang:spawn_opt(TargetNode, Fun, [link, monitor]),
    MsgOk = receive
        {opt_ran, Ref, {RanNode, GotHeap, GotLit}} ->
            (RanNode =:= TargetNode) andalso (GotHeap =:= HeapBox) andalso (GotLit =:= LitMap)
    after ?TIMEOUT ->
        timeout_msg
    end,
    ExitOk = receive
        {'EXIT', Child, normal} -> normal;
        {'EXIT', Child, OtherExit} -> {unexpected_exit, OtherExit}
    after ?TIMEOUT ->
        timeout_exit
    end,
    DownOk = receive
        {'DOWN', Mon, process, Child, normal} -> normal;
        {'DOWN', Mon, process, Child, OtherDown} -> {unexpected_down, OtherDown}
    after ?TIMEOUT ->
        timeout_down
    end,
    {opt_normal, node(Child) =:= TargetNode, MsgOk, ExitOk, DownOk}.

probe_spawn_opt_abnormal(TargetNode, Seed) ->
    ImmInt = Seed + 19,
    HeapBox = heap_payload(Seed),
    LitMap = literal_payload(),
    ExpectedReason = {remote_closure_boom, ImmInt, HeapBox, LitMap},
    ExitFun = fun() ->
        exit({remote_closure_boom, ImmInt, HeapBox, LitMap})
    end,
    {Child, Mon} = erlang:spawn_opt(TargetNode, ExitFun, [link, monitor]),
    ExitMatches = receive
        {'EXIT', Child, GotExit} -> GotExit =:= ExpectedReason
    after ?TIMEOUT ->
        timeout_exit
    end,
    DownMatches = receive
        {'DOWN', Mon, process, Child, GotDown} -> GotDown =:= ExpectedReason
    after ?TIMEOUT ->
        timeout_down
    end,
    {opt_abnormal, node(Child) =:= TargetNode, ExitMatches, DownMatches}.

print_bidirectional(LocalShortName, PeerNode) ->
    {ok, _} = net_kernel:start([LocalShortName, shortnames]),
    pong = net_adm:ping(PeerNode),
    Outbound = run_outbound_probes(PeerNode, 11),
    Inbound = ask_relay(PeerNode, {spawn_back, self(), make_ref(), node(), 29}),
    io:format("outbound|~w~n", [Outbound]),
    io:format("inbound|~w~n", [Inbound]),
    ok.

print_dynamic_identity(LocalShortName, PeerNode) ->
    PreAlive = is_alive(),
    PreNode = node(),
    PrePid = spawn(fun() -> receive stop -> ok end end),
    {ok, _} = net_kernel:start([LocalShortName, shortnames]),
    pong = net_adm:ping(PeerNode),
    PeerInit = ask_relay(PeerNode, {ping_init, self(), make_ref()}),
    LocalInit = whereis(init),
    NodeOrder = node() < PeerNode,
    InitOrder = LocalInit < PeerInit,
    PreRetagged = node(PrePid) =:= node(),
    GlobalName = {dyn_id_probe, LocalShortName},
    yes = global:register_name(GlobalName, self()),
    ok = global:sync(),
    GlobalResolved = global:whereis_name(GlobalName) =:= self(),
    PrePid ! stop,
    io:format(
        "dyn_identity|~w~n",
        [{PreAlive, PreNode, PreRetagged, NodeOrder, InitOrder, InitOrder =:= NodeOrder, GlobalResolved}]
    ),
    ok.

ask_relay(PeerNode, Msg) ->
    Ref = element(3, Msg),
    {?RELAY, PeerNode} ! Msg,
    receive
        {relay_reply, Ref, Reply} -> Reply
    after ?TIMEOUT ->
        {relay_timeout, element(1, Msg)}
    end.
