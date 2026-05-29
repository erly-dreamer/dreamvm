#!/usr/bin/env escript
%%! -sname dbg_final_client -setcookie c -hidden
%%
%% Final, focused experiment. Three patterns side by side:
%%
%%   A) dbg:tracer/0 over RPC (default tracer process, output to stdio).
%%   B) dbg:tracer/2 over RPC with a module-level handler that forwards
%%      events to a relay process.
%%   C) Anchor pattern: a long-lived process on Target calls dbg:tracer/0,
%%      then RPC drives tp/p; (control case for comparison).
%%
%% For each: probe whether dbg is alive after a 2 s settle, whether the
%% session is intact, whether trace_info reports the function as traced,
%% and (for B) whether forced calls produce events.

%% `catch rpc:call(...)` below is a deliberate best-effort cleanup of
%% the anchor process; OTP 29 deprecates the bare `catch` form and
%% escript prints the deprecation warning to stdout. Silence it so the
%% warning does not interleave with this experiment's diagnostic output;
%% the bare catch is exactly the fire-and-forget shape intended.
-compile(nowarn_deprecated_catch).

main(_) ->
    Seq      = integer_to_list(erlang:unique_integer([positive])),
    TargetSn = "dbg_fin_target_" ++ Seq,
    {ok, ShortHost} = inet:gethostname(),
    Host     = hd(string:split(ShortHost, ".", all)),
    Target   = list_to_atom(TargetSn ++ "@" ++ Host),

    Cmd = "erl -sname " ++ TargetSn ++ " -setcookie c"
          " -noinput -detached"
          " -kernel prevent_overlapping_partitions false",
    os:cmd(Cmd),
    timer:sleep(800),
    true = net_kernel:connect_node(Target),

    %% Load support modules on the target.
    {ok, TgtMod, TgtBeam} = compile_string(
        "-module(erly_trace_target).\n"
        "-export([greet/1, ping/0]).\n"
        "greet(Name) -> {hello, Name}.\n"
        "ping() -> pong.\n"),
    {module, TgtMod} = rpc:call(Target, code, load_binary,
                                [TgtMod, "erly_trace_target.erl", TgtBeam]),

    ClientNode = node(),
    RelaySrc = io_lib:format(
        "-module(erly_trace_relay).\n"
        "-export([start/0, handler/2]).\n"
        "start() -> Pid = spawn(fun loop/0),\n"
        "           register(erly_trace_relay, Pid), Pid.\n"
        "loop() -> receive Msg -> {forwarder, '~s'} ! {trace_msg, Msg},\n"
        "          loop() end.\n"
        "handler(Trace, S) -> erly_trace_relay ! Trace, S.\n",
        [ClientNode]),
    {ok, RMod, RBeam} = compile_string(lists:flatten(RelaySrc)),
    {module, RMod} = rpc:call(Target, code, load_binary,
                              [RMod, "erly_trace_relay.erl", RBeam]),

    AnchorSrc =
        "-module(erly_anchor).\n"
        "-export([start/0, run_dbg_tracer/0, stop/0]).\n"
        "start() -> Pid = spawn(fun loop/0),\n"
        "           register(erly_anchor, Pid), Pid.\n"
        "loop() -> receive\n"
        "  {From, run_dbg_tracer} -> From ! {self(), dbg:tracer()}, loop();\n"
        "  stop -> ok\n"
        "end.\n"
        "run_dbg_tracer() ->\n"
        "  erly_anchor ! {self(), run_dbg_tracer},\n"
        "  receive {_, R} -> R after 5000 -> {error, timeout} end.\n"
        "stop() -> erly_anchor ! stop.\n",
    {ok, AMod, ABeam} = compile_string(AnchorSrc),
    {module, AMod} = rpc:call(Target, code, load_binary,
                              [AMod, "erly_anchor.erl", ABeam]),

    Self = self(),
    register(forwarder,
             spawn(fun F() ->
                 receive
                     {trace_msg, M} -> Self ! {got, M}, F();
                     stop -> ok
                 end
             end)),

    try
        run_pattern_a(Target),
        io:format("---- A done ----~n"),
        run_pattern_b(Target),
        io:format("---- B done ----~n"),
        run_pattern_c(Target),
        io:format("---- C done ----~n")
    after
        rpc:call(Target, init, stop, []),
        forwarder ! stop
    end.

%% ---------------------------------------------------------------------------
%% Pattern A: pure naive RPC, dbg:tracer/0 (no fun).
%% ---------------------------------------------------------------------------

run_pattern_a(Target) ->
    rpc:call(Target, dbg, stop, []),
    timer:sleep(300),
    Node = rpc:call(Target, erlang, node, []),

    {ok, _DbgPid} = rpc:call(Target, dbg, tracer, []),
    rpc:call(Target, dbg, tp, [erly_trace_target, greet, 1, x]),
    rpc:call(Target, dbg, p, [all, c]),

    timer:sleep(2000),

    Whereis = rpc:call(Target, erlang, whereis, [dbg]),
    io:format("A.whereis_dbg=~p~n", [Whereis]),
    Sess = lookup_session(Target, Node),
    io:format("A.session=~p~n", [Sess]),
    case Sess of
        {error, _} -> ok;
        S ->
            TI = rpc:call(Target, trace, info, [S, {erly_trace_target, greet, 1}, traced]),
            io:format("A.trace_info_greet=~p~n", [TI])
    end,

    %% Force a call (will go to default tracer that writes to user stdio
    %% on the target node; we cannot capture, but we confirm dbg survives
    %% the call and remains alive).
    _ = rpc:call(Target, erly_trace_target, greet, [a]),
    timer:sleep(300),
    WAfter = rpc:call(Target, erlang, whereis, [dbg]),
    io:format("A.whereis_dbg_after_call=~p~n", [WAfter]),
    ok.

%% ---------------------------------------------------------------------------
%% Pattern B: naive RPC with custom tracer (handler forwards to relay).
%% ---------------------------------------------------------------------------

run_pattern_b(Target) ->
    rpc:call(Target, dbg, stop, []),
    timer:sleep(300),
    Node = rpc:call(Target, erlang, node, []),

    %% Start the relay on Target.
    rpc:call(Target, erlang, whereis, [erly_trace_relay]) =:= undefined
        andalso rpc:call(Target, erly_trace_relay, start, []),

    %% Drain any leftover events from prior pattern.
    drain([], 100),

    Handler = fun erly_trace_relay:handler/2,
    {ok, _DbgPid} = rpc:call(Target, dbg, tracer, [process, {Handler, undefined}]),
    rpc:call(Target, dbg, tpl, [erly_trace_target, '_', x]),
    rpc:call(Target, dbg, p, [all, c]),

    timer:sleep(2000),

    Whereis = rpc:call(Target, erlang, whereis, [dbg]),
    io:format("B.whereis_dbg=~p~n", [Whereis]),
    Sess = lookup_session(Target, Node),
    io:format("B.session=~p~n", [Sess]),
    case Sess of
        {error, _} -> ok;
        S ->
            TI = rpc:call(Target, trace, info, [S, {erly_trace_target, greet, 1}, traced]),
            io:format("B.trace_info_greet=~p~n", [TI])
    end,

    %% Force calls and confirm event flow.
    _ = rpc:call(Target, erly_trace_target, greet, [world]),
    _ = rpc:call(Target, erly_trace_target, ping, []),
    timer:sleep(500),
    Events = drain([], 200),
    io:format("B.events_received=~p~n", [length(Events)]),
    [io:format("B.event[~p]=~p~n", [I, E])
     || {I, E} <- lists:zip(lists:seq(1, length(Events)), Events)],

    WAfter = rpc:call(Target, erlang, whereis, [dbg]),
    io:format("B.whereis_dbg_final=~p~n", [WAfter]),
    ok.

%% ---------------------------------------------------------------------------
%% Pattern C: anchor pattern.
%% ---------------------------------------------------------------------------

run_pattern_c(Target) ->
    rpc:call(Target, dbg, stop, []),
    timer:sleep(300),
    Node = rpc:call(Target, erlang, node, []),

    catch rpc:call(Target, erly_anchor, stop, []),
    timer:sleep(100),
    AnchorPid = rpc:call(Target, erly_anchor, start, []),
    R = rpc:call(Target, erly_anchor, run_dbg_tracer, []),
    io:format("C.anchor_pid=~p anchor.dbg_started=~p~n", [AnchorPid, R]),

    rpc:call(Target, dbg, tp, [erly_trace_target, greet, 1, x]),
    rpc:call(Target, dbg, p, [all, c]),

    timer:sleep(2000),

    Whereis = rpc:call(Target, erlang, whereis, [dbg]),
    io:format("C.whereis_dbg=~p~n", [Whereis]),
    Sess = lookup_session(Target, Node),
    io:format("C.session=~p~n", [Sess]),
    case Sess of
        {error, _} -> ok;
        S ->
            TI = rpc:call(Target, trace, info, [S, {erly_trace_target, greet, 1}, traced]),
            io:format("C.trace_info_greet=~p~n", [TI])
    end,

    _ = rpc:call(Target, erly_trace_target, greet, [c]),
    timer:sleep(300),
    WAfter = rpc:call(Target, erlang, whereis, [dbg]),
    io:format("C.whereis_dbg_after_call=~p~n", [WAfter]),
    rpc:call(Target, erly_anchor, stop, []),
    ok.

%% ---------------------------------------------------------------------------
%% Helpers
%% ---------------------------------------------------------------------------

lookup_session(Target, Node) ->
    case rpc:call(Target, erlang, whereis, [dbg]) of
        undefined -> {error, no_dbg};
        DPid ->
            case rpc:call(Target, erlang, process_info, [DPid, {dictionary, Node}]) of
                {{dictionary, Node}, undefined} -> {error, no_tracer_on_node};
                {{dictionary, Node}, {_R, _T, S}} -> S;
                X -> {error, X}
            end
    end.

drain(Acc, Timeout) ->
    receive
        {got, M} -> drain([M | Acc], Timeout)
    after Timeout -> lists:reverse(Acc)
    end.

compile_string(Src) ->
    {ok, Tokens, _} = erl_scan:string(Src),
    Forms = split_forms(Tokens),
    AbsForms = [begin {ok, F} = erl_parse:parse_form(Ts), F end || Ts <- Forms],
    {ok, Module, Beam} = compile:forms(AbsForms, [binary, return_errors]),
    {ok, Module, Beam}.

split_forms(Tokens) -> split_forms(Tokens, [], []).
split_forms([], _, Acc) -> lists:reverse(Acc);
split_forms([{dot, _} = D | R], Cur, Acc) ->
    split_forms(R, [], [lists:reverse([D | Cur]) | Acc]);
split_forms([T | R], Cur, Acc) ->
    split_forms(R, [T | Cur], Acc).
