#!/usr/bin/env escript
%%! -noshell
%% system_info_probe.erl -- Erlang side of the erly-system-info
%%                          differential oracle.
%%
%% Pins representative `erlang:system_info/1` decoder branches against
%% a real OTP runtime.  Not every key is covered -- the goal is one
%% scenario per distinct decode branch in `parse_system_info_reply`:
%% String, UnsignedInteger, Integer, Boolean, EmuFlavor, BuildKind,
%% LogicalProcessors (int variant), TimeOffset, TimeWarpMode, HeapSizes,
%% OpaqueTerm, CpuQuota (unknown variant), MultiScheduling, DynamicTrace,
%% plus statistics/1 (Integer, Pair, GarbageCollection, Io, IntegerList)
%% and memory/0, memory/1, and nodes/0.
%%
%% Architecture:
%%   The probe starts one real OTP peer node (`Peer` pid / `PeerNode`
%%   atom) via the `peer` module.  For each scenario it:
%%     1. Invokes the BIF via rpc:call/4 on the PEER NODE (with its
%%        exception-wrapping intact -- this is the wire shape the
%%        erly-system-info decoders will see).
%%     2. Emits one TSV line:
%%          <description>\t<reply_hex>\t<key>
%%          (<key> is echoed for provenance; not parsed by the Rust side.)
%%
%% Input TSV format (one line per scenario):
%%   <description>\t<bif>\t<call_arg>
%%
%%   bif:      system_info | statistics | memory | memory_one | nodes
%%   call_arg: atom to pass to the BIF, or "-" for no-arg BIFs (memory/0,
%%             nodes/0).
%%
%% OTP source: erts/preloaded/src/erlang.erl
%% See ADR 0008 for the oracle discipline.

-mode(compile).

main(_) ->
    _ = os:cmd("epmd -daemon"),
    timer:sleep(200),
    {ok, _} = net_kernel:start(['si_oracle_ctrl@127.0.0.1', longnames]),
    erlang:set_cookie(node(), 'si_oracle_cookie'),
    Common = #{host => "127.0.0.1", longnames => true,
               connection => standard_io,
               args => ["-setcookie", "si_oracle_cookie"]},
    {ok, Peer, PeerNode} = peer:start_link(Common#{name => si_oracle_peer}),
    Lines = read_lines(),
    lists:foreach(fun(Line) -> run_scenario(PeerNode, Line) end, Lines),
    peer:stop(Peer),
    halt(0).

read_lines() ->
    case io:get_line("") of
        eof -> [];
        {error, _} -> [];
        Line -> [string:trim(Line, trailing, "\n") | read_lines()]
    end.

run_scenario(_PeerNode, "") ->
    ok;
run_scenario(PeerNode, Line) ->
    [Desc, Bif, CallArg] = string:split(Line, "\t", all),
    Reply = invoke_bif(PeerNode, Bif, CallArg),
    ReplyHex = bin2hex(term_to_binary(Reply)),
    io:format("~s\t~s\t~s~n", [Desc, ReplyHex, CallArg]).

invoke_bif(PeerNode, "system_info", Arg) ->
    Key = list_to_atom(Arg),
    rpc:call(PeerNode, erlang, system_info, [Key]);
invoke_bif(PeerNode, "statistics", Arg) ->
    Key = list_to_atom(Arg),
    rpc:call(PeerNode, erlang, statistics, [Key]);
invoke_bif(PeerNode, "memory", "-") ->
    rpc:call(PeerNode, erlang, memory, []);
invoke_bif(PeerNode, "memory_one", Arg) ->
    Key = list_to_atom(Arg),
    rpc:call(PeerNode, erlang, memory, [Key]);
invoke_bif(PeerNode, "nodes", "-") ->
    rpc:call(PeerNode, erlang, nodes, []).

bin2hex(B) ->
    binary_to_list(<< <<(hex_digit(N))>> || <<N:4>> <= B >>).

hex_digit(N) when N < 10 -> $0 + N;
hex_digit(N) -> $a + N - 10.
