#!/usr/bin/env escript
%%! -noshell
%% cluster_ets_probe.erl -- Erlang side of the erly-cluster ets oracle.
%%
%% Pins the `ets:all/0`, `ets:info/1`, `ets:info(T, fixed)`, and
%% `ets:info(T, safe_fixed_monotonic_time)` reply shapes used by the
%% erly-cluster `ets` submodule inline parsers.
%%
%% Architecture:
%%   The probe starts one real OTP peer node via the `peer` module.
%%   Before running scenarios it creates five ETS tables on the peer,
%%   all owned by a single long-lived guardian process so they survive
%%   the `peer:call` call boundary. The guardian process:
%%
%%     - Creates named tables: oracle_named_set (public set),
%%       oracle_named_bag (protected bag), oracle_named_ordered
%%       (private ordered_set), oracle_named_duplicate_bag
%%       (public duplicate_bag).
%%     - Creates one unnamed table (public set), returns the ref.
%%     - Calls `ets:safe_fixtable(oracle_named_set, true)` on itself
%%       so the fixation-state scenarios return a non-trivial Fixed
%%       reply for as long as it lives.
%%
%%   For each scenario:
%%     1. Invokes the declared operation via rpc:call/4.
%%     2. Emits one TSV line:
%%          <description>\t<reply_hex>
%%
%% Input TSV format (one line per scenario):
%%   <description>\t<op>\t<call_arg>
%%
%%   op:
%%     all              -- ets:all/0
%%     info_named       -- ets:info(oracle_named_set)   [named atom table]
%%     info_unnamed     -- ets:info(Ref)                [reference table]
%%     info_undefined   -- ets:info(oracle_absent)      [no such table]
%%     fixed_true       -- ets:info(oracle_named_set, fixed)  [is fixed]
%%     fixed_false      -- ets:info(oracle_named_bag, fixed)  [not fixed]
%%     fixed_undefined  -- ets:info(oracle_absent, fixed)     [no table]
%%     fixation_fixed   -- ets:info(oracle_named_set, safe_fixed_monotonic_time)
%%     fixation_unfixed -- ets:info(oracle_named_bag, safe_fixed_monotonic_time)
%%     fixation_undefined -- ets:info(oracle_absent, safe_fixed_monotonic_time)
%%     info_ordered_set -- ets:info(oracle_named_ordered)  [ordered_set type]
%%     info_bag         -- ets:info(oracle_named_bag)      [bag type]
%%     info_duplicate_bag -- ets:info(oracle_named_duplicate_bag)
%%                         [duplicate_bag type]
%%     info_private     -- ets:info(oracle_named_ordered)  [private protection]
%%
%%   call_arg: currently unused (use `-` for all ops).
%%
%% OTP source: lib/stdlib/src/ets.erl
%% See ADR 0008 for the oracle discipline.

-mode(compile).

%% A module that owns ETS tables and keeps them alive until it receives `stop`.
%% All tables are created in the guardian's process context so they live as
%% long as the guardian does. The unnamed table ref is sent back via `self()`.
guardian_src() ->
    "-module(oracle_ets_guardian).\n"
    "-export([start/1, loop/1]).\n"
    "start(Caller) ->\n"
    "    spawn(fun() -> init(Caller) end).\n"
    "init(Caller) ->\n"
    "    ets:new(oracle_named_set,\n"
    "            [named_table, public, set]),\n"
    "    ets:new(oracle_named_bag,\n"
    "            [named_table, protected, bag]),\n"
    "    ets:new(oracle_named_ordered,\n"
    "            [named_table, private, ordered_set]),\n"
    "    ets:new(oracle_named_duplicate_bag,\n"
    "            [named_table, public, duplicate_bag]),\n"
    "    Ref = ets:new(oracle_unnamed,\n"
    "                  [public, set]),\n"
    "    ets:safe_fixtable(oracle_named_set, true),\n"
    "    Caller ! {self(), ready, Ref},\n"
    "    loop(Ref).\n"
    "loop(Ref) ->\n"
    "    receive\n"
    "        stop -> ok;\n"
    "        _ -> loop(Ref)\n"
    "    end.\n".

main(_) ->
    _ = os:cmd("epmd -daemon"),
    timer:sleep(200),
    {ok, _} = net_kernel:start(['clets_oracle_ctrl@127.0.0.1', longnames]),
    erlang:set_cookie(node(), 'clets_oracle_cookie'),
    Common = #{host => "127.0.0.1", longnames => true,
               connection => standard_io,
               args => ["-setcookie", "clets_oracle_cookie",
                        "-kernel", "error_logger", "silent"]},
    {ok, Peer, PeerNode} = peer:start_link(
        Common#{name => clets_oracle_peer}),
    load_guardian(Peer),
    UnnamedRef = start_guardian(Peer),
    Lines = read_lines(),
    lists:foreach(
        fun(Line) -> run_scenario(PeerNode, UnnamedRef, Line) end,
        Lines),
    peer:stop(Peer),
    halt(0).

read_lines() ->
    case io:get_line("") of
        eof -> [];
        {error, _} -> [];
        Line -> [string:trim(Line, trailing, "\n") | read_lines()]
    end.

load_guardian(Peer) ->
    Src = guardian_src(),
    {ok, Toks, _} = erl_scan:string(Src),
    Forms = split_dots(Toks, [], []),
    {ok, Mod, Bin} = compile:forms(Forms, [binary]),
    {module, Mod} = peer:call(
        Peer, code, load_binary,
        [Mod, "oracle_ets_guardian.beam", Bin]),
    ok.

start_guardian(Peer) ->
    %% Spawn the guardian process on the peer, passing the controller's pid so
    %% the guardian can send the unnamed table ref back.
    Self = self(),
    peer:call(Peer, oracle_ets_guardian, start, [Self]),
    %% Wait for the `ready` signal carrying the unnamed table ref.
    receive
        {_GuardianPid, ready, Ref} -> Ref
    after 5000 ->
        error(guardian_start_timeout)
    end.

run_scenario(_PeerNode, _UnnamedRef, "") ->
    ok;
run_scenario(PeerNode, UnnamedRef, Line) ->
    [Desc, Op, _CallArg] = string:split(Line, "\t", all),
    Reply = invoke_op(PeerNode, UnnamedRef, Op),
    ReplyHex = bin2hex(term_to_binary(Reply)),
    io:format("~s\t~s~n", [Desc, ReplyHex]).

invoke_op(PeerNode, _UnnamedRef, "all") ->
    rpc:call(PeerNode, ets, all, []);
invoke_op(PeerNode, _UnnamedRef, "info_named") ->
    rpc:call(PeerNode, ets, info, [oracle_named_set]);
invoke_op(PeerNode, UnnamedRef, "info_unnamed") ->
    rpc:call(PeerNode, ets, info, [UnnamedRef]);
invoke_op(PeerNode, _UnnamedRef, "info_undefined") ->
    rpc:call(PeerNode, ets, info, [oracle_absent]);
invoke_op(PeerNode, _UnnamedRef, "fixed_true") ->
    rpc:call(PeerNode, ets, info, [oracle_named_set, fixed]);
invoke_op(PeerNode, _UnnamedRef, "fixed_false") ->
    rpc:call(PeerNode, ets, info, [oracle_named_bag, fixed]);
invoke_op(PeerNode, _UnnamedRef, "fixed_undefined") ->
    rpc:call(PeerNode, ets, info, [oracle_absent, fixed]);
invoke_op(PeerNode, _UnnamedRef, "fixation_fixed") ->
    rpc:call(PeerNode, ets, info,
             [oracle_named_set, safe_fixed_monotonic_time]);
invoke_op(PeerNode, _UnnamedRef, "fixation_unfixed") ->
    rpc:call(PeerNode, ets, info,
             [oracle_named_bag, safe_fixed_monotonic_time]);
invoke_op(PeerNode, _UnnamedRef, "fixation_undefined") ->
    rpc:call(PeerNode, ets, info,
             [oracle_absent, safe_fixed_monotonic_time]);
invoke_op(PeerNode, _UnnamedRef, "info_ordered_set") ->
    rpc:call(PeerNode, ets, info, [oracle_named_ordered]);
invoke_op(PeerNode, _UnnamedRef, "info_bag") ->
    rpc:call(PeerNode, ets, info, [oracle_named_bag]);
invoke_op(PeerNode, _UnnamedRef, "info_duplicate_bag") ->
    rpc:call(PeerNode, ets, info, [oracle_named_duplicate_bag]);
invoke_op(PeerNode, _UnnamedRef, "info_private") ->
    rpc:call(PeerNode, ets, info, [oracle_named_ordered]).

%% -- Module compilation helpers ----------------------------------------------

split_dots([], _Cur, Acc) ->
    [begin {ok, F} = erl_parse:parse_form(T), F end
     || T <- lists:reverse(Acc)];
split_dots([{dot, _} = D | R], Cur, Acc) ->
    split_dots(R, [], [lists:reverse([D | Cur]) | Acc]);
split_dots([T | R], Cur, Acc) ->
    split_dots(R, [T | Cur], Acc).

bin2hex(B) ->
    binary_to_list(<< <<(hex_digit(N))>> || <<N:4>> <= B >>).

hex_digit(N) when N < 10 -> $0 + N;
hex_digit(N) -> $a + N - 10.
