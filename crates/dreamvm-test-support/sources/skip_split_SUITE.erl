-module(skip_split_SUITE).
-export([all/0, groups/0, suite/0]).
-export([init_per_group/2, end_per_group/2]).
-export([p1/1, g1c/1, g2c/1]).
suite() -> [{timetrap, {seconds, 30}}].
all() -> [p1, {group, badg}, {group, skipg}].
groups() -> [ {badg, [], [g1c]}, {skipg, [], [g2c]} ].
%% init_per_group failing -> auto_skip every case in badg.
init_per_group(badg, _Cfg) -> erlang:error(group_init_boom);
%% init_per_group returning {skip,_} -> user_skip the group's cases.
init_per_group(skipg, _Cfg) -> {skip, "group skipped on purpose"};
init_per_group(_G, Cfg) -> Cfg.
end_per_group(_G, _Cfg) -> ok.
p1(_) -> ok.
g1c(_) -> ok.
g2c(_) -> ok.
