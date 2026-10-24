%% Differential probe: `process_info(self(), [dictionary | _])` (the LIST
%% form) must return the LIVE process dictionary, exactly as the single-key
%% form does.
%%
%% The list form is what `proc_lib:my_info_1/3` uses to build a crash report:
%% it calls `process_info(self(), [registered_name, dictionary, ...])` and
%% pattern-matches `{dictionary, Dict}` out of the result. The single-key
%% `process_info(self(), dictionary)` is served by the interp's self-intercept
%% (live pdict), but the list form previously fell through to the layer-6 BIF,
%% whose `dictionary` stub returns `{dictionary, []}` for self (the pdict lives
%% at layer 7). Result: a do-nothing crash report path saw an EMPTY dictionary
%% and, downstream, the messages key likewise; OTP's `my_info_1` chain broke.
%%
%% `list_dict/0` seeds two pdict entries and returns the `dictionary` value
%% pulled from the list form -- which must equal the live dict.
%%
%% OTP 29.0.1 oracle (verified live, `erlc` + `escript`):
%%   list_dict/0     -> true        (list-form dict == single-key dict)
%%   list_has_dict/0 -> [{a,1},{b,2}] (sorted; order-independent compare)
-module(process_info_self_list_dict).
-export([run/0, list_dict/0, list_dict_sorted/0,
         duplicate_receipts/0, refusal_receipts/0]).

%% The same compiled bracket measures duplicate atom keys and duplicate
%% dictionary tuples. OTP caches the ordinary atom item by index but calls
%% process_info_aux for each dictionary tuple occurrence.
duplicate_receipts() ->
    Pid = self(),
    {receipt(Pid, [status, status]),
     receipt(Pid, [{dictionary, a}, {dictionary, a}])}.

receipt(Pid, Keys) ->
    {reductions, Before} = erlang:process_info(Pid, reductions),
    _ = erlang:process_info(Pid, Keys),
    {reductions, After} = erlang:process_info(Pid, reductions),
    After - Before.

%% The target exits before either call, so the number of requested keys must
%% add no item fee. Invalid keys likewise fail validation before item work.
refusal_receipts() ->
    Parent = self(),
    {Worker, Monitor} = spawn_opt(fun() ->
        true = erlang:garbage_collect(),
        Parent ! {self(), refusal_receipts_worker()}
    end, [monitor, {min_heap_size, 32768}]),
    receive
        {Worker, Result} -> Result;
        {'DOWN', Monitor, process, Worker, Reason} -> error({receipt_worker, Reason})
    after 5000 -> error(receipt_worker_timeout)
    end.

%% These brackets isolate item fees from OTP's live-word GC charge. Realize
%% the bounded worker's heap floor before sampling and assert that its minor
%% collection count remains unchanged across every original bracket.
refusal_receipts_worker() ->
    {Pid, Ref} = spawn_monitor(fun() -> ok end),
    receive {'DOWN', Ref, process, Pid, normal} -> ok end,
    {dead_receipt(Pid, [status, reductions]),
     dead_receipt(Pid, []),
     bad_receipt([status, invalid_process_info_key]),
     bad_receipt([invalid_process_info_key])}.

dead_receipt(Pid, Keys) ->
    MinorGcs = minor_gcs(),
    {reductions, Before} = erlang:process_info(self(), reductions),
    undefined = erlang:process_info(Pid, Keys),
    {reductions, After} = erlang:process_info(self(), reductions),
    MinorGcs = minor_gcs(),
    After - Before.

bad_receipt(Keys) ->
    MinorGcs = minor_gcs(),
    {reductions, Before} = erlang:process_info(self(), reductions),
    try erlang:process_info(self(), Keys) of
        _ -> erlang:error(expected_badarg)
    catch
        error:badarg -> ok
    end,
    {reductions, After} = erlang:process_info(self(), reductions),
    MinorGcs = minor_gcs(),
    After - Before.

minor_gcs() ->
    {garbage_collection, Info} = erlang:process_info(self(), garbage_collection),
    {minor_gcs, Count} = lists:keyfind(minor_gcs, 1, Info),
    Count.

list_dict() ->
    put(a, 1),
    put(b, 2),
    {dictionary, Single} = erlang:process_info(self(), dictionary),
    [{dictionary, ListVal}] = erlang:process_info(self(), [dictionary]),
    %% Compare order-independently: pdict order is implementation-defined.
    lists:sort(Single) =:= lists:sort(ListVal)
        andalso lists:sort(ListVal) =:= [{a, 1}, {b, 2}].

%% Return the sorted list-form dictionary so the test can assert the exact
%% contents (not just equality with the single-key form).
list_dict_sorted() ->
    put(a, 1),
    put(b, 2),
    [{dictionary, ListVal}] = erlang:process_info(self(), [dictionary]),
    lists:sort(ListVal).

%% Dictionary lookup keys use exact equality, including nested numeric keys.
run() ->
    put(1, integer_key),
    put(1.0, float_key),
    put({nested, 1}, integer_tuple_key),
    put({nested, 1.0}, float_tuple_key),
    {{dictionary, 1}, Integer} = process_info(self(), {dictionary, 1}),
    {{dictionary, 1.0}, Float} = process_info(self(), {dictionary, 1.0}),
    [{{dictionary, {nested, 1}}, IntegerTuple},
     {{dictionary, {nested, 1.0}}, FloatTuple}] =
        process_info(self(), [{dictionary, {nested, 1}},
                              {dictionary, {nested, 1.0}}]),
    {Integer, Float, IntegerTuple, FloatTuple}.
