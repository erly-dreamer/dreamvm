#!/usr/bin/env escript
%%! -noshell +S1
%% Fixed real-BEAM consumer rows for the private binary-match destination peer.
%% Run the same script under OTP and DREAM, passing the committed fixture path:
%%   escript binary_match_destinations.escript MODE FIXTURE_DIR
%%   dreamvm escript binary_match_destinations.escript MODE FIXTURE_DIR
%% Each invocation calls one committed BEAM runner. That runner performs exactly
%% 65,536 leaf calls, checks every result, and returns {call_count, digest}.
%% Keep the rows and count fixed across arms.

-define(CALLS, 65536).

main([Mode, FixtureDir]) ->
    1 = erlang:system_info(schedulers),
    true = code:add_pathz(FixtureDir),
    {Function, Result, ExpectedDigest} = workload(Mode),
    {?CALLS, ExpectedDigest} = apply(binary_match_admission, Function, []),
    io:format("mode=~s calls=~B result=~0p~nwork_digest=~B~n",
              [Mode, ?CALLS, Result, ExpectedDigest]),
    halt(0);
main(_) ->
    io:format(standard_error,
              "usage: binary_match_destinations.escript MODE FIXTURE_DIR~nmodes: arith, bin_match, utf16, ws_header~n",
              []),
    halt(2).

workload("arith") ->
    {run_arith, 7, 458752};
workload("bin_match") ->
    {run_bin_match, 3, 196608};
workload("utf16") ->
    {run_utf16, {65, 5, 5}, 6881280};
workload("ws_header") ->
    {run_ws_header, {0, 0, 0, 0, 1, <<2, 3>>}, 5767168};
workload(Mode) ->
    erlang:error({unknown_mode, Mode}).
