%% G7 supervisor-semantics fixture: one_for_one supervisor with two
%% brutal_kill children, used to verify brutal_kill bypasses terminate/2.
%%
%% shutdown => brutal_kill makes the supervisor terminate each child with
%% an untrappable exit(Pid, kill) -- the child dies immediately without
%% running terminate/2, so it sends NO report to g7_collector.
%%
%% OTP source citation:
%%   lib/stdlib/src/supervisor.erl shutdown/3 (brutal_kill -> exit(kill))
-module(g7_brutal_sup).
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
            shutdown => brutal_kill,
            type     => worker
        }
    end,
    {ok, {SupFlags, [Child(a), Child(b)]}}.
