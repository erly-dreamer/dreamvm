%% Purges and batch loads, run by code_purge_otp29.rs on DREAM and on the pinned OTP.
%%
%% `Images` is {V1, V2, Batch1, Batch2, OnLoad}: two versions of `purge_target`,
%% two versions each of `batch_a` and `batch_b`, and `batch_on_load`.
-module(code_purge_probe).
-export([run/8, hard_purge/1, soft_purge/1, fun_calls_across_purges/1, batches/1,
         prepared_code_loads_once/1, fun_calls_wait_for_the_purge/1]).

run(Scenario, V1, V2, A1, B1, A2, B2, OnLoad) ->
    ?MODULE:Scenario({V1, V2, {A1, B1}, {A2, B2}, OnLoad}).

hard_purge(Images) ->
    {Fun, {Pid, Ref}} = old_code_with_holder(Images),
    {true, true} = erts_code_purger:purge(purge_target),
    receive {'DOWN', Ref, process, Pid, killed} -> ok end,
    badfun = call(Fun),
    {false, false} = erts_code_purger:purge(purge_target),
    true.

soft_purge(Images) ->
    {Fun, {Pid, Ref}} = old_code_with_holder(Images),
    false = erts_code_purger:soft_purge(purge_target),
    {ran, 1} = call(Fun),
    Pid ! go,
    receive {'DOWN', Ref, process, Pid, normal} -> ok end,
    true = erts_code_purger:soft_purge(purge_target),
    badfun = call(Fun),
    true.

%% A caller that keeps entering the old fun sees it run through every aborted
%% purge, and from the completed one on only `badfun`.
fun_calls_across_purges(Images) ->
    {Fun, {Pid, Ref}} = old_code_with_holder(Images),
    Self = self(),
    Caller = spawn_link(fun() -> Self ! {self(), call_until_purged(Fun, 0)} end),
    [false = erts_code_purger:soft_purge(purge_target) || _ <- lists_seq(50)],
    Pid ! go,
    receive {'DOWN', Ref, process, Pid, normal} -> ok end,
    ok = purge_softly(),
    receive {Caller, Calls} when Calls > 0 -> ok end,
    badfun = call(Fun),
    true.

purge_softly() ->
    case erts_code_purger:soft_purge(purge_target) of
        true -> ok;
        false -> erlang:yield(), purge_softly()
    end.

call_until_purged(Fun, Calls) ->
    case call(Fun) of
        {ran, 1} -> call_until_purged(Fun, Calls + 1);
        badfun -> Calls
    end.

batches({_, _, {A1, B1}, {A2, B2}, OnLoad}) ->
    [PA1, PB1, PA2, PB2, PA3, PB3, POnLoad] =
        [erts_internal:prepare_loading(M, Bin)
         || {M, Bin} <- [{batch_a, A1}, {batch_b, B1}, {batch_a, A2}, {batch_b, B2},
                         {batch_a, A1}, {batch_b, B1}, {batch_on_load, OnLoad}]],
    {'EXIT', {system_limit, _}} = (catch erlang:finish_loading([PA1, POnLoad])),
    {duplicated, [batch_a, batch_b, batch_a]} =
        erlang:finish_loading([PA1, PB1, PA2, PB2, PA3]),
    false = erlang:module_loaded(batch_a),
    ok = erlang:finish_loading([PA1, PB1]),
    {'EXIT', {badarg, _}} = (catch erlang:finish_loading([PB2, PA1])),
    ok = erlang:finish_loading([PA2]),
    {2, 1} = {batch_a:version(), batch_b:version()},
    %% `batch_a` has old code, so `batch_b` stays as it is too.
    {not_purged, [batch_a]} = erlang:finish_loading([PB2, PA3]),
    {2, 1} = {batch_a:version(), batch_b:version()},
    ok = erlang:finish_loading([PB2]),
    {not_purged, [batch_b, batch_a]} = erlang:finish_loading([PA3, PB3]),
    [{true, false} = erts_code_purger:purge(M) || M <- [batch_a, batch_b]],
    ok = erlang:finish_loading([PA3, PB3]),
    {1, 1} = {batch_a:version(), batch_b:version()},
    {on_load, [batch_on_load]} = erlang:finish_loading([POnLoad]),
    true.

%% Of the processes that finish loading the same prepared code, one loads it, and code
%% whose loader was killed is either loaded or still there to load.
prepared_code_loads_once({_, _, {A1, B1}, _, _}) ->
    Self = self(),
    A = erts_internal:prepare_loading(batch_a, A1),
    Loaders = [spawn(fun() -> Self ! {self(), catch erlang:finish_loading([A])} end)
               || _ <- lists_seq(8)],
    [ok] = [ok || Pid <- Loaders,
                  ok <- [receive
                             {Pid, {'EXIT', {badarg, _}}} -> refused;
                             {Pid, Result} -> Result
                         end]],
    1 = batch_a:version(),
    B = erts_internal:prepare_loading(batch_b, B1),
    {Pid, Ref} = spawn_monitor(fun() -> erlang:finish_loading([B]) end),
    exit(Pid, kill),
    receive {'DOWN', Ref, process, Pid, _} -> ok end,
    _ = (catch erlang:finish_loading([B])),
    1 = batch_b:version(),
    {'EXIT', {badarg, _}} = (catch erlang:finish_loading([B])),
    true.

%% DREAM only: drives the steps as `erts_code_purger`, which no other process can
%% do on OTP.
fun_calls_wait_for_the_purge(Images) ->
    true = register(erts_code_purger, self()),
    {Fun, {Pid, Ref}} = old_code_with_holder(Images),
    true = erts_internal:purge_module(purge_target, prepare),
    {'EXIT', {badarg, _}} = (catch erts_internal:purge_module(purge_target, prepare)),
    {name, _} = erlang:fun_info(Fun, name),
    Caller = start_call(Fun),
    {Started, StartedRef} = spawn_monitor(Fun),
    silent = message(),
    false = erts_internal:purge_module(purge_target, abort),
    receive {Caller, Result} -> {ran, 1} = Result end,
    receive {'DOWN', StartedRef, process, Started, Reason} -> normal = Reason end,
    %% A process still runs the old code, so it stays.
    true = erts_internal:purge_module(purge_target, prepare),
    false = erts_internal:purge_module(purge_target, complete),
    {ran, 1} = call(Fun),
    Pid ! go,
    receive {'DOWN', Ref, process, Pid, normal} -> ok end,
    true = erts_internal:purge_module(purge_target, prepare),
    Last = start_call(Fun),
    silent = message(),
    true = erts_internal:purge_module(purge_target, complete),
    receive {Last, badfun} -> ok end,
    true = unregister(erts_code_purger),
    true.

start_call(Fun) ->
    Self = self(),
    spawn_link(fun() -> Self ! {self(), call(Fun)} end).

message() ->
    receive Message -> Message after 50 -> silent end.

old_code_with_holder(Images) ->
    ok = load(purge_target, element(1, Images)),
    Fun = purge_target:make_fun(),
    {ran, 1} = call(Fun),
    {Pid, _} = Holder = spawn_monitor(purge_target, hold, [self()]),
    receive {holding, Pid} -> ok end,
    ok = load(purge_target, element(2, Images)),
    {Fun, Holder}.

load(Module, Image) ->
    erlang:finish_loading([erts_internal:prepare_loading(Module, Image)]).

call(Fun) ->
    try Fun() catch error:{badfun, Fun} -> badfun end.

lists_seq(0) -> [];
lists_seq(N) -> [N | lists_seq(N - 1)].
