%% G5 acceptance fixture: one_for_all supervisor with two g1_counter children.
%%
%% When one child crashes, the supervisor restarts ALL children.
%% Used by g5_one_for_all_driver to verify the one_for_all strategy:
%%   - Crash child A  -> both child A and child B get new pids.
%%
%% OTP source citations:
%%   supervisor.erl:restart/4 -- one_for_all arm:
%%     Children1 = del_child(Child#child.id, State#state.children),
%%     {Return, NChildren} = restart_multiple_children(Child, Children1, SupName),
%%   restart_multiple_children/3 terminates all remaining children, then
%%   re-starts them all in declaration order.
%%
%% SupFlags: intensity=5, period=5 (generous; the test does one crash).
%% ChildSpecs: counter_a and counter_b are both permanent workers.
-module(g5_one_for_all_sup).
-behaviour(supervisor).

-export([start_link/0]).
-export([init/1]).

start_link() ->
    supervisor:start_link(?MODULE, []).

init([]) ->
    SupFlags = #{strategy => one_for_all, intensity => 5, period => 5},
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
        }
    ],
    {ok, {SupFlags, ChildSpecs}}.
