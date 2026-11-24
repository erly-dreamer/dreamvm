%%% Comprehensive CT discovery suite for DREAM vs OTP 29.0.1 differential.
%%%
%%% Covers the full CT surface:
%%%   - all/0, suite/0, groups/0
%%%   - init/end_per_suite, init/end_per_group, init/end_per_testcase
%%%   - a require'd config key (ct:get_config)
%%%   - ct:pal/ct:log output routing
%%%   - ct:comment
%%%   - ct:fail (counted Failed)
%%%   - erlang:error crash (counted Failed)
%%%   - explicit {skip, Reason} return (counted UserSkip)
%%%   - a group with two cases
%%%   - per_testcase timetrap override + the over-budget case
%%%
%%% Oracle (OTP 29.0.1, ct:run_test/1 with auto_compile false):
%%%   {5, 3, {1, 0}} -- 5 ok, 3 failed, 1 user-skip of 9 cases -> exit 1.
%%%
%%% Config file: discovery_SUITE.cfg  ->  {discovery_key, discovery_val}.
-module(discovery_SUITE).

-export([suite/0, all/0, groups/0]).
-export([init_per_suite/1, end_per_suite/1]).
-export([init_per_group/2, end_per_group/2]).
-export([init_per_testcase/2, end_per_testcase/2]).
-export([tc_pass/1, tc_comment/1, tc_ctfail/1, tc_crash/1,
         tc_skip_return/1, tc_config_require/1,
         grp_simple/1, grp_nested/1,
         tc_timetrap_exceeds/1]).

suite() ->
    %% require means ct:get_config(discovery_key) must return the value
    %% from the config file.
    [{require, discovery_key},
     {timetrap, {seconds, 30}}].

all() ->
    [tc_pass,
     tc_comment,
     tc_ctfail,
     tc_crash,
     tc_skip_return,
     tc_config_require,
     {group, grp},
     tc_timetrap_exceeds].

groups() ->
    [{grp, [], [grp_simple, grp_nested]}].

init_per_suite(Config) ->
    ct:pal("discovery_SUITE init_per_suite", []),
    [{suite_key, suite_val} | Config].

end_per_suite(_Config) ->
    ct:pal("discovery_SUITE end_per_suite", []),
    ok.

init_per_group(grp, Config) ->
    ct:pal("discovery_SUITE init_per_group grp", []),
    [{group_key, grp_val} | Config].

end_per_group(grp, _Config) ->
    ct:pal("discovery_SUITE end_per_group grp", []),
    ok.

init_per_testcase(tc_timetrap_exceeds, Config) ->
    %% Short timetrap override for the over-budget case.
    ct:timetrap({seconds, 2}),
    Config;
init_per_testcase(TC, Config) ->
    ct:log("init_per_testcase ~p", [TC]),
    suite_val = proplists:get_value(suite_key, Config),
    [{tc_name, TC} | Config].

end_per_testcase(tc_timetrap_exceeds, _Config) ->
    ok;
end_per_testcase(TC, Config) ->
    ct:log("end_per_testcase ~p", [TC]),
    TC = proplists:get_value(tc_name, Config),
    ok.

%% --- cases ---

tc_pass(_Config) ->
    ct:pal("tc_pass ok", []),
    ok.

tc_comment(_Config) ->
    ct:comment("comment from tc_comment"),
    ok.

tc_ctfail(_Config) ->
    ct:fail("deliberate ct:fail").

tc_crash(_Config) ->
    erlang:error({deliberate_crash}).

tc_skip_return(_Config) ->
    {skip, "deliberately skipped"}.

tc_config_require(_Config) ->
    %% The require in suite/0 makes ct:get_config(discovery_key) return
    %% the value from the .cfg file.
    discovery_val = ct:get_config(discovery_key),
    ok.

grp_simple(Config) ->
    grp_val = proplists:get_value(group_key, Config),
    ok.

grp_nested(Config) ->
    grp_val = proplists:get_value(group_key, Config),
    ct:comment("grp_nested ok"),
    ok.

tc_timetrap_exceeds(_Config) ->
    %% Sleep well past the 2 s timetrap set in init_per_testcase.
    %% The timetrap watchdog fires, fails the case -- NOT a hang.
    %% This is the regression guard for B-CT-TSSPIN.
    timer:sleep(60000),
    ok.
