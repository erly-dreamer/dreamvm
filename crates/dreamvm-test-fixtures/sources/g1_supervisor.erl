%% G1 acceptance fixture: OTP supervisor for g1_crasher.
%%
%% Declares a one_for_one supervisor with g1_crasher as the sole child.
%% Used to verify:
%%   - Criteria 2: supervisor restarts a crashing child per declared strategy.
%%
%% OTP source citation:
%%   ~/github/erlang/otp/lib/stdlib/src/supervisor.erl
%%   init/1 must return {ok, {SupFlags, [ChildSpec]}}.
%%   SupFlags: #{strategy => one_for_one, intensity => 1, period => 5}
%%   ChildSpec: #{id => g1_crasher, start => {g1_crasher, start_link, []},
%%                restart => permanent, shutdown => 5000, type => worker}
-module(g1_supervisor).
-behaviour(supervisor).

-export([start_link/0]).
-export([init/1]).

start_link() ->
    supervisor:start_link(?MODULE, []).

init([]) ->
    SupFlags = #{strategy => one_for_one, intensity => 1, period => 5},
    ChildSpecs = [
        #{
            id      => g1_crasher,
            start   => {g1_crasher, start_link, []},
            restart => permanent,
            shutdown => 5000,
            type    => worker
        }
    ],
    {ok, {SupFlags, ChildSpecs}}.
