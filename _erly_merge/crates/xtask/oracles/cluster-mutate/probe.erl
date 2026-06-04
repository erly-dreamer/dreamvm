#!/usr/bin/env escript
%%! -noshell
%% cluster_mutate_probe.erl -- Erlang side of the erly-cluster-mutate
%%                              differential oracle.
%%
%% Pins the inline verb reply parsers (exit, process_flag, suspend_process,
%% resume_process, register, unregister, application:start, application:stop)
%% against the real OTP runtime.
%%
%% Architecture:
%%   The probe starts one real OTP peer node via the `peer` module. Before
%%   running scenarios it compiles and loads two helper modules on the peer:
%%
%%   oracle_target -- provides:
%%     start/0          -- spawn a looper, return Pid (not registered)
%%     start_named/1    -- spawn a looper AND register under Name
%%     unregister_safe/1 -- unregister Name; ignore badarg
%%     kill_named/1     -- exit(whereis(Name), kill) if exists
%%     suspend_named/1  -- suspend_process(whereis(Name))
%%     exit_named/2     -- exit(whereis(Name), Reason)
%%     process_flag_trap_exit_to_false/0
%%                      -- set trap_exit to true, then set to false; returns old
%%     loop/0           -- looper body
%%
%%   oracle_app    -- a minimal OTP application for start/stop scenarios.
%%
%%   For each scenario the probe:
%%     1. Applies any declared setup ops via peer:call on the peer.
%%     2. Invokes the declared BIF via rpc:call(PeerNode, ...) so the raw reply
%%        carries the rpc exception-wrapping that the erly-cluster-mutate
%%        decoders will see.
%%     3. Emits one TSV line:
%%          <description>\t<reply_hex>
%%
%% Input TSV format (one line per scenario):
%%   <description>\t<bif>\t<setup>\t<call_arg>
%%
%%   setup ops (';'-separated):
%%     spawn_named       -- oracle_target:start_named(cm_oracle_looper)
%%     kill_cm_looper    -- oracle_target:kill_named(cm_oracle_looper)
%%     unregister_safe   -- oracle_target:unregister_safe(cm_oracle_looper)
%%     suspend_cm_looper -- oracle_target:suspend_named(cm_oracle_looper)
%%     start_oracle_app  -- application:start(oracle_app)
%%     stop_oracle_app   -- application:stop(oracle_app) (catch)
%%
%% OTP sources:
%%   erts/preloaded/src/erlang.erl (exit/2, process_flag/2, suspend_process/1,
%%   resume_process/1, register/2, unregister/1)
%%   lib/kernel/src/application.erl (start/1, stop/1)
%% See ADR 0008 for the oracle discipline.

-mode(compile).

%% All logic that needs to run on the peer lives in oracle_target.
%% No anonymous funs from the control node are passed to the peer.
oracle_target_src() ->
    "-module(oracle_target).\n"
    "-export([start/0, start_named/1, kill_named/1, unregister_safe/1,\n"
    "         suspend_named/1, resume_named/1,\n"
    "         suspend_and_release/1, suspend_then_resume/1,\n"
    "         exit_named/2,\n"
    "         process_flag_trap_exit_to_false/0, register_fresh/1, loop/0]).\n"
    "start() -> erlang:spawn(oracle_target, loop, []).\n"
    "start_named(Name) ->\n"
    "    case erlang:whereis(Name) of\n"
    "        Pid when is_pid(Pid) -> Pid;\n"
    "        undefined ->\n"
    "            Pid = erlang:spawn(oracle_target, loop, []),\n"
    "            erlang:register(Name, Pid),\n"
    "            Pid\n"
    "    end.\n"
    "kill_named(Name) ->\n"
    "    case erlang:whereis(Name) of\n"
    "        undefined -> ok;\n"
    "        Pid -> erlang:exit(Pid, kill)\n"
    "    end,\n"
    "    timer:sleep(20).\n"
    "unregister_safe(Name) ->\n"
    "    try erlang:unregister(Name) catch _:_ -> ok end.\n"
    "suspend_named(Name) ->\n"
    "    Pid = erlang:whereis(Name),\n"
    "    erlang:suspend_process(Pid).\n"
    "resume_named(Name) ->\n"
    "    Pid = erlang:whereis(Name),\n"
    "    erlang:resume_process(Pid).\n"
    "%% Suspend then immediately resume in the same process.\n"
    "%% Returns the suspend_process result (true). Used for suspend_alive oracle.\n"
    "suspend_and_release(Name) ->\n"
    "    Pid = erlang:whereis(Name),\n"
    "    Result = erlang:suspend_process(Pid),\n"
    "    erlang:resume_process(Pid),\n"
    "    Result.\n"
    "%% Suspend then immediately resume; returns resume_process result (true).\n"
    "%% Used for resume_alive oracle. Both steps in same process.\n"
    "suspend_then_resume(Name) ->\n"
    "    Pid = erlang:whereis(Name),\n"
    "    erlang:suspend_process(Pid),\n"
    "    erlang:resume_process(Pid).\n"
    "exit_named(Name, Reason) ->\n"
    "    Pid = erlang:whereis(Name),\n"
    "    erlang:exit(Pid, Reason).\n"
    "%% Set trap_exit to true, then set to false; returns the old value (true).\n"
    "%% Both steps happen in the same process so the second call sees true.\n"
    "process_flag_trap_exit_to_false() ->\n"
    "    erlang:process_flag(trap_exit, true),\n"
    "    erlang:process_flag(trap_exit, false).\n"
    "%% Spawn a new looper and register it. Raises badarg if Name is taken.\n"
    "register_fresh(Name) ->\n"
    "    Pid = erlang:spawn(oracle_target, loop, []),\n"
    "    erlang:register(Name, Pid).\n"
    "loop() -> receive stop -> ok; _ -> loop() end.\n".

%% A minimal OTP application module used for application:start/stop scenarios.
oracle_app_src() ->
    "-module(oracle_app).\n"
    "-behaviour(application).\n"
    "-export([start/2, stop/1]).\n"
    "start(_Type, _Args) ->\n"
    "    {ok, erlang:spawn(oracle_target, loop, [])}.\n"
    "stop(_State) -> ok.\n".

oracle_app_spec_src() ->
    "{application, oracle_app,\n"
    " [{description, \"oracle test app\"},\n"
    "  {vsn, \"1.0\"},\n"
    "  {modules, [oracle_app]},\n"
    "  {applications, [kernel, stdlib]},\n"
    "  {mod, {oracle_app, []}}\n"
    " ]}.\n".

main(_) ->
    _ = os:cmd("epmd -daemon"),
    timer:sleep(200),
    {ok, _} = net_kernel:start(['cm_oracle_ctrl@127.0.0.1', longnames]),
    erlang:set_cookie(node(), 'cm_oracle_cookie'),
    Common = #{host => "127.0.0.1", longnames => true,
               connection => standard_io,
               args => ["-setcookie", "cm_oracle_cookie",
                        "-kernel", "error_logger", "silent"]},
    {ok, Peer, PeerNode} = peer:start_link(Common#{name => cm_oracle_peer}),
    timer:sleep(100),
    load_oracle_target(Peer),
    load_oracle_app(Peer),
    Lines = read_lines(),
    lists:foreach(fun(Line) -> run_scenario(Peer, PeerNode, Line) end, Lines),
    peer:stop(Peer),
    halt(0).

read_lines() ->
    case io:get_line("") of
        eof -> [];
        {error, _} -> [];
        Line -> [string:trim(Line, trailing, "\n") | read_lines()]
    end.

load_oracle_target(Peer) ->
    Src = oracle_target_src(),
    {ok, Mod, Bin} = compile:forms(scan_forms(Src), [binary]),
    {module, Mod} = peer:call(Peer, code, load_binary, [Mod, "oracle_target.beam", Bin]),
    ok.

load_oracle_app(Peer) ->
    AppSrc = oracle_app_src(),
    {ok, Mod, Bin} = compile:forms(scan_forms(AppSrc), [binary]),
    {module, Mod} = peer:call(Peer, code, load_binary, [Mod, "oracle_app.beam", Bin]),
    SpecStr = oracle_app_spec_src(),
    {ok, Toks, _} = erl_scan:string(SpecStr),
    {ok, AppSpec} = erl_parse:parse_term(Toks),
    ok = peer:call(Peer, application, load, [AppSpec]),
    ok.

run_scenario(_Peer, _PeerNode, "") ->
    ok;
run_scenario(Peer, PeerNode, Line) ->
    Parts = string:split(Line, "\t", all),
    [Desc, Bif, Setup, _CallArg] = Parts,
    apply_setup(Peer, Setup),
    Reply = invoke_bif(PeerNode, Bif),
    ReplyHex = bin2hex(term_to_binary(Reply)),
    io:format("~s\t~s~n", [Desc, ReplyHex]).

apply_setup(_Peer, "") ->
    ok;
apply_setup(Peer, Setup) ->
    Ops = string:split(Setup, ";", all),
    lists:foreach(fun(Op) -> apply_one_op(Peer, string:trim(Op)) end,
                  [O || O <- Ops, O =/= ""]).

apply_one_op(Peer, "spawn_named") ->
    peer:call(Peer, oracle_target, start_named, [cm_oracle_looper]);
apply_one_op(Peer, "kill_cm_looper") ->
    peer:call(Peer, oracle_target, kill_named, [cm_oracle_looper]);
apply_one_op(Peer, "unregister_safe") ->
    peer:call(Peer, oracle_target, unregister_safe, [cm_oracle_looper]);
apply_one_op(Peer, "suspend_cm_looper") ->
    peer:call(Peer, oracle_target, suspend_named, [cm_oracle_looper]);
apply_one_op(Peer, "start_oracle_app") ->
    _ = peer:call(Peer, application, start, [oracle_app]),
    ok;
apply_one_op(Peer, "stop_oracle_app") ->
    _ = (try peer:call(Peer, application, stop, [oracle_app]) catch _:_ -> ok end),
    ok;
apply_one_op(_Peer, Unknown) ->
    error({unknown_setup_op, Unknown}).

%% All BIF invocations go through rpc:call so the reply carries the
%% rpc exception-wrapping that the erly-cluster-mutate decoders will see.
invoke_bif(PeerNode, "exit_alive") ->
    rpc:call(PeerNode, oracle_target, exit_named, [cm_oracle_looper, kill]);
invoke_bif(PeerNode, "exit_normal") ->
    rpc:call(PeerNode, oracle_target, exit_named, [cm_oracle_looper, normal]);
invoke_bif(PeerNode, "process_flag_trap_exit_to_true") ->
    %% process_flag/2 runs in the rex worker; returns old value of trap_exit.
    %% rex default is trap_exit = false, so returns false.
    rpc:call(PeerNode, erlang, process_flag, [trap_exit, true]);
invoke_bif(PeerNode, "process_flag_trap_exit_to_false") ->
    %% Set trap_exit to true in the rex worker first, then set to false.
    %% Uses oracle_target's helper to do both steps in one rpc:call.
    rpc:call(PeerNode, oracle_target, process_flag_trap_exit_to_false, []);
invoke_bif(PeerNode, "process_flag_priority_to_high") ->
    rpc:call(PeerNode, erlang, process_flag, [priority, high]);
invoke_bif(PeerNode, "suspend_alive") ->
    %% suspend_and_release does suspend then resume in the same process so
    %% resume is permitted. Returns the suspend_process result (true).
    rpc:call(PeerNode, oracle_target, suspend_and_release, [cm_oracle_looper]);
invoke_bif(PeerNode, "resume_alive") ->
    %% suspend_then_resume does both steps in the same process (OTP requirement:
    %% the process that suspends must be the one that resumes).
    rpc:call(PeerNode, oracle_target, suspend_then_resume, [cm_oracle_looper]);
invoke_bif(PeerNode, "register_ok") ->
    rpc:call(PeerNode, oracle_target, register_fresh, [cm_oracle_looper]);
invoke_bif(PeerNode, "register_badarg") ->
    %% cm_oracle_looper is already registered (from register_ok); second
    %% register raises badarg -> {badrpc, {'EXIT', {badarg, _}}}.
    rpc:call(PeerNode, oracle_target, register_fresh, [cm_oracle_looper]);
invoke_bif(PeerNode, "unregister_ok") ->
    rpc:call(PeerNode, erlang, unregister, [cm_oracle_looper]);
invoke_bif(PeerNode, "unregister_badarg") ->
    %% cm_oracle_looper is not registered; raises badarg.
    rpc:call(PeerNode, erlang, unregister, [cm_oracle_looper]);
invoke_bif(PeerNode, "app_start_ok") ->
    rpc:call(PeerNode, application, start, [oracle_app]);
invoke_bif(PeerNode, "app_already_started") ->
    rpc:call(PeerNode, application, start, [oracle_app]);
invoke_bif(PeerNode, "app_stop_ok") ->
    rpc:call(PeerNode, application, stop, [oracle_app]);
invoke_bif(PeerNode, "app_stop_not_started") ->
    rpc:call(PeerNode, application, stop, [oracle_app]).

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
