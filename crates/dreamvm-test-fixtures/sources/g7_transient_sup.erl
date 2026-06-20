%% G7 supervisor-semantics fixture: one_for_one supervisor with a single
%% TRANSIENT child, used to verify the transient restart matrix exactly.
%%
%% transient: restart ONLY on abnormal termination. A `normal`,
%% `shutdown`, or `{shutdown, _}` exit is NOT abnormal, so the child is
%% left as an `undefined` placeholder (its child spec is retained, so
%% which_children/1 still lists the id with pid `undefined` and
%% count_children/1 reports specs=1, active=0). An abnormal exit (any
%% other reason) restarts the child.
%%
%% intensity=10 is generous: the driver issues several restarts and must
%% not trip max-restart-intensity.
%%
%% OTP source citation:
%%   lib/stdlib/src/supervisor.erl restart/2 (transient classification)
%%   lib/stdlib/src/supervisor.erl which_children/1, count_children/1
-module(g7_transient_sup).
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
            restart  => transient,
            shutdown => 5000,
            type     => worker
        }
    ],
    {ok, {SupFlags, ChildSpecs}}.
