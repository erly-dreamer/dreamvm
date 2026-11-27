%% Verifies `SimCluster::load_beam` executes `-on_load` inside the active cluster simulation.
-module(sim_on_load_active).
-on_load(init/0).
-export([probe/0]).

init() ->
    true = dreamvm_sim:is_active(),
    Nodes = dreamvm_sim:node_names(),
    true = is_list(Nodes) andalso lists:member(node(), Nodes),
    ok.

probe() ->
    {loaded_in_sim, node(), dreamvm_sim:is_active()}.
