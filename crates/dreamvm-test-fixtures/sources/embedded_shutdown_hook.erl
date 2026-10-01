-module(embedded_shutdown_hook).
-export([setup/0, run/1, record/0]).

setup() ->
    true = ets:insert(ac_tab,
                      {{env, kernel, shutdown_func}, {?MODULE, run}}),
    ok.

run(shutdown) ->
    ?MODULE:record().

%% The Rust integration test supplies this canonical BIF instrumentation.
record() ->
    erlang:nif_error(not_loaded).
