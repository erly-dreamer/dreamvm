%% G7 supervisor-semantics fixture: one_for_one supervisor with a single
%% TEMPORARY child, used to verify temporary never-restart + spec removal.
%%
%% temporary: NEVER restarted, regardless of exit reason (normal,
%% shutdown, or abnormal). Unlike transient/permanent, a terminated
%% temporary child's spec is REMOVED entirely: which_children/1 returns
%% [] and count_children/1 reports specs=0.
%%
%% OTP source citation:
%%   lib/stdlib/src/supervisor.erl restart/2 + del_child semantics for
%%   temporary children (no placeholder, spec deleted on termination).
-module(g7_temporary_sup).
-behaviour(supervisor).

-export([start_link/0]).
-export([init/1]).

start_link() ->
    supervisor:start_link(?MODULE, []).

init([]) ->
    SupFlags = #{strategy => one_for_one, intensity => 10, period => 5},
    ChildSpecs = [
        #{
            id       => w,
            start    => {g7_exit_worker, start_link, []},
            restart  => temporary,
            shutdown => 5000,
            type     => worker
        }
    ],
    {ok, {SupFlags, ChildSpecs}}.
