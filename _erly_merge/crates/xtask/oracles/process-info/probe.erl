#!/usr/bin/env escript
%%! -noshell
%% process_info_probe.erl -- Erlang side of the erly-process-info
%%                            differential oracle.
%%
%% Pins the `parse_process_info_reply` and `parse_processes_reply`
%% decoders against the real OTP runtime.
%%
%% Architecture:
%%   The probe starts one real OTP node (`Peer` pid, `PeerNode` name)
%%   via the `peer` module. Three pids are prepared on the peer:
%%
%%   TargetPid  -- long-lived process (timer:sleep/1 via peer:call/4);
%%                 no registered name, empty dictionary.
%%   NamedPid   -- same, registered as `oracle_named` via peer:call/4.
%%   DictPid    -- the rex server on the peer, whose process dictionary
%%                 is populated via rpc:call/4 (`erlang:put/2`). Using
%%                 the rex server avoids the escript-closure issue
%%                 (peer:call sends a fun that is compiled into the
%%                 escript module; closures are not available on the
%%                 peer) while still giving us a non-empty dictionary.
%%
%%   For each scenario the probe:
%%     1. Reads one TSV input line: <description><TAB><scenario><TAB><extra>
%%     2. Invokes the appropriate BIF via rpc:call/4 -- the exact wire
%%        shape the erly-process-info decoders will see.
%%     3. Emits one TSV output line: <description><TAB><reply_hex>
%%
%% Input TSV format (one line per scenario):
%%   description  -- human-readable label, echoed back in the oracle
%%   scenario     -- one of:
%%                     single_item        erlang:process_info(Pid, Item)
%%                     multi_item         erlang:process_info(Pid, [I1, I2, ...])
%%                     all_items          erlang:process_info(Pid)
%%                     dead_pid           erlang:process_info(DeadPid, [memory])
%%                     named_pid          erlang:process_info(NamedPid, [registered_name])
%%                     unregistered_name  erlang:process_info(Pid, [registered_name]) -> []
%%                     dict_pid           erlang:process_info(DictPid, [dictionary])
%%                     processes          erlang:processes()
%%                     process_flag_local     erlang:process_flag(TargetPid, save_calls, N)
%%                     process_flag_nonlocal  erlang:process_flag(ControlPid, save_calls, 1)
%%                                             -- ControlPid lives on the escript's own
%%                                             control node, not PeerNode, so OTP's
%%                                             "Pid must be a local process" check
%%                                             (erlang.erl line 5514) raises badarg.
%%   extra        -- Item atom (single_item), comma-separated atoms (multi_item),
%%                   save_calls N value (process_flag_local), or "-" (all others)
%%
%% OTP source:
%%   ~/github/erlang/otp/erts/emulator/beam/erl_bif_info.c
%%   ~/github/erlang/otp/erts/preloaded/src/erlang.erl
%% See ADR 0008 for the oracle discipline.

-mode(compile).

main(_) ->
    _ = os:cmd("epmd -daemon"),
    timer:sleep(200),
    {ok, _} = net_kernel:start(['pi_oracle_ctrl@127.0.0.1', longnames]),
    erlang:set_cookie(node(), 'pi_oracle_cookie'),
    Common = #{host => "127.0.0.1", longnames => true,
               connection => standard_io,
               args => ["-setcookie", "pi_oracle_cookie"]},
    {ok, Peer, PeerNode} = peer:start_link(Common#{name => pi_oracle_peer}),

    %% Spawn a long-lived anonymous target pid using timer:sleep/1.
    %% peer:call/4 sends a module/function reference (no closure needed).
    TargetPid = peer:call(Peer, erlang, spawn, [timer, sleep, [60000]]),

    %% Spawn and register a named pid.
    NamedPid = peer:call(Peer, erlang, spawn, [timer, sleep, [60000]]),
    peer:call(Peer, erlang, register, [oracle_named, NamedPid]),
    timer:sleep(50),

    %% Use the `application_controller` process for the dictionary scenario.
    %% It always has OTP-internal entries (`$initial_call`, `$ancestors`)
    %% in its process dictionary, which exercises the dictionary decoder
    %% against the real OTP wire shape without requiring us to inject state
    %% into a spawned process (which is awkward across the closure boundary).
    DictPid = rpc:call(PeerNode, erlang, whereis, [application_controller]),

    Lines = read_lines(),
    lists:foreach(
        fun(Line) ->
            run_scenario(PeerNode, TargetPid, NamedPid, DictPid, Line)
        end,
        Lines
    ),
    peer:stop(Peer),
    halt(0).

read_lines() ->
    case io:get_line("") of
        eof -> [];
        {error, _} -> [];
        Line -> [string:trim(Line, trailing, "\n") | read_lines()]
    end.

run_scenario(_PeerNode, _TargetPid, _NamedPid, _DictPid, "") ->
    ok;
run_scenario(PeerNode, TargetPid, NamedPid, DictPid, Line) ->
    [Desc, Scenario, Extra] = string:split(Line, "\t", all),
    Reply = invoke(PeerNode, TargetPid, NamedPid, DictPid, Scenario, Extra),
    ReplyHex = bin2hex(term_to_binary(Reply)),
    io:format("~s\t~s~n", [Desc, ReplyHex]).

invoke(PeerNode, _TargetPid, _NamedPid, _DictPid, "processes", _Extra) ->
    rpc:call(PeerNode, erlang, processes, []);

invoke(PeerNode, TargetPid, _NamedPid, _DictPid, "all_items", _Extra) ->
    rpc:call(PeerNode, erlang, process_info, [TargetPid]);

invoke(PeerNode, TargetPid, _NamedPid, _DictPid, "single_item", ItemStr) ->
    %% Use the list form [Item] so the reply is a proplist [{Key, Value}].
    %% The bare-atom form (process_info(Pid, atom)) returns {Key, Value}
    %% directly, which is a different shape not handled by
    %% parse_process_info_reply (that decoder expects a proplist or undefined).
    Item = list_to_atom(ItemStr),
    rpc:call(PeerNode, erlang, process_info, [TargetPid, [Item]]);

invoke(PeerNode, TargetPid, _NamedPid, _DictPid, "multi_item", Extra) ->
    Items = [list_to_atom(S) || S <- string:split(Extra, ",", all)],
    rpc:call(PeerNode, erlang, process_info, [TargetPid, Items]);

invoke(PeerNode, _TargetPid, NamedPid, _DictPid, "named_pid", _Extra) ->
    rpc:call(PeerNode, erlang, process_info, [NamedPid, [registered_name]]);

invoke(PeerNode, TargetPid, _NamedPid, _DictPid, "unregistered_name", _Extra) ->
    rpc:call(PeerNode, erlang, process_info, [TargetPid, [registered_name]]);

invoke(PeerNode, _TargetPid, _NamedPid, DictPid, "dict_pid", _Extra) ->
    rpc:call(PeerNode, erlang, process_info, [DictPid, [dictionary]]);

invoke(PeerNode, _TargetPid, _NamedPid, _DictPid, "dead_pid", _Extra) ->
    %% Spawn a process on the peer that exits immediately with `normal`.
    %% A `normal` exit produces no error report; the pid is dead by the
    %% time we query it. The pid must belong to the peer node for
    %% process_info to return the atom `undefined` (not raise badarg).
    DeadPid = rpc:call(PeerNode, erlang, spawn, [erlang, exit, [normal]]),
    timer:sleep(50),
    rpc:call(PeerNode, erlang, process_info, [DeadPid, [memory]]);

invoke(PeerNode, TargetPid, _NamedPid, _DictPid, "process_flag_local", NStr) ->
    %% TargetPid is local to PeerNode, so process_flag/3's "Pid must be a
    %% local process" check (erlang.erl line 5514) passes. TargetPid has
    %% never had save_calls set, so the reply is the flag's default: 0.
    N = list_to_integer(NStr),
    rpc:call(PeerNode, erlang, process_flag, [TargetPid, save_calls, N]);

invoke(PeerNode, _TargetPid, _NamedPid, _DictPid, "process_flag_nonlocal", _Extra) ->
    %% self() here is the escript's own control-node process
    %% ('pi_oracle_ctrl@127.0.0.1'), not local to PeerNode
    %% ('pi_oracle_peer@...'). erlang:process_flag/3 raises badarg for a
    %% non-local Pid (erlang.erl line 5514); rpc:call/4 wraps the
    %% exception as {badrpc, {'EXIT', {badarg, _}}}.
    rpc:call(PeerNode, erlang, process_flag, [self(), save_calls, 1]);

invoke(_PeerNode, _TargetPid, _NamedPid, _DictPid, Unknown, _Extra) ->
    exit({unknown_scenario, Unknown}).

bin2hex(B) ->
    binary_to_list(<< <<(hex_digit(N))>> || <<N:4>> <= B >>).

hex_digit(N) when N < 10 -> $0 + N;
hex_digit(N) -> $a + N - 10.
