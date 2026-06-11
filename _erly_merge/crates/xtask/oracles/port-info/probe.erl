#!/usr/bin/env escript
%%! -noshell
%% port_info_probe.erl -- Erlang side of the erly-port-info
%%                         differential oracle.
%%
%% Pins `parse_ports_reply`, `parse_port_info_reply`, and
%% `parse_port_info_item_reply` against the real OTP runtime.
%%
%% Architecture:
%%   The probe opens a single live `cat` port (spawned via
%%   `open_port({spawn, "cat"}, ...)`, so it carries a real os_pid) and
%%   owns it on the escript's own (long-lived) main process for the
%%   duration of the run. No peer node is needed: a port is a valid OTP
%%   identity term regardless of which node opened it, and the decoders
%%   under test are pure functions over the ETF reply bytes -- they do
%%   not care about node identity. Owning the port on the main process
%%   is the simplest faithful exercise of the live port_info path.
%%
%%   A separate port is opened and immediately closed to capture the
%%   dead-port `undefined` reply for both port_info/1 and port_info/2.
%%
%%   For each scenario the probe:
%%     1. Reads one TSV input line: <description>\t<scenario>\t<extra>
%%     2. Invokes the appropriate BIF directly -- the exact term shape
%%        the erly-port-info decoders will see once round-tripped through
%%        ETF.
%%     3. Emits one TSV output line: <description>\t<reply_hex>, where
%%        reply_hex is term_to_binary(Reply) in hex.
%%
%% Input TSV format (one line per scenario):
%%   description  -- human-readable label, echoed back in the oracle
%%   scenario     -- one of:
%%                     ports_all              erlang:ports()
%%                     info1                  erlang:port_info(Port)
%%                     info2                  erlang:port_info(Port, Item)
%%                     info2_regname_absent   port_info(Port, registered_name) -> []
%%                     info2_regname_present  port_info(Port, registered_name) -> {_,Atom}
%%                     dead_info1             erlang:port_info(DeadPort)
%%                     dead_info2             erlang:port_info(DeadPort, id)
%%   extra        -- Item atom (info2 only) or "-"
%%
%% OTP source:
%%   erts/preloaded/src/erlang.erl:12248-12322 (port_info specs)
%%   erts/emulator/beam/erl_bif_info.c          (erts_bld_port_info)
%% See ADR 0008 for the oracle discipline.

-mode(compile).

main(_) ->
    %% Live spawned port owned by this (long-lived) process. `cat` echoes
    %% stdin to stdout and stays alive until closed.
    Port = open_port({spawn, "cat"}, [binary]),

    %% A dead port: open, then close, so port_info returns `undefined`.
    DeadPort = open_port({spawn, "cat"}, [binary]),
    true = port_close(DeadPort),
    timer:sleep(50),

    Lines = read_lines(),
    lists:foreach(
        fun(Line) -> run_scenario(Port, DeadPort, Line) end,
        Lines
    ),
    _ = try port_close(Port) catch _:_ -> ok end,
    halt(0).

read_lines() ->
    case io:get_line("") of
        eof -> [];
        {error, _} -> [];
        Line -> [string:trim(Line, trailing, "\n") | read_lines()]
    end.

run_scenario(_Port, _DeadPort, "") ->
    ok;
run_scenario(Port, DeadPort, Line) ->
    [Desc, Scenario, Extra] = string:split(Line, "\t", all),
    Reply = invoke(Port, DeadPort, Scenario, Extra),
    ReplyHex = bin2hex(term_to_binary(Reply)),
    io:format("~s\t~s~n", [Desc, ReplyHex]).

invoke(_Port, _DeadPort, "ports_all", _Extra) ->
    erlang:ports();

invoke(Port, _DeadPort, "info1", _Extra) ->
    erlang:port_info(Port);

invoke(Port, _DeadPort, "info2", ItemStr) ->
    Item = list_to_atom(ItemStr),
    erlang:port_info(Port, Item);

invoke(Port, _DeadPort, "info2_regname_absent", _Extra) ->
    %% The port has no registered name yet: OTP returns the bare `[]`.
    erlang:port_info(Port, registered_name);

invoke(Port, _DeadPort, "info2_regname_present", _Extra) ->
    %% Register the port, then query: OTP returns {registered_name, Atom}.
    %% Registration is idempotent for the run; guard against a re-run.
    case whereis(oracle_port) of
        undefined -> register(oracle_port, Port);
        _ -> ok
    end,
    erlang:port_info(Port, registered_name);

invoke(_Port, DeadPort, "dead_info1", _Extra) ->
    erlang:port_info(DeadPort);

invoke(_Port, DeadPort, "dead_info2", _Extra) ->
    erlang:port_info(DeadPort, id);

invoke(_Port, _DeadPort, Unknown, _Extra) ->
    exit({unknown_scenario, Unknown}).

bin2hex(B) ->
    binary_to_list(<< <<(hex_digit(N))>> || <<N:4>> <= B >>).

hex_digit(N) when N < 10 -> $0 + N;
hex_digit(N) -> $a + N - 10.
