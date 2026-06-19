%%% Timetrap exercise: one case that completes within the trap, one that
%%% exceeds it. The over-budget case must be killed by the timetrap watchdog
%%% and counted as Failed (NOT hang). This is the B-CT-TSSPIN regression
%%% guard: the parked timetrap must wake and fail the case, not busy-spin.
-module(timetrap_SUITE).

-export([suite/0, all/0]).
-export([tc_within/1, tc_exceeds/1]).

suite() ->
    %% Short trap so the over-budget case fails fast.
    [{timetrap, {seconds, 2}}].

all() ->
    [tc_within, tc_exceeds].

tc_within(_Config) ->
    timer:sleep(100),
    ok.

tc_exceeds(_Config) ->
    %% Sleep well past the 2s timetrap -> the watchdog must fire and the
    %% case is counted Failed with a timetrap_timeout reason.
    timer:sleep(60000),
    ok.
