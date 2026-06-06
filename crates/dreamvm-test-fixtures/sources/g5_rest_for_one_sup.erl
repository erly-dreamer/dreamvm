%% G5 acceptance fixture: rest_for_one supervisor with three g1_counter children.
%%
%% Declaration order: counter_a, counter_b, counter_c.
%% When counter_b crashes, the supervisor terminates counter_c (the successor)
%% then restarts counter_b and counter_c.  counter_a (the predecessor) is
%% left running with its original pid.
%%
%% OTP source citations:
%%   supervisor.erl:restart/4 (rest_for_one arm):
%%     {ChAfter, ChBefore} = split_child(Id, State#state.children),
%%     {Return, ChAfter2} = restart_multiple_children(Child, ChAfter, SupName),
%%   split_child/2 divides children at the crashed one's position:
%%     ChAfter  = [crashed_child | successors_in_termination_order]
%%     ChBefore = predecessors_in_reverse_order
%%   restart_multiple_children/3 terminates ChAfter, then re-starts them all.
%%
%% SupFlags: intensity=5, period=5.
-module(g5_rest_for_one_sup).
-behaviour(supervisor).

-export([start_link/0]).
-export([init/1]).

start_link() ->
    supervisor:start_link(?MODULE, []).

init([]) ->
    SupFlags = #{strategy => rest_for_one, intensity => 5, period => 5},
    ChildSpecs = [
        #{
            id      => counter_a,
            start   => {g1_counter, start_link, []},
            restart => permanent,
            shutdown => 5000,
            type    => worker
        },
        #{
            id      => counter_b,
            start   => {g1_counter, start_link, []},
            restart => permanent,
            shutdown => 5000,
            type    => worker
        },
        #{
            id      => counter_c,
            start   => {g1_counter, start_link, []},
            restart => permanent,
            shutdown => 5000,
            type    => worker
        }
    ],
    {ok, {SupFlags, ChildSpecs}}.
