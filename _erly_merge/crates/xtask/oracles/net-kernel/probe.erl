#!/usr/bin/env escript
%%! -noshell
%% net_kernel_probe.erl -- Erlang side of the erly-net-kernel
%%                          differential oracle.
%%
%% Pins the four `net_kernel` query BIF decoders (`nodename/0`,
%% `get_state/0`, `get_net_ticktime/0`, `allowed/0`), the pid-argument
%% query BIF decoder (`dflag_unicode_io/1`), and the two
%% mutation BIF decoders (`set_net_ticktime/1,2`, `allow/1`) against
%% the real OTP runtime.
%%
%% Architecture:
%%   The probe starts two peer nodes:
%%
%%   DistPeer   -- a fully distributed peer started with -name (longnames,
%%                 host 127.0.0.1). BIF calls are made via rpc:call/4.
%%                 The controller node must start with longnames so that
%%                 rpc:call can reach the distributed peer; this constrains
%%                 us to longnames-only distributed scenarios.
%%   NodistPeer -- a non-distributed peer (no -name/-sname). The net_kernel
%%                 gen_server is not running; BIFs return the `ignored`
%%                 sentinel. Calls are made via peer:call/4 (the peer
%%                 module's own channel, not distribution).
%%
%%   For each scenario the probe:
%%     1. Reads one TSV input line:
%%          <description><TAB><bif><TAB><peer><TAB><extra>
%%     2. Optionally sets up peer state (e.g. calls `net_kernel:allow/1`
%%        for the `allowed_restricted` extra).
%%     3. Builds the BIF's argument list from (bif, extra) -- see
%%        build_args/2 -- and invokes it on the declared peer, capturing
%%        the raw reply term (the exact wire shape the erly-net-kernel
%%        decoders will see).
%%     4. Emits one TSV output line: <description><TAB><reply_hex>
%%
%% Input TSV format (one line per scenario):
%%   description -- human-readable label, echoed back in the oracle
%%   bif         -- one of: nodename | get_state | get_net_ticktime | allowed
%%                    | dflag_unicode_io | set_net_ticktime | allow
%%   peer        -- one of: dist_peer | nodist_peer
%%   extra       -- bif-specific, see build_args/2:
%%                    allowed_restricted     (allowed) sets up a restriction first
%%                    "T:TP"                 (set_net_ticktime) seconds:transition_period
%%                    invalid                (allow) triggers the `error` reply
%%                    -                      no extra setup / default args
%%
%% Mutation-scenario ordering note: `net_kernel:allow/1` with a non-empty
%% node list is a one-way mutation (OTP doc: "It is not possible to remove
%% nodes from the list") and `net_kernel:set_net_ticktime/2` scenarios
%% depend on the peer's tick time not having been changed by an earlier
%% scenario. inputs.toml orders the set_net_ticktime block so `T:TP` values
%% only ever increase relative to the DistPeer's current tick time, and the
%% allow-bif block's `ok` scenario uses the empty-list no-op form so it is
%% order-independent.
%%
%% OTP source:
%%   ~/github/erlang/otp/lib/kernel/src/net_kernel.erl
%% See ADR 0008 for the oracle discipline.

-mode(compile).

main(_) ->
    _ = os:cmd("epmd -daemon"),
    timer:sleep(200),
    %% Start as a longnames node so rpc:call to the distributed peer works.
    {ok, _} = net_kernel:start(['nk_oracle_ctrl@127.0.0.1', longnames]),
    erlang:set_cookie(node(), 'nk_oracle_cookie'),
    Common = #{connection => standard_io,
               args => ["-setcookie", "nk_oracle_cookie"]},

    %% Distributed peer: longnames, host 127.0.0.1.
    {ok, DistPeer, DistPeerNode} = peer:start_link(
        Common#{name => nk_dist_peer,
                host => "127.0.0.1",
                longnames => true}
    ),

    %% Non-distributed peer: no -name/-sname, net_kernel not running.
    {ok, NodistPeer, _} = peer:start_link(
        #{connection => standard_io}
    ),

    Lines = read_lines(),
    lists:foreach(
        fun(Line) ->
            run_scenario(DistPeerNode, NodistPeer, Line)
        end,
        Lines
    ),
    peer:stop(DistPeer),
    peer:stop(NodistPeer),
    halt(0).

read_lines() ->
    case io:get_line("") of
        eof -> [];
        {error, _} -> [];
        Line -> [string:trim(Line, trailing, "\n") | read_lines()]
    end.

run_scenario(_DistPeerNode, _NodistPeer, "") ->
    ok;
run_scenario(DistPeerNode, NodistPeer, Line) ->
    [Desc, Bif, Peer, Extra] = string:split(Line, "\t", all),
    Reply = invoke(DistPeerNode, NodistPeer, Bif, Peer, Extra),
    ReplyHex = bin2hex(term_to_binary(Reply)),
    io:format("~s\t~s~n", [Desc, ReplyHex]).

%% ---------------------------------------------------------------------------
%% invoke/5 -- dispatch on (bif, peer, extra)
%% ---------------------------------------------------------------------------

%% dflag_unicode_io/1 takes a pid argument. We pass a peer-local pid
%% (whereis(kernel_sup) on the distributed peer, or whereis(init) on
%% the non-distributed peer, where kernel_sup is not running). The BIF
%% evaluates the local-pid branch in pid_dist_entry and returns `true`
%% unconditionally (erts/emulator/beam/dist.c:6678-6680). The peer-local
%% pid is fetched via a setup round trip; `Extra` is unused.
invoke(DistPeerNode, _NodistPeer, "dflag_unicode_io", "dist_peer", _Extra) ->
    Pid = rpc:call(DistPeerNode, erlang, whereis, [kernel_sup]),
    rpc:call(DistPeerNode, net_kernel, dflag_unicode_io, [Pid]);

invoke(_DistPeerNode, NodistPeer, "dflag_unicode_io", "nodist_peer", _Extra) ->
    Pid = peer:call(NodistPeer, erlang, whereis, [init]),
    peer:call(NodistPeer, net_kernel, dflag_unicode_io, [Pid]);

invoke(DistPeerNode, _NodistPeer, Bif, "dist_peer", Extra) ->
    maybe_setup_allowed(DistPeerNode, Extra),
    Args = build_args(Bif, Extra),
    rpc:call(DistPeerNode, net_kernel, list_to_atom(Bif), Args);

invoke(_DistPeerNode, NodistPeer, Bif, "nodist_peer", Extra) ->
    Args = build_args(Bif, Extra),
    peer:call(NodistPeer, net_kernel, list_to_atom(Bif), Args);

invoke(_, _, _, Unknown, _) ->
    exit({unknown_peer, Unknown}).

%% ---------------------------------------------------------------------------
%% build_args/2 -- per-BIF argument list from (Bif, Extra)
%% ---------------------------------------------------------------------------

%% set_net_ticktime: Extra is "T:TP" (seconds:transition_period). Falls back
%% to a safe baseline (60, 60) when Extra does not parse -- used by the
%% nodist_peer `ignored` scenario, where request/1 short-circuits before the
%% arguments are ever evaluated, so their values do not matter.
build_args("set_net_ticktime", Extra) ->
    case string:split(Extra, ":", all) of
        [T, TP] -> [list_to_integer(T), list_to_integer(TP)];
        _ -> [60, 60]
    end;
%% allow: "invalid" triggers the `error` reply (a non-atom list element);
%% anything else (including "-") uses the empty-list no-op form, which is
%% both the `ok` happy path and the safe default for the nodist_peer
%% `ignored` scenario.
build_args("allow", "invalid") ->
    [[999]];
build_args("allow", _Extra) ->
    [[]];
%% The four zero-arg query BIFs (nodename, get_state, get_net_ticktime,
%% allowed) take no arguments.
build_args(_Bif, _Extra) ->
    [].

%% ---------------------------------------------------------------------------
%% Helpers
%% ---------------------------------------------------------------------------

%% For `allowed_restricted`: call `net_kernel:allow/1` on the distributed
%% peer to add a deterministic fake node name to the allow list before
%% calling `allowed/0`. This produces the `{ok, ['fake@example']}` shape.
%%
%% `net_kernel:allow/1` is additive for the peer's lifetime, so only the
%% `allowed_restricted` scenario should follow an `allowed` Open scenario
%% that depends on the empty list; the inputs.toml orders them correctly
%% (Open before Restricted).
maybe_setup_allowed(DistPeerNode, "allowed_restricted") ->
    rpc:call(DistPeerNode, net_kernel, allow, [['fake@example']]);
maybe_setup_allowed(_DistPeerNode, _Extra) ->
    ok.

bin2hex(B) ->
    binary_to_list(<< <<(hex_digit(N))>> || <<N:4>> <= B >>).

hex_digit(N) when N < 10 -> $0 + N;
hex_digit(N) -> $a + N - 10.
