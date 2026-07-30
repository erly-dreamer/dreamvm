#!/usr/bin/env escript
%%! -noshell
%% persistent_term_probe.erl -- Erlang side of the erly-persistent-term
%%                               differential oracle.
%%
%% Pins all four `persistent_term` BIF decoders against the real OTP runtime.
%%
%% Architecture:
%%   The probe starts one real OTP node (`Peer` pid, `PeerNode` name) via the
%%   `peer` module. For each scenario it:
%%     1. Erases all persistent_term state on the peer (iterate get/0,
%%        erase/1 each key) so scenarios are isolated. Uses peer:call/4 for
%%        control ops (no rpc exception-wrapping needed here).
%%     2. Captures baseline counts BEFORE the scenario's setup ops via
%%        peer:call/4 for raw results.
%%     3. Applies the declared setup ops via peer:call/4.
%%     4. Invokes the declared BIF via rpc:call/4 (with the peer NODE NAME),
%%        capturing the raw rpc reply with its exception-wrapping intact.
%%        This is the wire shape the erly-persistent-term decoders will see.
%%     5. Emits one TSV line:
%%          <description>\t<reply_hex>\t<baseline_count>\t<baseline_info_count>
%%          \t<baseline_info_memory>
%%
%% Input TSV format (one line per scenario):
%%   <description>\t<setup_ops>\t<bif>\t<call_args>
%%
%%   setup_ops: ';'-separated 'put:KEY:VALUE' ops; KEY = atom, VALUE = integer
%%              or atom. Empty string = no setup.
%%   bif: one of get_all | get | get_default | info | put | put_new | erase
%%   call_args: for get / erase: KEY atom string
%%              for get_default / put: KEY|VALUE (split on '|'); VALUE is an
%%                integer if parseable, otherwise an atom
%%              for get_all / info: ignored (may be placeholder "-")
%%
%% Baseline fields (captured BEFORE setup ops):
%%   baseline_count       -- number of entries from get/0
%%   baseline_info_count  -- #{count} from info/0
%%   baseline_info_memory -- #{memory} from info/0
%%
%% OTP source: erts/preloaded/src/persistent_term.erl
%% See ADR 0008 for the oracle discipline.

-mode(compile).

main(_) ->
    _ = os:cmd("epmd -daemon"),
    timer:sleep(200),
    {ok, _} = net_kernel:start(['pt_oracle_ctrl@127.0.0.1', longnames]),
    erlang:set_cookie(node(), 'pt_oracle_cookie'),
    Common = #{host => "127.0.0.1", longnames => true,
               connection => standard_io,
               args => ["-setcookie", "pt_oracle_cookie"]},
    {ok, Peer, PeerNode} = peer:start_link(Common#{name => pt_oracle_peer}),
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

%% Each input line: <description>\t<setup_ops>\t<bif>\t<call_args>
run_scenario(_Peer, _PeerNode, "") ->
    ok;
run_scenario(Peer, PeerNode, Line) ->
    [Desc, OpsStr, BifStr, CallArgs] = string:split(Line, "\t", all),

    %% Erase all persistent terms before this scenario so they are isolated.
    %% peer:call raises on failure; erase can fail silently if a key was
    %% already removed -- use rpc:call here so we can ignore {badrpc,...}.
    AllBeforeErase = peer:call(Peer, persistent_term, get, []),
    lists:foreach(
        fun({K, _V}) ->
            rpc:call(PeerNode, persistent_term, erase, [K])
        end,
        AllBeforeErase
    ),

    %% Capture baseline counts BEFORE setup ops.
    BaselineAll   = peer:call(Peer, persistent_term, get, []),
    BaselineInfo  = peer:call(Peer, persistent_term, info, []),
    BaselineCount      = length(BaselineAll),
    BaselineInfoCount  = maps:get(count,  BaselineInfo),
    BaselineInfoMemory = maps:get(memory, BaselineInfo),

    %% Apply setup ops via peer:call (we want them to succeed, not be wrapped).
    apply_ops(Peer, OpsStr),

    %% Invoke the BIF via rpc:call (with the NODE NAME) to get the rpc-wrapped
    %% reply -- this is the wire shape that erly-persistent-term decoders see.
    Reply = invoke_bif(PeerNode, BifStr, CallArgs),
    ReplyHex = bin2hex(term_to_binary(Reply)),

    io:format("~s\t~s\t~w\t~w\t~w~n",
              [Desc, ReplyHex,
               BaselineCount, BaselineInfoCount, BaselineInfoMemory]).

%% Apply ';'-separated 'put:KEY:VALUE' ops via peer:call.
apply_ops(_Peer, "") ->
    ok;
apply_ops(Peer, OpsStr) ->
    Ops = string:split(OpsStr, ";", all),
    lists:foreach(
        fun(Op) ->
            case string:split(Op, ":", all) of
                ["put", KeyStr, ValStr] ->
                    Key = list_to_atom(KeyStr),
                    Val = parse_value(ValStr),
                    peer:call(Peer, persistent_term, put, [Key, Val]);
                _ ->
                    ok
            end
        end,
        Ops
    ).

%% Parse a value string: integer if parseable, otherwise atom.
parse_value(S) ->
    try list_to_integer(S)
    catch _:_ -> list_to_atom(S)
    end.

%% Invoke the BIF on the peer NODE (rpc:call takes a node atom) and return
%% the raw rpc:call reply, including any exception wrapping.
invoke_bif(PeerNode, "get_all", _CallArgs) ->
    rpc:call(PeerNode, persistent_term, get, []);
invoke_bif(PeerNode, "get", KeyStr) ->
    Key = list_to_atom(KeyStr),
    rpc:call(PeerNode, persistent_term, get, [Key]);
invoke_bif(PeerNode, "get_default", CallArgs) ->
    [KeyStr, DefaultStr] = string:split(CallArgs, "|", all),
    Key     = list_to_atom(KeyStr),
    Default = list_to_atom(DefaultStr),
    rpc:call(PeerNode, persistent_term, get, [Key, Default]);
invoke_bif(PeerNode, "info", _CallArgs) ->
    rpc:call(PeerNode, persistent_term, info, []);
invoke_bif(PeerNode, "put", CallArgs) ->
    [KeyStr, ValStr] = string:split(CallArgs, "|", all),
    Key = list_to_atom(KeyStr),
    Val = parse_value(ValStr),
    rpc:call(PeerNode, persistent_term, put, [Key, Val]);
invoke_bif(PeerNode, "put_new", CallArgs) ->
    [KeyStr, ValStr] = string:split(CallArgs, "|", all),
    Key = list_to_atom(KeyStr),
    Val = parse_value(ValStr),
    rpc:call(PeerNode, persistent_term, put_new, [Key, Val]);
invoke_bif(PeerNode, "erase", KeyStr) ->
    Key = list_to_atom(KeyStr),
    rpc:call(PeerNode, persistent_term, erase, [Key]).

bin2hex(B) ->
    binary_to_list(<< <<(hex_digit(N))>> || <<N:4>> <= B >>).

hex_digit(N) when N < 10 -> $0 + N;
hex_digit(N) -> $a + N - 10.
