#!/usr/bin/env escript
%%! -noshell
%% pg_host_probe.erl -- Erlang side of the erly-pg-host differential oracle.
%%
%% Pins erly-pg-host-{blocking,tokio}'s cross-node peer-broadcast state
%% machine against the real OTP `pg` / `data_publisher` protocol (OTP 29+).
%%
%% Architecture: for each scenario the probe starts two real OTP nodes via
%% the `peer` module (stdio-connected to this control node, dist-connected to
%% each other through epmd):
%%
%%   * Node A runs the real OTP `pg` scope. We drive a sequence of
%%     join / leave operations on it.
%%   * Node B runs a faithful *recorder* peer registered under the scope
%%     name. The recorder speaks just enough of the protocol to be treated
%%     as a real peer by A (it replies to {discover,...} with its own empty
%%     {local_data,...} and a {discover,...} back), and records every term A
%%     sends it -- discover, local_data, update -- as `term_to_binary` bytes.
%%
%% Separately, in a second pass with the SAME A-operation sequence, node B
%% runs the *real* OTP `pg` scope instead of the recorder, and we capture
%% B's resulting get_members / get_local_members view for each group. That is
%% the membership a faithful peer must converge to.
%%
%% The probe emits one output line per scenario:
%%
%%   <description>\t<msgs_hex_csv>\t<members_csv>\t<local_members_csv>
%%
%% where:
%%   msgs_hex_csv      -- comma-separated term_to_binary hex of each protocol
%%                        term node A sent to the recorder peer, in order.
%%   members_csv       -- "group=pidhex|pidhex;group2=..." get_members on B.
%%   local_members_csv -- same shape, get_local_members on B (should be empty:
%%                        A's members are remote to B).
%%
%% The Rust oracle test (crates/erly-pg-host-tokio/tests/oracle.rs) decodes
%% the captured terms with erly-etf, feeds them through PgHost's state
%% machine, and asserts PgHost's overlay view matches the captured OTP-B view.
%%
%% Pid identity differs run-to-run, so the Rust test compares the SET of
%% member pids decoded from the captured A->B `update`/`local_data` terms
%% against PgHost's resulting members -- both come from the same captured
%% bytes, so identity lines up. The OTP-B view confirms OTP itself converges
%% to that same set.
%%
%% OTP source: lib/kernel/src/data_publisher.erl, lib/kernel/src/pg.erl.
%% See ADR 0008 for the oracle discipline.

-mode(compile).

main(_) ->
    %% The two scenario nodes connect over real dist, which needs epmd.
    %% Launch a daemon (idempotent: a running daemon makes this a no-op).
    _ = os:cmd("epmd -daemon"),
    timer:sleep(200),
    {ok, _} = net_kernel:start(['pg_oracle_ctrl@127.0.0.1', longnames]),
    erlang:set_cookie(node(), 'pg_oracle_cookie'),
    Lines = read_lines(),
    lists:foreach(fun run_scenario/1, Lines),
    halt(0).

read_lines() ->
    case io:get_line("") of
        eof -> [];
        {error, _} -> [];
        Line -> [string:trim(Line, trailing, "\n") | read_lines()]
    end.

%% Each input line is TSV: <description>\t<ops>
%% where ops is a ';'-separated list of "join:GROUP:N" / "leave:GROUP:N"
%% operating on a per-scenario pool of member pids indexed by N.
run_scenario("") ->
    ok;
run_scenario(Line) ->
    [Desc, OpsStr] = string:split(Line, "\t", all),
    Ops = parse_ops(OpsStr),
    {MsgsHex, GroupsTouched} = capture_messages(Ops),
    {Members, Local} = capture_membership(Ops, GroupsTouched),
    io:format("~s\t~s\t~s\t~s~n", [Desc, MsgsHex, Members, Local]).

parse_ops(OpsStr) ->
    [parse_op(O) || O <- string:split(OpsStr, ";", all), O =/= ""].

parse_op(O) ->
    case string:split(O, ":", all) of
        [Verb, Group, NStr] ->
            {list_to_atom(Verb), list_to_atom(Group), list_to_integer(NStr)}
    end.

%% -- Pass 1: capture the protocol terms A sends to a recorder peer. --------
capture_messages(Ops) ->
    {P1, P2, _N1} = start_pair(),
    load_recorder(P2),
    Rec = peer:call(P2, recorder, start, [s]),
    {ok, _} = peer:call(P1, pg, start, [s]),
    timer:sleep(400),
    Pids = spawn_pool(P1, max_index(Ops)),
    Groups = apply_ops(P1, Ops, Pids),
    timer:sleep(400),
    Captured = peer:call(P2, recorder, dump, [Rec]),
    peer:stop(P1), peer:stop(P2),
    Hex = [bin2hex(term_to_binary(T)) || T <- Captured],
    {string:join(Hex, ","), Groups}.

%% -- Pass 2: capture the membership a real OTP B scope converges to. -------
capture_membership(Ops, Groups) ->
    {P1, P2, _N1} = start_pair(),
    {ok, _} = peer:call(P1, pg, start, [s]),
    {ok, _} = peer:call(P2, pg, start, [s]),
    timer:sleep(400),
    Pids = spawn_pool(P1, max_index(Ops)),
    _ = apply_ops(P1, Ops, Pids),
    timer:sleep(500),
    Members = render_membership(P2, get_members, Groups),
    Local = render_membership(P2, get_local_members, Groups),
    peer:stop(P1), peer:stop(P2),
    {Members, Local}.

start_pair() ->
    Common = #{host => "127.0.0.1", longnames => true,
               connection => standard_io,
               args => ["-setcookie", "pg_oracle_cookie"]},
    {ok, P1, N1} = peer:start_link(Common#{name => pg_oracle_a}),
    {ok, P2, _N2} = peer:start_link(Common#{name => pg_oracle_b}),
    true = peer:call(P2, net_kernel, connect_node, [N1]),
    {P1, P2, N1}.

%% Spawn N long-lived member processes on the A node, returning the pid list.
spawn_pool(_P1, 0) ->
    [];
spawn_pool(P1, N) ->
    [peer:call(P1, erlang, spawn, [timer, sleep, [600000]]) || _ <- lists:seq(1, N)].

max_index(Ops) ->
    lists:foldl(fun({_V, _G, N}, Acc) -> max(N, Acc) end, 0, Ops).

apply_ops(P1, Ops, Pids) ->
    lists:foldl(
        fun({Verb, Group, N}, GroupsAcc) ->
            Pid = lists:nth(N, Pids),
            ok = peer:call(P1, pg, Verb, [s, Group, Pid]),
            timer:sleep(150),
            ordsets:add_element(Group, GroupsAcc)
        end,
        ordsets:new(),
        Ops
    ).

render_membership(P2, Fun, Groups) ->
    Parts =
        [begin
             Members = peer:call(P2, pg, Fun, [s, G]),
             Hexes = [bin2hex(term_to_binary(M)) || M <- Members],
             atom_to_list(G) ++ "=" ++ string:join(Hexes, "|")
         end || G <- Groups],
    string:join(Parts, ";").

%% The recorder module: a faithful-enough pg peer that records and replies.
load_recorder(P2) ->
    Src =
        "-module(recorder).\n"
        "-export([start/1, dump/1, loop/2]).\n"
        "start(Name) -> spawn(fun() -> register(Name, self()), loop(Name, []) end).\n"
        "dump(P) -> P ! {dump, self()}, receive {msgs, M} -> lists:reverse(M) "
        "after 5000 -> timeout end.\n"
        "loop(Name, Acc) ->\n"
        "  receive\n"
        "    {dump, From} -> From ! {msgs, Acc}, loop(Name, Acc);\n"
        "    {'$gen_cast', {local_data, _, _, _} = I} -> loop(Name, [I | Acc]);\n"
        "    {discover, Peer, _V} = M ->\n"
        "      erlang:send(Peer, {local_data, self(), 1, #{}}, [noconnect]),\n"
        "      erlang:send(Peer, {discover, self(), 1}, [noconnect]),\n"
        "      loop(Name, [M | Acc]);\n"
        "    M -> loop(Name, [M | Acc])\n"
        "  end.\n",
    {ok, Mod, Bin} = compile:forms(scan_forms(Src), [binary]),
    {module, Mod} = peer:call(P2, code, load_binary, [Mod, "recorder.beam", Bin]),
    ok.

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
