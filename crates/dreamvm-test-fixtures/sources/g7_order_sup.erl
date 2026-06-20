%% G7 supervisor-semantics fixture: one_for_one supervisor with three
%% graceful-shutdown children (a, b, c) used to observe reverse-order
%% termination.
%%
%% Each child has shutdown => 5000 (a graceful timeout, not brutal_kill),
%% so on supervisor shutdown each child receives exit(Pid, shutdown),
%% traps it, and runs terminate/2 -- reporting its id to g7_collector.
%% supervisor.erl terminates children in REVERSE of start order, so the
%% reports arrive c, b, a.
%%
%% OTP source citation:
%%   lib/stdlib/src/supervisor.erl terminate_children/3
-module(g7_order_sup).
-behaviour(supervisor).

-export([start_link/0]).
-export([init/1]).

start_link() ->
    supervisor:start_link(?MODULE, []).

init([]) ->
    SupFlags = #{strategy => one_for_one, intensity => 10, period => 5},
    Child = fun(Id) ->
        #{
            id       => Id,
            start    => {g7_order_worker, start_link, [Id]},
            restart  => permanent,
            shutdown => 5000,
            type     => worker
        }
    end,
    {ok, {SupFlags, [Child(a), Child(b), Child(c)]}}.
