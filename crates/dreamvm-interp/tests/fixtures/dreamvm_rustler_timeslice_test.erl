%% Real local-call NIF-stub fixture for the Env/process-pole dispatch path.
%%
%% `local_consume/1` compiles to a local `call` into the function whose entry
%% begins with `nif_start`. DREAM's lowering pass replaces that marker with a
%% `NifStartBifIntercept` carrying the resolver's process-BIF sentinel. The
%% interpreter must decode the sentinel back to the Env slot instead of passing
%% it to the stateless BIF table.
%%
%% Regenerate from the repository root with the mise.toml-pinned OTP 29.0.1:
%%
%%   mise exec -- erlc +deterministic \
%%     -o crates/dreamvm-interp/tests/fixtures \
%%     crates/dreamvm-interp/tests/fixtures/dreamvm_rustler_timeslice_test.erl
-module(dreamvm_rustler_timeslice_test).

-export([
    local_consume/1,
    local_fallible_consume/1,
    rustler_consume_timeslice/1,
    rustler_fallible_consume_timeslice/1
]).
-nifs([
    {rustler_consume_timeslice, 1},
    {rustler_fallible_consume_timeslice, 1}
]).

local_consume(Percent) ->
    {ok, rustler_consume_timeslice(Percent)}.

local_fallible_consume(Percent) ->
    rustler_fallible_consume_timeslice(Percent).

rustler_consume_timeslice(_Percent) ->
    erlang:nif_error(nif_not_loaded).

rustler_fallible_consume_timeslice(_Percent) ->
    erlang:nif_error(nif_not_loaded).
