%% G7 supervisor-semantics fixture: supervisor with auto_shutdown =>
%% any_significant and one significant child plus one ordinary child.
%%
%% auto_shutdown (OTP 24+) makes a supervisor terminate itself when a
%% `significant => true` child exits in a way that does NOT trigger a
%% restart:
%%   - never           -> auto_shutdown disabled (default).
%%   - any_significant -> shut down when ANY significant child exits
%%                        without being restarted.
%%   - all_significant -> shut down when the LAST significant child exits
%%                        without being restarted.
%%
%% Here the significant child is `transient`, so a NORMAL exit does not
%% restart it -> under any_significant the whole supervisor shuts down
%% with reason `shutdown`, taking the ordinary child with it.
%%
%% OTP source citation:
%%   lib/stdlib/src/supervisor.erl SupFlags `auto_shutdown`,
%%     child spec `significant`, and the maybe_shutdown/2 check.
-module(g7_auto_shutdown_sup).
-behaviour(supervisor).

-export([start_link/0]).
-export([init/1]).

start_link() ->
    supervisor:start_link(?MODULE, []).

init([]) ->
    SupFlags = #{
        strategy      => one_for_one,
        intensity     => 10,
        period        => 5,
        auto_shutdown => any_significant
    },
    ChildSpecs = [
        #{
            id          => sig,
            start       => {g7_exit_worker, start_link, []},
            restart     => transient,
            significant => true,
            shutdown    => 5000,
            type        => worker
        },
        #{
            id       => ordinary,
            start    => {g7_exit_worker, start_link, []},
            restart  => permanent,
            shutdown => 5000,
            type     => worker
        }
    ],
    {ok, {SupFlags, ChildSpecs}}.
