#!/usr/bin/env escript
%%! -noshell
%% sys_probe.erl -- Erlang side of the erly-sys differential oracle.
%%
%% Pins seven sys BIF decoders against the real OTP runtime:
%%   get_status/1, get_state/1, suspend/1, resume/1, no_debug/1,
%%   terminate/2, change_code/4.
%%
%% (log/2 and statistics/2 write+read cycles are deferred: their
%% setup-then-read fixture orchestration is not yet supported by the
%% xtask oracle framework.)
%%
%% Architecture:
%%   The probe starts one real OTP peer node via the `peer` module. For
%%   each scenario it:
%%     1. Compiles a fresh `oracle_sys_cb` gen_server callback module
%%        and a `sys_holder` keeper module, loads them on the peer via
%%        code:load_binary/3.
%%     2. Starts a fresh gen_server instance with a unique registered
%%        name per scenario so scenarios are fully isolated. Uses
%%        sys_holder so the gen_server is not linked to the peer:call
%%        trampoline (which exits when peer:call returns).
%%     3. Applies any declared setup ops (suspend, log_on) via peer:call
%%        on the peer node.
%%     4. Invokes the declared sys BIF via rpc:call(PeerNode, ...) so
%%        the raw reply carries the rpc exception-wrapping that the
%%        erly-sys decoders will see.
%%     5. Stops the gen_server, then emits one TSV line:
%%          <description>\t<reply_hex>
%%
%% Input TSV format (one line per scenario):
%%   <description>\t<setup_ops>\t<bif>\t<call_args>
%%
%%   setup_ops : ';'-separated ops applied before the BIF call:
%%                 suspend  -- sys:suspend(Name)
%%                 log_on   -- sys:log(Name, true) (enable debug log)
%%                 state_badrpc -- set state to {badrpc, legitimate_state}
%%                 emit_event -- send one cast to the target
%%               Empty string means no setup.
%%   bif       : get_status | get_status_pid | get_state | suspend |
%%               resume | no_debug | terminate | change_code
%%   call_args : bif-specific:
%%                 get_status / get_status_pid / get_state /
%%                 suspend / resume / no_debug:  "-"
%%                 terminate:  Reason atom string (e.g. "normal")
%%                 change_code: "Module|OldVsn|Extra" (split on '|');
%%                              Module is the callback module atom,
%%                              OldVsn and Extra are atom strings
%%
%% OTP source: lib/stdlib/src/sys.erl
%% See ADR 0008 for the oracle discipline.

-mode(compile).

%% Gen_server callback used as the sys-protocol target. Initial state
%% is the atom `initial_state`; after `change_code` it becomes
%% `upgraded_state` via code_change/3 (gen_server.erl line 2667-2671
%% dispatches to Mod:code_change/3, sys.erl lines 1073-1084 dispatches
%% to Mod:system_code_change/4 which gen_server implements).
callback_src() ->
    "-module(oracle_sys_cb).\n"
    "-behaviour(gen_server).\n"
    "-export([start_link/1, init/1, handle_call/3, handle_cast/2,\n"
    "         handle_info/2, terminate/2, code_change/3]).\n"
    "start_link(Name) ->\n"
    "    gen_server:start_link({local, Name}, oracle_sys_cb, [], []).\n"
    "init([]) -> {ok, initial_state}.\n"
    "handle_call(get, _From, S) -> {reply, S, S};\n"
    "handle_call({set_state, New}, _From, _S) -> {reply, ok, New}.\n"
    "handle_cast(_, S) -> {noreply, S}.\n"
    "handle_info(_, S) -> {noreply, S}.\n"
    "terminate(_Reason, _State) -> ok.\n"
    "code_change(_OldVsn, _State, _Extra) -> {ok, upgraded_state}.\n".

%% sys_holder keeps the gen_server alive across peer:call returns. The
%% holder spawns a process that calls CbMod:start_link/1 and then loops
%% on `receive stop -> ok end`. Same pattern as supervisor oracle's
%% sup_holder.
holder_src() ->
    "-module(sys_holder).\n"
    "-export([start/2, stop/1]).\n"
    "start(Name, CbMod) ->\n"
    "    Caller = self(),\n"
    "    spawn(fun() ->\n"
    "        Result = CbMod:start_link(Name),\n"
    "        Caller ! {started, Result},\n"
    "        receive stop -> ok end\n"
    "    end),\n"
    "    receive {started, R} -> R after 5000 -> {error, timeout} end.\n"
    "stop(Name) ->\n"
    "    case whereis(Name) of\n"
    "        undefined -> ok;\n"
    "        Pid -> catch gen_server:stop(Pid)\n"
    "    end.\n".

main(_) ->
    _ = os:cmd("epmd -daemon"),
    timer:sleep(200),
    {ok, _} = net_kernel:start(['sys_oracle_ctrl@127.0.0.1', longnames]),
    erlang:set_cookie(node(), 'sys_oracle_cookie'),
    Common = #{host => "127.0.0.1", longnames => true,
               connection => standard_io,
               args => ["-setcookie", "sys_oracle_cookie",
                        "-kernel", "error_logger", "silent"]},
    {ok, Peer, PeerNode} = peer:start_link(Common#{name => sys_oracle_peer}),
    load_module_on_peer(Peer, callback_src()),
    load_module_on_peer(Peer, holder_src()),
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

load_module_on_peer(Peer, Src) ->
    {ok, Mod, Bin} = compile:forms(scan_forms(Src), [binary]),
    {module, Mod} = peer:call(Peer, code, load_binary,
                              [Mod, atom_to_list(Mod) ++ ".beam", Bin]),
    ok.

%% Each input line: <desc>\t<setup_ops>\t<bif>\t<call_args>
run_scenario(_Peer, _PeerNode, "", _Idx) ->
    ok;
run_scenario(Peer, PeerNode, Line, Idx) ->
    Parts = string:split(Line, "\t", all),
    [Desc, SetupOpsStr, BifStr, CallArgs] = Parts,

    %% Unique registered name per scenario for isolation.
    Name = list_to_atom("oracle_sys_target_" ++ integer_to_list(Idx)),

    %% Start the gen_server on the peer via sys_holder so it survives
    %% peer:call returns.
    {ok, _Pid} = peer:call(Peer, sys_holder, start, [Name, oracle_sys_cb]),

    apply_setup_ops(Peer, Name, SetupOpsStr),

    Reply = invoke_bif(Peer, PeerNode, Name, BifStr, CallArgs),
    ReplyHex = bin2hex(term_to_binary(Reply)),

    try peer:call(Peer, sys_holder, stop, [Name]) catch _:_ -> ok end,

    io:format("~s\t~s~n", [Desc, ReplyHex]).

%% Apply ';'-separated setup ops before the BIF call. Uses peer:call so
%% a failed setup op crashes the probe (rather than returning a wrapped
%% badrpc that the oracle test would then misattribute to the BIF).
apply_setup_ops(_Peer, _Name, "") ->
    ok;
apply_setup_ops(Peer, Name, OpsStr) ->
    Ops = string:split(OpsStr, ";", all),
    lists:foreach(
        fun(Op) -> apply_one_op(Peer, Name, Op) end,
        [O || O <- Ops, O =/= ""]
    ).

apply_one_op(Peer, Name, "suspend") ->
    peer:call(Peer, sys, suspend, [Name]);
apply_one_op(Peer, Name, "log_on") ->
    peer:call(Peer, sys, log, [Name, true]);
apply_one_op(Peer, Name, "state_badrpc") ->
    peer:call(Peer, gen_server, call,
              [Name, {set_state, {badrpc, legitimate_state}}]);
apply_one_op(Peer, Name, "emit_event") ->
    ok = peer:call(Peer, gen_server, cast, [Name, oracle_event]),
    ok = peer:call(Peer, timer, sleep, [20]);
apply_one_op(_Peer, _Name, Unknown) ->
    %% Fail loud: a typo'd setup op would otherwise capture a fixture
    %% without its setup and misattribute the reply shape.
    error({unknown_setup_op, Unknown}).

%% Invoke the BIF on the peer NODE via rpc:call so the reply has the
%% rpc exception-wrapping that erly-sys decoders will see. For
%% `get_status_pid` we look up the pid via peer:call (raw, so a missing
%% pid crashes the probe rather than fabricating a stale value).
invoke_bif(_Peer, PeerNode, Name, "get_status", _) ->
    rpc:call(PeerNode, sys, get_status, [Name]);
invoke_bif(_Peer, PeerNode, Name, "get_status_timeout", TimeoutStr) ->
    rpc:call(PeerNode, sys, get_status, [Name, timeout(TimeoutStr)]);
invoke_bif(Peer, PeerNode, Name, "get_status_pid", _) ->
    Pid = peer:call(Peer, erlang, whereis, [Name]),
    rpc:call(PeerNode, sys, get_status, [Pid]);
invoke_bif(_Peer, PeerNode, Name, "get_state", _) ->
    rpc:call(PeerNode, sys, get_state, [Name]);
invoke_bif(_Peer, PeerNode, Name, "get_state_timeout", TimeoutStr) ->
    rpc:call(PeerNode, sys, get_state, [Name, timeout(TimeoutStr)]);
invoke_bif(_Peer, PeerNode, Name, "trace", FlagStr) ->
    rpc:call(PeerNode, sys, trace, [Name, list_to_atom(FlagStr)]);
invoke_bif(_Peer, PeerNode, Name, "trace_timeout", CallArgs) ->
    [FlagStr, TimeoutStr] = string:split(CallArgs, "|", all),
    Timeout = case TimeoutStr of
                  "infinity" -> infinity;
                  _ -> list_to_integer(TimeoutStr)
              end,
    rpc:call(PeerNode, sys, trace,
             [Name, list_to_atom(FlagStr), Timeout]);
invoke_bif(Peer, PeerNode, Name, "get_log", _) ->
    {status, _Pid, {module, _Mod}, [_PDict, _State, _Parent, Debug, _Misc]} =
        peer:call(Peer, sys, get_status, [Name]),
    rpc:call(PeerNode, sys, get_log, [Debug]);
invoke_bif(_Peer, PeerNode, Name, "suspend", _) ->
    rpc:call(PeerNode, sys, suspend, [Name]);
invoke_bif(_Peer, PeerNode, Name, "resume", _) ->
    rpc:call(PeerNode, sys, resume, [Name]);
invoke_bif(_Peer, PeerNode, Name, "no_debug", _) ->
    rpc:call(PeerNode, sys, no_debug, [Name]);
invoke_bif(_Peer, PeerNode, Name, "terminate", ReasonStr) ->
    Reason = list_to_atom(ReasonStr),
    rpc:call(PeerNode, sys, terminate, [Name, Reason]);
invoke_bif(_Peer, PeerNode, Name, "change_code", CallArgs) ->
    [ModStr, OldVsnStr, ExtraStr] = string:split(CallArgs, "|", all),
    Mod = list_to_atom(ModStr),
    OldVsn = list_to_atom(OldVsnStr),
    Extra = list_to_atom(ExtraStr),
    rpc:call(PeerNode, sys, change_code, [Name, Mod, OldVsn, Extra]);
invoke_bif(_Peer, PeerNode, Name, "change_code_timeout", CallArgs) ->
    [ModStr, OldVsnStr, ExtraStr, TimeoutStr] =
        string:split(CallArgs, "|", all),
    rpc:call(PeerNode, sys, change_code,
             [Name, list_to_atom(ModStr), list_to_atom(OldVsnStr),
              list_to_atom(ExtraStr), timeout(TimeoutStr)]).

timeout("infinity") -> infinity;
timeout(Value) -> list_to_integer(Value).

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
