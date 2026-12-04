%% Regression probe for cooperative outbox GC custody (loaded through the
%% committed fixture by tests/cooperative_outbox_gc_custody.rs).
%%
%% `run/1` sends a 40-cell list to the echo actor, then churns 12000 nursery
%% words in the same turn. A 128-word nursery (set by the test) forces minor
%% collections between the send and the turn's outbox drain, so the collector
%% must keep the pending payload reachable. `echo/0` answers whether the
%% drained payload still equals the original list, so a stale coordinate with
%% garbage cons heads fails the probe even though its length still matches.
-module(coop_outbox_gc_custody).
-export([run/1, echo/0]).

run(Echo) ->
    Msg = fill(40),
    Echo ! Msg,
    Junk = churn(6000),
    6000 = erlang:length(Junk),
    Echo ! {check, self()},
    receive {check, Match} -> Match end.

echo() ->
    receive M -> echo_loop(M) end.

echo_loop(M) ->
    receive
        {check, From} -> From ! {check, M =:= fill(40)}, echo_loop(M)
    end.

fill(0) -> [];
fill(N) -> [N | fill(N - 1)].

churn(0) -> [];
churn(N) -> [N | churn(N - 1)].
