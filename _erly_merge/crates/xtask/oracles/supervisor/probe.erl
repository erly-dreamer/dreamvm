#!/usr/bin/env escript
%%! -noshell
%% supervisor_probe.erl -- Erlang side of the erly-supervisor differential
%%                          oracle.
%%
%% Pins all eight supervisor BIF decoders against the real OTP runtime.
%%
%% Architecture:
%%   The probe starts one real OTP peer node via the `peer` module. For
%%   each scenario it:
%%     1. Compiles a fresh `oracle_sup` callback module from an inline
%%        Erlang source string, loads it on the peer, and starts a new
%%        supervisor instance with a fresh registered name. This isolates
%%        scenarios from one another.
%%     2. Applies any declared setup ops (e.g. terminate_child, delete_child)
%%        via peer:call on the peer node.
%%     3. Invokes the target BIF via rpc:call(PeerNode, ...) so the raw reply
%%        carries the rpc exception-wrapping that the erly-supervisor decoders
%%        will see.
%%     4. Stops the supervisor after the scenario.
%%     5. Emits one TSV line:
%%          <description>\t<reply_hex>
%%
%% Input TSV format (one line per scenario):
%%   <description>\t<strategy>\t<children>\t<setup_ops>\t<bif>\t<call_args>
%%
%%   strategy  : one_for_one | simple_one_for_one
%%   children  : ';'-separated child specs in the form:
%%               name:type  where type is worker or supervisor
%%               (ignored / empty for simple_one_for_one scenarios)
%%   setup_ops : ';'-separated ops applied before the BIF call.
%%               Op forms:
%%                 start_child_soo:EXTRA_ARGS  -- start_child on a
%%                   simple_one_for_one sup with an empty extra-arg list.
%%                   (EXTRA_ARGS is ignored; the probe always passes [])
%%                 terminate_child:ID  -- terminate_child(SupRef, list_to_atom(ID))
%%                 delete_child:ID     -- delete_child(SupRef, list_to_atom(ID))
%%               Empty string means no setup.
%%   bif       : which_children | which_child | check_childspecs |
%%               check_childspecs_auto | count_children | get_childspec |
%%               get_callback_module |
%%               start_child | restart_child | terminate_child | delete_child
%%   call_args : bif-specific:
%%               which_children / count_children / get_callback_module: "-"
%%               which_child / get_childspec: child_id atom string
%%               start_child (soo): "-" (probe passes [])
%%               restart_child: child_id atom string
%%               terminate_child: child_id atom string
%%               delete_child: child_id atom string
%%
%% OTP source: lib/stdlib/src/supervisor.erl
%% See ADR 0008 for the oracle discipline.

-mode(compile).

%% The callback module source loaded on the peer for each scenario.
%% Receives {Strategy, ChildSpecs} as the init/1 argument.
sup_callback_src() ->
    "-module(oracle_sup_cb).\n"
    "-behaviour(supervisor).\n"
    "-export([init/1]).\n"
    "init({Strategy, ChildSpecs}) ->\n"
    "    SupFlags = #{strategy => Strategy, intensity => 1, period => 5},\n"
    "    {ok, {SupFlags, ChildSpecs}}.\n".

%% A simple child worker that starts a looping process and returns {ok, Pid}.
%% Used as the child start MFA so start_link returns promptly.
child_worker_src() ->
    "-module(oracle_child).\n"
    "-export([start/0, start/1, loop/0]).\n"
    "start() -> {ok, spawn(fun loop/0)}.\n"
    "start(_) -> {ok, spawn(fun loop/0)}.\n"
    "loop() -> receive stop -> ok; _ -> loop() end.\n".

%% A holder module that starts a supervisor from a long-lived keeper process so
%% the supervisor is not linked to the peer:call trampoline (which exits when
%% peer:call returns, killing the supervisor with it).
%%
%% sup_holder:start(SupName, Mod, Args) -> {ok, SupPid}
%%
%% The holder process stays alive until stop/1 is called, so the supervisor
%% does not receive an 'EXIT' from its linked parent.
sup_holder_src() ->
    "-module(sup_holder).\n"
    "-export([start/3, stop/1]).\n"
    "start(SupName, Mod, Args) ->\n"
    "    Caller = self(),\n"
    "    spawn(fun() ->\n"
    "        Result = supervisor:start_link(SupName, Mod, Args),\n"
    "        Caller ! {sup_started, Result},\n"
    "        receive stop -> ok end\n"
    "    end),\n"
    "    receive {sup_started, R} -> R after 5000 -> {error, timeout} end.\n"
    "stop(SupRef) ->\n"
    "    case whereis(SupRef) of\n"
    "        undefined -> ok;\n"
    "        Pid -> supervisor:stop(Pid)\n"
    "    end.\n".

main(_) ->
    _ = os:cmd("epmd -daemon"),
    timer:sleep(200),
    {ok, _} = net_kernel:start(['sup_oracle_ctrl@127.0.0.1', longnames]),
    erlang:set_cookie(node(), 'sup_oracle_cookie'),
    Common = #{host => "127.0.0.1", longnames => true,
               connection => standard_io,
               args => ["-setcookie", "sup_oracle_cookie",
                        "-kernel", "error_logger", "silent"]},
    {ok, Peer, PeerNode} = peer:start_link(Common#{name => sup_oracle_peer}),
    %% Load the callback module, child worker, and sup_holder once; they are
    %% shared across scenarios.
    load_callback_module(Peer),
    load_child_worker(Peer),
    load_sup_holder(Peer),
    Lines = read_lines(),
    Scenarios = lists:seq(1, length(Lines)),
    lists:foreach(
        fun({Line, Idx}) -> run_scenario(Peer, PeerNode, Line, Idx) end,
        lists:zip(Lines, Scenarios)
    ),
    peer:stop(Peer),
    halt(0).

read_lines() ->
    case io:get_line("") of
        eof -> [];
        {error, _} -> [];
        Line -> [string:trim(Line, trailing, "\n") | read_lines()]
    end.

load_callback_module(Peer) ->
    Src = sup_callback_src(),
    {ok, Mod, Bin} = compile:forms(scan_forms(Src), [binary]),
    {module, Mod} = peer:call(Peer, code, load_binary, [Mod, "oracle_sup_cb.beam", Bin]),
    ok.

load_child_worker(Peer) ->
    Src = child_worker_src(),
    {ok, Mod, Bin} = compile:forms(scan_forms(Src), [binary]),
    {module, Mod} = peer:call(Peer, code, load_binary, [Mod, "oracle_child.beam", Bin]),
    ok.

load_sup_holder(Peer) ->
    Src = sup_holder_src(),
    {ok, Mod, Bin} = compile:forms(scan_forms(Src), [binary]),
    {module, Mod} = peer:call(Peer, code, load_binary, [Mod, "sup_holder.beam", Bin]),
    ok.

%% Each input line: <desc>\t<strategy>\t<children>\t<setup_ops>\t<bif>\t<call_args>
run_scenario(_Peer, _PeerNode, "", _Idx) ->
    ok;
run_scenario(Peer, PeerNode, Line, Idx) ->
    Parts = string:split(Line, "\t", all),
    [Desc, StratStr, ChildrenStr, SetupOpsStr, BifStr, CallArgs] = Parts,

    Strategy = list_to_atom(StratStr),
    ChildSpecs = build_childspecs(Strategy, ChildrenStr),

    %% Use a unique registered name per scenario to avoid name collisions.
    SupName = list_to_atom("oracle_sup_" ++ integer_to_list(Idx)),
    InitArg = {Strategy, ChildSpecs},

    %% Start the supervisor on the peer node via sup_holder so the supervisor
    %% is not linked to the peer:call trampoline.
    {ok, _SupPid} = peer:call(Peer, sup_holder, start,
                               [{local, SupName}, oracle_sup_cb, InitArg]),

    %% Use the registered name as SupRef so peer:call and rpc:call both work
    %% without having to pass a remote Pid across nodes.
    SupRef = SupName,
    apply_setup_ops(Peer, SupRef, SetupOpsStr),

    %% Invoke the BIF via rpc:call so the reply has rpc exception-wrapping.
    Reply = invoke_bif(PeerNode, SupRef, ChildSpecs, BifStr, CallArgs),
    ReplyHex = bin2hex(term_to_binary(Reply)),

    %% Stop the supervisor (best-effort; ignore errors on already-stopped sups).
    try peer:call(Peer, sup_holder, stop, [SupRef]) catch _:_ -> ok end,

    io:format("~s\t~s~n", [Desc, ReplyHex]).

%% Build child specs for the init arg.
%% For simple_one_for_one: no children in the spec (the template child is
%% defined inline).
build_childspecs(simple_one_for_one, _ChildrenStr) ->
    %% The template child for simple_one_for_one: oracle_child:start/1 receives
    %% extra args and returns {ok, Pid}.
    [#{id => soo_child,
       start => {oracle_child, start, []},
       restart => temporary,
       shutdown => brutal_kill,
       type => worker,
       modules => [oracle_child]}];
build_childspecs(one_for_one, "") ->
    [];
build_childspecs(one_for_one, ChildrenStr) ->
    Specs = string:split(ChildrenStr, ";", all),
    [build_one_childspec(S) || S <- Specs, S =/= ""].

build_one_childspec(Spec) ->
    case string:split(Spec, ":", all) of
        [Name, TypeStr] ->
            Id = list_to_atom(Name),
            Type = list_to_atom(TypeStr),
            #{id => Id,
              start => {oracle_child, start, []},
              restart => permanent,
              shutdown => brutal_kill,
              type => Type,
              modules => [oracle_child]};
        _ ->
            error({bad_child_spec, Spec})
    end.

%% Apply ';'-separated setup ops before the BIF call.
apply_setup_ops(_Peer, _SupRef, "") ->
    ok;
apply_setup_ops(Peer, SupRef, OpsStr) ->
    Ops = string:split(OpsStr, ";", all),
    lists:foreach(
        fun(Op) -> apply_one_op(Peer, SupRef, Op) end,
        [O || O <- Ops, O =/= ""]
    ).

apply_one_op(Peer, SupRef, Op) ->
    case string:split(Op, ":", all) of
        ["start_child_soo", _] ->
            %% Start a child on a simple_one_for_one supervisor.
            peer:call(Peer, supervisor, start_child, [SupRef, []]);
        ["terminate_child", IdStr] ->
            Id = list_to_atom(IdStr),
            peer:call(Peer, supervisor, terminate_child, [SupRef, Id]);
        ["delete_child", IdStr] ->
            Id = list_to_atom(IdStr),
            peer:call(Peer, supervisor, delete_child, [SupRef, Id]);
        _ ->
            ok
    end.

%% Invoke the BIF on the peer NODE (rpc:call takes a node atom) and return
%% the raw rpc:call reply, including any exception wrapping.
invoke_bif(PeerNode, SupRef, _ChildSpecs, "which_children", _) ->
    rpc:call(PeerNode, supervisor, which_children, [SupRef]);
invoke_bif(PeerNode, SupRef, _ChildSpecs, "which_child", IdStr) ->
    Id = list_to_atom(IdStr),
    rpc:call(PeerNode, supervisor, which_child, [SupRef, Id]);
invoke_bif(PeerNode, _SupRef, ChildSpecs, "check_childspecs", _) ->
    rpc:call(PeerNode, supervisor, check_childspecs, [ChildSpecs]);
invoke_bif(PeerNode, _SupRef, ChildSpecs, "check_childspecs_auto", AutoStr) ->
    rpc:call(PeerNode, supervisor, check_childspecs,
             [ChildSpecs, list_to_atom(AutoStr)]);
invoke_bif(PeerNode, SupRef, _ChildSpecs, "count_children", _) ->
    rpc:call(PeerNode, supervisor, count_children, [SupRef]);
invoke_bif(PeerNode, SupRef, _ChildSpecs, "get_childspec", IdStr) ->
    Id = list_to_atom(IdStr),
    rpc:call(PeerNode, supervisor, get_childspec, [SupRef, Id]);
invoke_bif(PeerNode, SupRef, _ChildSpecs, "get_callback_module", _) ->
    rpc:call(PeerNode, supervisor, get_callback_module, [SupRef]);
invoke_bif(PeerNode, SupRef, _ChildSpecs, "start_child", _) ->
    %% simple_one_for_one: extra args list is [].
    rpc:call(PeerNode, supervisor, start_child, [SupRef, []]);
invoke_bif(PeerNode, SupRef, _ChildSpecs, "restart_child", IdStr) ->
    Id = list_to_atom(IdStr),
    rpc:call(PeerNode, supervisor, restart_child, [SupRef, Id]);
invoke_bif(PeerNode, SupRef, _ChildSpecs, "terminate_child", IdStr) ->
    Id = list_to_atom(IdStr),
    rpc:call(PeerNode, supervisor, terminate_child, [SupRef, Id]);
invoke_bif(PeerNode, SupRef, _ChildSpecs, "delete_child", IdStr) ->
    Id = list_to_atom(IdStr),
    rpc:call(PeerNode, supervisor, delete_child, [SupRef, Id]);
invoke_bif(PeerNode, SupRef, _ChildSpecs, "stop", _) ->
    rpc:call(PeerNode, supervisor, stop, [SupRef]);
invoke_bif(PeerNode, SupRef, _ChildSpecs, "stop_with_reason", TimeoutStr) ->
    Timeout = case TimeoutStr of
                  "infinity" -> infinity;
                  _ -> list_to_integer(TimeoutStr)
              end,
    rpc:call(PeerNode, supervisor, stop,
             [SupRef, {shutdown, oracle}, Timeout]).

%% -- Module compilation helpers --------------------------------------------

scan_forms(Src) ->
    {ok, Toks, _} = erl_scan:string(Src),
    split_dots(Toks, [], []).

split_dots([], _Cur, Acc) ->
    [begin {ok, F} = erl_parse:parse_form(T), F end || T <- lists:reverse(Acc)];
split_dots([{dot, _} = D | R], Cur, Acc) ->
    split_dots(R, [], [lists:reverse([D | Cur]) | Acc]);
split_dots([T | R], Cur, Acc) ->
    split_dots(R, [T | Cur], Acc).

bin2hex(B) ->
    binary_to_list(<< <<(hex_digit(N))>> || <<N:4>> <= B >>).

hex_digit(N) when N < 10 -> $0 + N;
hex_digit(N) -> $a + N - 10.
