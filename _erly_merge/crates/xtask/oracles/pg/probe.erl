#!/usr/bin/env escript
%%! -noshell
%% pg_probe.erl -- Erlang side of the erly-pg differential oracle.
%%
%% Pins the pg BIF decoder surface (which_groups, get_members,
%% get_local_members) against a real OTP runtime.
%%
%% Architecture:
%%   The probe starts one real OTP peer node via the `peer` module.
%%   Before running scenarios it:
%%     1. Starts a named pg scope (`oracle_scope`) on the peer via
%%        pg:start_link/1 from a holder process (so the scope is not
%%        linked to the peer:call trampoline).
%%     2. Spawns two long-lived member pids using real MFAs
%%        (`timer:sleep/1`) so the pids are stable for the duration of
%%        the probe run.
%%     3. Joins member pids into known groups.
%%
%%   For each scenario the probe:
%%     1. Reads one TSV input line.
%%     2. Invokes the declared BIF via rpc:call(PeerNode, ...) so the
%%        raw reply carries the rpc exception-wrapping that the
%%        erly-pg decoders will see.
%%     3. Emits one TSV line:
%%          <description>\t<reply_hex>
%%
%% Input TSV format (one line per scenario):
%%   <description>\t<bif>\t<call_arg>
%%
%%   bif:
%%     which_groups_default  -- pg:which_groups(oracle_scope) -- default scope
%%     which_groups_atom     -- pg:which_groups(oracle_scope) -- atom group key
%%     which_groups_empty    -- pg:which_groups(empty_scope) -- empty group list
%%     which_groups_unknown  -- pg:which_groups(no_such_scope) -- badrpc
%%     get_members_populated -- pg:get_members(oracle_scope, oracle_group_a)
%%     get_members_empty     -- pg:get_members(oracle_scope, oracle_group_empty)
%%     get_members_unknown   -- pg:get_members(no_such_scope, oracle_group_a)
%%     get_local_members_pop -- pg:get_local_members(oracle_scope, oracle_group_a)
%%     get_local_members_empty -- pg:get_local_members(oracle_scope, oracle_group_empty)
%%     join_new              -- pg:join(oracle_scope, mut_group_join, Pid) -- ok
%%     leave_present         -- pg:leave of a just-joined pid -- ok
%%     leave_absent          -- pg:leave of a never-joined pid -- not_joined
%%
%%   The join/leave scenarios spawn a fresh peer-local pid inside the
%%   scenario (so ensure_local passes) and use dedicated mutation groups so
%%   they do not disturb the query scenarios above.
%%
%%   call_arg: not used by any bif; always "-".
%%
%% OTP source: lib/kernel/src/pg.erl
%% See ADR 0008 for the oracle discipline.

-mode(compile).

main(_) ->
    _ = os:cmd("epmd -daemon"),
    timer:sleep(200),
    {ok, _} = net_kernel:start(['pg_oracle_ctrl@127.0.0.1', longnames]),
    erlang:set_cookie(node(), 'pg_oracle_cookie'),
    Common = #{host => "127.0.0.1", longnames => true,
               connection => standard_io,
               args => ["-setcookie", "pg_oracle_cookie",
                        "-kernel", "error_logger", "silent"]},
    {ok, Peer, PeerNode} = peer:start_link(Common#{name => pg_oracle_peer}),

    %% Start the named oracle scope on the peer. Use a holder process so the
    %% scope gen_server is not linked to the peer:call trampoline.
    start_scope(Peer, oracle_scope),

    %% Start a separate empty scope (no groups joined) for empty-list scenarios.
    start_scope(Peer, empty_scope),

    %% Spawn two long-lived member pids via a real MFA so the closures are
    %% not sent across the wire.
    MemberA = peer:call(Peer, erlang, spawn, [timer, sleep, [60000]]),
    MemberB = peer:call(Peer, erlang, spawn, [timer, sleep, [60000]]),

    %% Join both members into oracle_group_a.
    peer:call(Peer, pg, join, [oracle_scope, oracle_group_a, MemberA]),
    peer:call(Peer, pg, join, [oracle_scope, oracle_group_a, MemberB]),

    %% Join MemberA alone into oracle_group_b.
    peer:call(Peer, pg, join, [oracle_scope, oracle_group_b, MemberA]),

    %% Leave oracle_group_empty empty (never joined).

    Lines = read_lines(),
    lists:foreach(
        fun(Line) -> run_scenario(PeerNode, Line) end,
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

%% Start a pg scope from a holder process so it is not linked to the
%% peer:call trampoline.
start_scope(Peer, ScopeName) ->
    Caller = self(),
    Holder = spawn(fun() ->
        Result = peer:call(Peer, pg, start_link, [ScopeName]),
        Caller ! {scope_started, ScopeName, Result},
        receive stop -> ok end
    end),
    receive
        {scope_started, ScopeName, {ok, _Pid}} -> ok;
        {scope_started, ScopeName, {error, {already_started, _}}} -> ok
    after 5000 ->
        error({scope_start_timeout, ScopeName})
    end,
    Holder.

run_scenario(_PeerNode, "") ->
    ok;
run_scenario(PeerNode, Line) ->
    [Desc, Bif, _CallArg] = string:split(Line, "\t", all),
    Reply = invoke_bif(PeerNode, Bif),
    ReplyHex = bin2hex(term_to_binary(Reply)),
    io:format("~s\t~s~n", [Desc, ReplyHex]).

invoke_bif(PeerNode, "which_groups_default") ->
    rpc:call(PeerNode, pg, which_groups, [oracle_scope]);
invoke_bif(PeerNode, "which_groups_atom") ->
    rpc:call(PeerNode, pg, which_groups, [oracle_scope]);
invoke_bif(PeerNode, "which_groups_empty") ->
    rpc:call(PeerNode, pg, which_groups, [empty_scope]);
invoke_bif(PeerNode, "which_groups_unknown") ->
    rpc:call(PeerNode, pg, which_groups, [no_such_scope]);
invoke_bif(PeerNode, "get_members_populated") ->
    rpc:call(PeerNode, pg, get_members, [oracle_scope, oracle_group_a]);
invoke_bif(PeerNode, "get_members_single") ->
    rpc:call(PeerNode, pg, get_members, [oracle_scope, oracle_group_b]);
invoke_bif(PeerNode, "get_members_empty") ->
    rpc:call(PeerNode, pg, get_members, [oracle_scope, oracle_group_empty]);
invoke_bif(PeerNode, "get_members_unknown") ->
    rpc:call(PeerNode, pg, get_members, [no_such_scope, oracle_group_a]);
invoke_bif(PeerNode, "get_local_members_pop") ->
    rpc:call(PeerNode, pg, get_local_members, [oracle_scope, oracle_group_a]);
invoke_bif(PeerNode, "get_local_members_empty") ->
    rpc:call(PeerNode, pg, get_local_members, [oracle_scope, oracle_group_empty]);
invoke_bif(PeerNode, "join_new") ->
    %% Spawn a fresh pid local to the peer node, then join it. Returns `ok`.
    Pid = spawn_peer_local(PeerNode),
    rpc:call(PeerNode, pg, join, [oracle_scope, mut_group_join, Pid]);
invoke_bif(PeerNode, "leave_present") ->
    %% Join a peer-local pid, then leave it. Returns `ok`.
    Pid = spawn_peer_local(PeerNode),
    ok = rpc:call(PeerNode, pg, join, [oracle_scope, mut_group_leave, Pid]),
    rpc:call(PeerNode, pg, leave, [oracle_scope, mut_group_leave, Pid]);
invoke_bif(PeerNode, "leave_absent") ->
    %% A never-joined peer-local pid. Returns `not_joined`.
    Pid = spawn_peer_local(PeerNode),
    rpc:call(PeerNode, pg, leave, [oracle_scope, mut_group_absent, Pid]).

%% Spawn a long-lived pid on the peer node via a real MFA (not a closure, so
%% it crosses the dist boundary). The returned pid is local to PeerNode, so
%% pg's ensure_local accepts it as a join/leave argument.
spawn_peer_local(PeerNode) ->
    rpc:call(PeerNode, erlang, spawn, [timer, sleep, [60000]]).

bin2hex(B) ->
    binary_to_list(<< <<(hex_digit(N))>> || <<N:4>> <= B >>).

hex_digit(N) when N < 10 -> $0 + N;
hex_digit(N) -> $a + N - 10.
