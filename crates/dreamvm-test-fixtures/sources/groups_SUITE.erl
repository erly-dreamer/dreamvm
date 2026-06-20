-module(groups_SUITE).
-export([all/0, groups/0, suite/0]).
-export([init_per_group/2, end_per_group/2]).
-export([init_per_testcase/2, end_per_testcase/2]).
-export([a/1, b/1, c/1, d/1, e/1, sv/1, consume/1]).

suite() -> [{timetrap, {seconds, 30}}].

all() -> [a, {group, outer}, sv, consume].

groups() ->
    [ {outer, [], [b, {group, inner}, c]},
      {inner, [parallel], [d, e]} ].

init_per_group(G, Cfg) -> [{grp, G} | Cfg].
end_per_group(_G, _Cfg) -> ok.
init_per_testcase(_TC, Cfg) -> Cfg.
end_per_testcase(_TC, _Cfg) -> ok.

a(_) -> ok.
b(Cfg) -> outer = proplists:get_value(grp, Cfg), ok.
c(Cfg) -> outer = proplists:get_value(grp, Cfg), ok.
d(Cfg) -> inner = proplists:get_value(grp, Cfg), ok.
e(Cfg) -> inner = proplists:get_value(grp, Cfg), ok.

%% save_config: sv saves a value; consume reads the saved_config from the
%% previous test case.
sv(_Cfg) -> {save_config, [{passed_token, 12345}]}.
consume(Cfg) ->
    {sv, Saved} = proplists:get_value(saved_config, Cfg),
    12345 = proplists:get_value(passed_token, Saved),
    ok.
