%% gss_sup: a one_for_one supervisor over a single registered gss_worker, used
%% by the COMPOSED gen_server / sys / proc_lib stress driver to exercise the
%% crash -> crash-report -> supervised-restart flow while a sys:trace is active.
%%
%% The child is `transient` with a generous restart intensity so a single
%% deliberate crash restarts the worker rather than taking the supervisor down
%% (we are testing the restart sequencing, not restart-intensity shutdown).
%% The worker is registered under `gss_w` so the driver can re-resolve the new
%% pid after a restart via whereis/1.
-module(gss_sup).
-behaviour(supervisor).

-export([start_link/0, init/1]).

start_link() ->
    supervisor:start_link(?MODULE, []).

init([]) ->
    SupFlags = #{strategy => one_for_one,
                 intensity => 10,
                 period => 10},
    Child = #{id => gss_w,
              start => {gss_worker_named, start_link, []},
              restart => transient,
              shutdown => 5000,
              type => worker,
              modules => [gss_worker_named]},
    {ok, {SupFlags, [Child]}}.
