%%% Deep Common Test surface exercise for the DREAM vs C BEAM differential.
%%%
%%% Covers: passing case, crashing failure, ct:fail/1 failure, an explicit
%%% {skip,_} return, ct:comment/1, a test group, ct:pal/ct:log output,
%%% init/end callback ordering (asserted in-band), and ct:get_config.
%%%
%%% The result tuple {Ok, Failed, {UserSkip, AutoSkip}} must be identical on
%%% DREAM and OTP. Keep every case deterministic -- no timing-dependent
%%% behaviour in the counted set (the timetrap case lives in its own suite).
-module(deep_SUITE).

-export([suite/0, all/0, groups/0]).
-export([init_per_suite/1, end_per_suite/1]).
-export([init_per_group/2, end_per_group/2]).
-export([init_per_testcase/2, end_per_testcase/2]).
-export([tc_pass/1, tc_crash/1, tc_ctfail/1, tc_skip_return/1,
         tc_comment/1, tc_config/1,
         grp_a/1, grp_b/1]).

suite() ->
    [{timetrap, {seconds, 30}}].

all() ->
    [tc_pass,
     tc_crash,
     tc_ctfail,
     tc_skip_return,
     tc_comment,
     tc_config,
     {group, grp}].

groups() ->
    [{grp, [], [grp_a, grp_b]}].

init_per_suite(Config) ->
    ct:pal("deep_SUITE init_per_suite", []),
    [{suite_marker, ok} | Config].

end_per_suite(_Config) ->
    ct:pal("deep_SUITE end_per_suite", []),
    ok.

init_per_group(grp, Config) ->
    ct:pal("deep_SUITE init_per_group grp", []),
    [{group_marker, grp} | Config].

end_per_group(grp, _Config) ->
    ok.

init_per_testcase(TC, Config) ->
    ct:log("init_per_testcase ~p", [TC]),
    %% The suite marker from init_per_suite must be visible here -- proves
    %% callback ordering and Config threading.
    ok = proplists:get_value(suite_marker, Config),
    [{tc_marker, TC} | Config].

end_per_testcase(TC, Config) ->
    ct:log("end_per_testcase ~p", [TC]),
    TC = proplists:get_value(tc_marker, Config),
    ok.

%% --- counted cases ---

tc_pass(_Config) ->
    ct:pal("tc_pass running", []),
    ok.

tc_crash(_Config) ->
    %% A genuine crash -> Failed.
    erlang:error({deliberate_crash, tc_crash}).

tc_ctfail(_Config) ->
    %% ct:fail/1 -> Failed with the given reason.
    ct:fail("deliberate ct:fail").

tc_skip_return(_Config) ->
    %% An explicit {skip, Reason} return -> UserSkip.
    {skip, "deliberately skipped"}.

tc_comment(_Config) ->
    ct:comment("a comment from tc_comment"),
    ok.

tc_config(Config) ->
    %% get_config on a required key set via the config file.
    grpval = ct:get_config(deep_key),
    grp = proplists:get_value(group_marker, Config, grp),
    ok.

%% --- group cases ---

grp_a(Config) ->
    grp = proplists:get_value(group_marker, Config),
    ok.

grp_b(_Config) ->
    ct:comment("group case b"),
    ok.
