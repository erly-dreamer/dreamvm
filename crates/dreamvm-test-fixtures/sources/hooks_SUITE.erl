-module(hooks_SUITE).
-export([all/0, groups/0, suite/0]).
-export([init_per_suite/1, end_per_suite/1]).
-export([init_per_group/2, end_per_group/2]).
-export([tc_one/1, tc_two/1, tc_fail/1]).
suite() -> [{ct_hooks, [ct_hooks_cth]}].
all() -> [tc_one, {group, g1}, tc_fail].
groups() -> [{g1, [], [tc_two]}].
init_per_suite(C) -> C.
end_per_suite(_) -> ok.
init_per_group(_G, C) -> C.
end_per_group(_G, _C) -> ok.
tc_one(_) -> ok.
tc_two(_) -> ok.
tc_fail(_) -> erlang:error(boom).
