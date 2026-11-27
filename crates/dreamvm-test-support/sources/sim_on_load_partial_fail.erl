%% Succeeds `-on_load` on `a@sim` and refuses on other nodes (`b@sim`) to verify
%% `SimCluster::load_beam` rolls back staged publication across all nodes.
-module(sim_on_load_partial_fail).
-on_load(init/0).
-export([answer/0]).

init() ->
    case node() of
        'a@sim' -> ok;
        _ -> {error, refused_on_peer}
    end.

answer() ->
    42.
