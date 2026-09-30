%% Real local-call NIF-stub fixture for the Env/process-pole dispatch path.
%%
%% `local_consume/1` compiles to a local `call` into the function whose entry
%% begins with `nif_start`. DREAM's lowering pass replaces that marker with a
%% `NifStartBifIntercept` carrying the resolver's process-BIF sentinel. The
%% interpreter must decode the sentinel back to the Env slot instead of passing
%% it to the stateless BIF table.
%%
%% Regenerate from the repository root with the mise.toml-pinned OTP 29.0.5:
%%
%%   mise exec -- erlc +deterministic \
%%     -o crates/dreamvm-interp/tests/fixtures \
%%     crates/dreamvm-interp/tests/fixtures/dreamvm_rustler_timeslice_test.erl
-module(dreamvm_rustler_timeslice_test).

-export([
    runtime_load/0,
    runtime_admission/0,
    runtime_outcomes/0,
    runtime_sends/0,
    runtime_resource/0,
    runtime_cross_home/1,
    runtime_cross_home_receiver/0,
    runtime_cancel/0,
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

%% Ordinary generated callbacks are entered through the same real local stubs.
%% The stock ported-NIF corpus supplies the return and exception precedents.
runtime_load() -> erlang:load_nif("rustler-smoke", ok).

runtime_outcomes() ->
    {ok, {kept, [1, 2], 41}} = normal_case(0),
    {error, {raised, 77}, rustler_consume_timeslice, [1], 1} = normal_case(1),
    {error, badarg, rustler_consume_timeslice, [2], 1} = normal_case(2),
    {error, nif_panicked, rustler_consume_timeslice, [3], 1} = normal_case(3),
    {ok, true} = normal_case(4),
    {ok, {kept, [1, 2], 41}} = dirty_case(0),
    {error, {raised, 77}, rustler_fallible_consume_timeslice, [1], 1} = dirty_case(1),
    {error, badarg, rustler_fallible_consume_timeslice, [2], 1} = dirty_case(2),
    {error, nif_panicked, rustler_fallible_consume_timeslice, [3], 1} = dirty_case(3),
    {ok, false} = dirty_case(4),
    ok.

normal_case(Input) ->
    try rustler_consume_timeslice(Input) of Result -> {ok, Result}
    catch error:Reason:Stack -> native_error(Reason, Stack) end.

dirty_case(Input) ->
    try rustler_fallible_consume_timeslice(Input) of Result -> {ok, Result}
    catch error:Reason:Stack -> native_error(Reason, Stack) end.

native_error(Reason, [{?MODULE, Function, Args, _} | _] = Stack) ->
    {error, Reason, Function, Args, count_frame(Function, Stack)}.

count_frame(_, []) -> 0;
count_frame(Function, [{?MODULE, Function, _, _} | Rest]) -> 1 + count_frame(Function, Rest);
count_frame(Function, [_ | Rest]) -> count_frame(Function, Rest).

runtime_sends() ->
    true = rustler_consume_timeslice(5),
    receive 73 -> ok after 1000 -> error(normal_send_missing) end,
    true = rustler_fallible_consume_timeslice(5),
    receive 73 -> ok after 1000 -> error(dirty_send_missing) end.

runtime_resource() ->
    Ref = rustler_consume_timeslice({new, 41}),
    {rustler_consume_timeslice({read, Ref}),
     rustler_fallible_consume_timeslice({read, Ref}),
     Ref =:= rustler_fallible_consume_timeslice({echo, Ref}),
     byte_size(rustler_fallible_consume_timeslice({binary, Ref}))}.

runtime_cross_home_receiver() -> receive 73 -> ok end.

runtime_cross_home(Target) ->
    true = register(rustler_dirty_cross_home, Target),
    rustler_fallible_consume_timeslice({Target, 73}).

runtime_cancel() ->
    Ref = rustler_consume_timeslice({new, 99}),
    rustler_fallible_consume_timeslice({hold, Ref}).

runtime_admission() -> dirty_case(0).
