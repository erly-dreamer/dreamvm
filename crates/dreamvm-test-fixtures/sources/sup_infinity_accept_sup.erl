%% one_for_one supervisor with a single `:infinity`-shutdown child parked in
%% `gen_tcp:accept`. The `shutdown => infinity` spec is the load-bearing
%% detail: on supervisor shutdown there is NO kill-fallback timeout, so the
%% supervisor waits FOREVER for the child to report terminated. If the VM does
%% not interrupt the child's blocking accept BIF on the `exit(shutdown)`
%% signal, the supervisor (and `application:stop`) hangs.
%%
%% OTP source citation:
%%   lib/stdlib/src/supervisor.erl shutdown/3 -- `infinity` shutdown waits
%%   indefinitely for the child to terminate.
-module(sup_infinity_accept_sup).
-behaviour(supervisor).

-export([start_link/0]).
-export([init/1]).

start_link() ->
    supervisor:start_link(?MODULE, []).

init([]) ->
    SupFlags = #{strategy => one_for_one, intensity => 1, period => 5},
    Child = #{
        id       => acceptor,
        start    => {sup_infinity_accept_child, start_link, []},
        restart  => permanent,
        shutdown => infinity,
        type     => worker
    },
    {ok, {SupFlags, [Child]}}.
