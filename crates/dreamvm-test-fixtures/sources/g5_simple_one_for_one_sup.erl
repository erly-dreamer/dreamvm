%% G5 acceptance fixture: simple_one_for_one supervisor.
%%
%% The supervisor holds one template ChildSpec with start = {g1_counter, start_link, []}.
%% supervisor:start_child/2 spawns each worker by appending args to the template:
%%   start_child(SupPid, []) -> starts g1_counter:start_link/0.
%%
%% The supervisor starts with no children (the template is not auto-started).
%% Each start_child/2 call dynamically adds one worker.
%%
%% OTP source citations:
%%   supervisor.erl:handle_call({start_child, EArgs}, ...) -- simple_one_for_one arm:
%%     #child{mfargs={M,F,Args}} = hd(State#state.children),
%%     NArgs = Args ++ EArgs,
%%     do_start_child_i(M, F, NArgs)
%%   supervisor.erl:restart/4 (simple_one_for_one arm):
%%     dyn_store(Pid, A, State2)  -- restores the dynamic child on crash.
%%
%% SupFlags: intensity=5, period=5.
-module(g5_simple_one_for_one_sup).
-behaviour(supervisor).

-export([start_link/0]).
-export([init/1]).

start_link() ->
    supervisor:start_link(?MODULE, []).

init([]) ->
    SupFlags = #{strategy => simple_one_for_one, intensity => 5, period => 5},
    ChildSpecs = [
        #{
            id      => counter_worker,
            start   => {g1_counter, start_link, []},
            restart => permanent,
            shutdown => 5000,
            type    => worker
        }
    ],
    {ok, {SupFlags, ChildSpecs}}.
