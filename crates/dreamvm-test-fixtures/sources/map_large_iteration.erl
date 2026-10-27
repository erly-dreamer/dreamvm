%% map_large_iteration.erl -- large-map iterator differential fixture.
%%
%% Undefined-order traversal is deliberately checked as a set: OTP does not
%% promise key order for hashmaps. Ordered traversal is checked exactly.
%% The direct erts_internal call also pins the observable list-mode
%% continuation shape used by maps:to_list/1.
-module(map_large_iteration).
-export([run/0, compound_hash_iteration/0, iterator_nested_hybrid/0,
         iterator_binary_pair/0, iterator_routed_hybrid/0,
         iterator_receipts/0, enumeration_receipts/0, ordinary_receipts/0,
         ordered_prefix_validation/0, iterator_ordered_point/0,
         flat_merge_gc/0, flat_merge_ingress/0]).

run() ->
    %% Larger than DREAM's one-turn snapshot bound so the same fixture also
    %% exercises scheduler continuation/resume.
    Keys = lists:seq(0, 1199),
    Pairs = [{I, I * 10} || I <- Keys],
    M = maps:from_list(Pairs),

    %% Undefined-order maps:to_list/1 must return every association exactly
    %% once, without assuming ERTS' private HAMT order.
    Pairs = lists:sort(maps:to_list(M)),

    %% The iterator protocol must cover the same set through every bounded
    %% {K,V,Next} batch.
    Pairs = lists:sort(walk(maps:iterator(M), [])),

    %% Ordered iterators retain their user-visible order across continuations.
    Pairs = maps:to_list(maps:iterator(M, ordered)),

    %% A >32-entry hashmap begins list mode with the OTP continuation shape
    %% [Path, Map | Acc]. Draining that shape must still recover every pair.
    [Path, M | Acc] = erts_internal:map_next(0, M, []),
    true = is_integer(Path),
    Pairs = lists:sort(drain_list_mode(Path, M, Acc)),

    %% Iterators retain the immutable map they were created from. Updating a
    %% sibling map cannot alter the old iterator's values or cache.
    OldIter = maps:iterator(M),
    M2 = maps:put(50, changed, M),
    500 = maps:get(50, M),
    changed = maps:get(50, M2),
    Pairs = lists:sort(walk(OldIter, [])),
    ok.

walk(Iter, Acc) ->
    case maps:next(Iter) of
        none ->
            Acc;
        {Key, Value, Next} ->
            walk(Next, [{Key, Value} | Acc])
    end.

drain_list_mode(Path, Map, Acc) ->
    case erts_internal:map_next(Path, Map, Acc) of
        [NextPath, Map | NextAcc] when is_integer(NextPath) ->
            drain_list_mode(NextPath, Map, NextAcc);
        Result ->
            Result
    end.

%% The selected large unordered maps:next/1 producer collects every key hash
%% before emitting its first association. Forty nested-compound keys force
%% the exact-hash producer to visit descendants during collection, rather
%% than taking the immediate-key path.
compound_hash_iteration() ->
    Pairs = [{{compound_key, I, [I, {nested, I}]}, {value, I}}
             || I <- lists:seq(1, 40)],
    Map = maps:from_list(Pairs),
    Rows = walk(maps:iterator(Map), []),
    Indexed = [{I, Key, Value}
               || {Key = {compound_key, I, [I, {nested, I}]},
                   Value = {value, I}} <- Rows],
    lists:keysort(1, Indexed).

%% Nested Hybrid keys exercise retained-root hashing and exact ordered lookup.
%% This checks complete outputs, not a particular private hash collision.
iterator_nested_hybrid() ->
    Pairs = [{{I, maps:from_list([{J, {nested, I, J}} || J <- lists:seq(1, 40)])},
              {value, I}} || I <- lists:seq(1, 96)],
    Expected = lists:sort(Pairs),
    Map = maps:from_list(Pairs),
    Expected = lists:sort(walk(maps:iterator(Map), [])),
    Expected = maps:to_list(maps:iterator(Map, ordered)),
    Expected = lists:sort(maps:to_list(Map)),
    [Path, Map | Acc] = erts_internal:map_next(0, Map, []),
    Expected = lists:sort(drain_list_mode(Path, Map, Acc)),
    Keys = [K || {K, _} <- Expected],
    Keys = lists:sort(maps:keys(Map)),
    Values = [V || {_, V} <- Expected],
    Values = lists:sort(maps:values(Map)),
    Old = maps:iterator(Map),
    [{First, Original} | _] = Expected,
    Updated = maps:put(First, changed, Map),
    Original = maps:get(First, Map),
    changed = maps:get(First, Updated),
    Expected = lists:sort(walk(Old, [])),
    true.

%% Independent but exactly equal compound keys keep the selected map query
%% alive across a bounded semantic slice and a requested major collection.
iterator_ordered_point() ->
    Stored = [{ordered_point_key(I), {value, I}} || I <- lists:seq(1, 4)],
    Map = maps:from_list(Stored),
    Wanted = [ordered_point_key(I) || I <- lists:seq(1, 4)],
    Expected = [{K, {value, I}} || {K, I} <- lists:zip(Wanted, lists:seq(1, 4))],
    ExpectedReversed = lists:reverse(Expected),
    ExpectedReversed =
        receipt_drain_iterator(erts_internal:map_next(Wanted, Map, iterator), []),
    true.

%% The independently allocated compound keys keep merge comparison live
%% across a scheduler collection while preserving the original right map.
flat_merge_gc() ->
    Key1 = lists:seq(1, 1000),
    Key2 = lists:reverse(lists:reverse(Key1)),
    Left = maps:from_list([{Key1, old}]),
    Right = maps:from_list([{Key2, right}, {other, extra}]),
    Result = maps:merge(Left, Right),
    true = erts_debug:same(Result, Right),
    right = maps:get(Key1, Result),
    extra = maps:get(other, Result),
    true.

%% Real arrivals are installed while the merge continuation is suspended.
flat_merge_ingress() ->
    true = flat_merge_gc(),
    receive
        {'$socket', add, {'$socket', Ref}} when is_reference(Ref) -> ok
    end,
    receive
        Values when is_list(Values) ->
            40000 = length(Values),
            0 = hd(Values),
            39999 = lists:last(Values)
    end,
    true.

ordered_point_key(I) ->
    {I, maps:from_list([{J, {nested, I, J}} || J <- lists:seq(1, 128)])}.

%% These distinct binaries share the full canonical retained-root hash.
iterator_binary_pair() ->
    A = <<0:256>>,
    B = <<1:64/little, 0:64/little, 16#a382696e96ea7ebf:64/little,
          16#613e85a9e8da4a3d:64/little>>,
    Pairs = [{A, first_binary}, {B, second_binary} |
             [{I, {value, I}} || I <- lists:seq(1, 38)]],
    Expected = lists:sort(Pairs),
    Map = maps:from_list(Pairs),
    Expected = lists:sort(walk(maps:iterator(Map), [])),
    Expected = maps:to_list(maps:iterator(Map, ordered)),
    Expected = lists:sort(maps:to_list(Map)),
    Keys0 = maps:keys(Map),
    Values0 = maps:values(Map),
    Expected = lists:sort(lists:zip(Keys0, Values0)),
    first_binary = maps:get(A, Map),
    second_binary = maps:get(B, Map),
    true.

%% Integer construction and point updates exercise the actual stored union.
%% Related traversals must agree on full order within each VM, independently
%% of the VM's private hash bits. The scheduler test also checks that this
%% path selects stored runs without calling the retained-key hash reader.
iterator_routed_hybrid() ->
    Base = maps:from_list([{I, {value, I}} || I <- lists:seq(1, 96)]),
    Map = maps:put(97, {value, 97}, maps:remove(1, Base)),
    Expected = [{I, {value, I}} || I <- lists:seq(2, 97)],
    Rows = maps:to_list(Map),
    Expected = lists:sort(Rows),
    Rows = maps:to_list(maps:iterator(Map)),
    Rows = lists:zip(maps:keys(Map), maps:values(Map)),
    [Path, Map | Acc] = erts_internal:map_next(0, Map, []),
    Rows = drain_list_mode(Path, Map, Acc),
    Expected = maps:to_list(maps:iterator(Map, ordered)),
    Updated = maps:put(2, changed, Map),
    {value, 2} = maps:get(2, Map),
    changed = maps:get(2, Updated),
    true.

%% Diagnostic receipts for the actual primitive, not a derived per-pair bill.
%% OTP authority: OTP-29.0.5, erts/emulator/beam/erl_map.c,
%% erts_internal_map_next_3. Keep the raw receipts and continuation terms.
iterator_receipts() ->
    receipt_worker(fun() ->
                           [iterator_receipt(N, Mode)
                            || N <- [0, 32, 33, 96, 256],
                               Mode <- [unordered, list, ordered]]
                   end).

enumeration_receipts() ->
    receipt_worker(fun() ->
                           [enumeration_receipt(N, Mode)
                            || N <- [0, 14, 15, 31, 32, 33, 43, 44, 45,
                                     58, 59, 60, 60001],
                               Mode <- [keys, values]]
                   end).

ordinary_receipts() ->
    receipt_worker(fun() ->
                           [ordinary_receipt(Mode, Input)
                            || Mode <- [tail, non_tail], Input <- [valid, invalid]]
                   end).

receipt_worker(F) ->
    Parent = self(),
    {Pid, Ref} = spawn_opt(fun() -> Parent ! {self(), F()} end,
                          [monitor, {min_heap_size, 20000000},
                           {min_bin_vheap_size, 400000000}]),
    receive
        {Pid, Results} -> Results;
        {'DOWN', Ref, process, Pid, Reason} ->
            erlang:error({receipt_worker_failed, Reason})
    after 30000 ->
            exit(Pid, kill),
            erlang:error(receipt_worker_timeout)
    end.

iterator_receipt(N, Mode) ->
    Pairs = [{I, {value, I}} || I <- lists:seq(1, N)],
    Map = maps:from_list(Pairs),
    {Path, Type} = case Mode of
                       ordered -> {[K || {K, _} <- Pairs], iterator};
                       unordered -> {0, iterator};
                       list -> {0, []}
                   end,
    {garbage_collection, GcBefore} = process_info(self(), garbage_collection),
    MinorGcs = lists:keyfind(minor_gcs, 1, GcBefore),
    erlang:yield(),
    {Control, ok} = iterator_measure(fun() -> ok end),
    erlang:yield(),
    {Entry, Raw} = iterator_measure(
                     fun() -> erts_internal:map_next(Path, Map, Type) end),
    erlang:yield(),
    {Drain, Rows} = iterator_measure(
                      fun() ->
                              case Mode of
                                  list -> drain_list_mode(0, Map, []);
                                  _ -> receipt_drain_iterator(
                                         erts_internal:map_next(Path, Map, Type), [])
                              end
                      end),
    %% Validation is outside both measured calls. The returned records keep
    %% the original order, values, invoice and path without subtraction.
    {garbage_collection, GcAfter} = process_info(self(), garbage_collection),
    MinorGcs = lists:keyfind(minor_gcs, 1, GcAfter),
    Pairs = lists:sort(Rows),
    %% Tuple-chain draining returns its reverse accumulator directly. Keep
    %% lists:reverse outside the map traversal invoice: OTP's on-heap reverse
    %% and DREAM's current reverse use different independent work rates.
    case Mode of ordered -> Pairs = lists:reverse(Rows); _ -> ok end,
    Batch = case Mode of
                list -> receipt_list_batch(Raw, Map);
                _ -> receipt_iterator_batch(Raw, [])
            end,
    {BatchRows, Tail} = Batch,
    case {Mode, Tail} of
        {ordered, none} -> ok;
        {ordered, [Remaining | Map]} ->
            Remaining = lists:nthtail(length(BatchRows), Path);
        {unordered, none} -> ok;
        {unordered, [NextPath | Map]} when is_integer(NextPath) -> ok;
        {list, complete} -> ok;
        {list, {path, NextPath, Map}} when is_integer(NextPath) -> ok
    end,
    lists:foreach(fun({K, V}) -> V = maps:get(K, Map) end, BatchRows),
    BatchCount = length(BatchRows),
    BatchCount = length(lists:usort(BatchRows)),
    {N, Mode, Control, Entry, Raw, Batch, Drain, Rows, GcBefore, GcAfter}.

iterator_measure(F) ->
    {reductions, Before} = process_info(self(), reductions),
    Result = F(),
    {reductions, After} = process_info(self(), reductions),
    {After - Before, Result}.

receipt_iterator_batch({K, V, Next}, Acc) ->
    receipt_iterator_batch(Next, [{K, V} | Acc]);
receipt_iterator_batch(Tail, Acc) ->
    {lists:reverse(Acc), Tail}.

receipt_list_batch([Path, Map | Acc], Map) when is_integer(Path) ->
    {Acc, {path, Path, Map}};
receipt_list_batch(Rows, _) ->
    {Rows, complete}.

receipt_drain_iterator({K, V, Next}, Acc) ->
    receipt_drain_iterator(Next, [{K, V} | Acc]);
receipt_drain_iterator([Path | Map], Acc) when is_map(Map) ->
    receipt_drain_iterator(erts_internal:map_next(Path, Map, iterator), Acc);
receipt_drain_iterator(none, Acc) ->
    Acc.

%% Large-map enumeration follows OTP-29.0.5's generated YCF driver, not the
%% map_next batch invoice. Values deliberately differ from keys.
enumeration_receipt(N, Mode) ->
    Keys = lists:seq(1, N),
    Values = [{value, I} || I <- Keys],
    Map = maps:from_list(lists:zip(Keys, Values)),
    {F, Expected} = case Mode of
                        keys -> {fun() -> maps:keys(Map) end, Keys};
                        values -> {fun() -> maps:values(Map) end, Values}
                    end,
    {garbage_collection, GcBefore} = process_info(self(), garbage_collection),
    MinorGcs = lists:keyfind(minor_gcs, 1, GcBefore),
    erlang:yield(),
    {Control, ok} = iterator_measure(fun() -> ok end),
    erlang:yield(),
    {Debit, Result} = iterator_measure(F),
    {garbage_collection, GcAfter} = process_info(self(), garbage_collection),
    MinorGcs = lists:keyfind(minor_gcs, 1, GcAfter),
    Expected = lists:sort(Result),
    {N, Mode, Control, Debit, Result, GcBefore, GcAfter}.

%% atom_to_list is a canonical immediate stateless light BIF, not a guard
%% tuple-size specialization. Generated call-site metadata is checked by the
%% Rust regression before these rows qualify tail completion.
ordinary_receipt(Mode, Input) ->
    Arg = case Input of valid -> iterator_atom; invalid -> 42 end,
    F = case Mode of
            tail -> fun() -> ordinary_tail(Arg) end;
            non_tail -> fun() -> ordinary_non_tail(Arg) end
        end,
    {garbage_collection, GcBefore} = process_info(self(), garbage_collection),
    MinorGcs = lists:keyfind(minor_gcs, 1, GcBefore),
    erlang:yield(),
    {Control, ok} = iterator_measure(fun() -> ok end),
    erlang:yield(),
    {Debit, Result} = iterator_measure(
                        fun() ->
                                try F() of
                                    Value -> {ok, Value}
                                catch Class:Reason -> {Class, Reason}
                                end
                        end),
    {garbage_collection, GcAfter} = process_info(self(), garbage_collection),
    MinorGcs = lists:keyfind(minor_gcs, 1, GcAfter),
    case {Mode, Input, Result} of
        {tail, valid, {ok, "iterator_atom"}} -> ok;
        {non_tail, valid, {ok, {non_tail, "iterator_atom"}}} -> ok;
        {_, invalid, {error, badarg}} -> ok
    end,
    {Mode, Input, Control, Debit, Result, GcBefore, GcAfter}.

ordinary_tail(Arg) -> erlang:atom_to_list(Arg).
ordinary_non_tail(Arg) -> {non_tail, erlang:atom_to_list(Arg)}.

ordered_prefix_validation() ->
    receipt_worker(fun() ->
                           Map = maps:from_list([{I, {value, I}}
                                                 || I <- lists:seq(1, 256)]),
                           lists:foreach(
                             fun(Keys) ->
                                     erlang:yield(),
                                     Raw = erts_internal:map_next(Keys, Map, iterator),
                                     {Batch, [Remaining | Map]} = receipt_iterator_batch(Raw, []),
                                     true = length(Batch) > 0,
                                     true = length(Batch) < 256,
                                     Remaining = lists:nthtail(length(Batch), Keys),
                                     try receipt_drain_iterator([Remaining | Map], []) of
                                         _ -> erlang:error(future_key_was_accepted)
                                     catch error:badarg -> ok
                                     end
                             end,
                             [lists:seq(1, 256) ++ [missing_key],
                              lists:seq(1, 256) ++ improper_tail]),
                           %% Force atom registration order opposite to name
                           %% order, and keep integer/float keys distinct.
                           Z = list_to_atom("zz_map_next_lookup_atom"),
                           A = list_to_atom("aa_map_next_lookup_atom"),
                           Mixed = maps:from_list([{Z, z_atom}, {A, a_atom},
                                                   {1, integer_value},
                                                   {1.0, float_value}, {2, two}]),
                           WantedKeys = [Z, 2, A, 1.0, 1, Z, A, 1.0, 2],
                           lists:foreach(
                             fun(TargetMap) ->
                                     lists:foreach(
                                       fun(Keys) ->
                                               Expected = [{K, maps:get(K, TargetMap)}
                                                           || K <- Keys],
                                               erlang:yield(),
                                               {Expected, none} = receipt_iterator_batch(
                                                 erts_internal:map_next(Keys, TargetMap, iterator), [])
                                       end, [WantedKeys, lists:reverse(WantedKeys)]),
                                     try erts_internal:map_next([missing_key], TargetMap, iterator) of
                                         _ -> erlang:error(missing_key_was_accepted)
                                     catch error:badarg -> ok
                                     end
                             end, [Mixed, maps:merge(Map, Mixed)]),
                           %% A custom key can be equal to the stored head
                           %% while retaining a distinct live BEAM identity.
                           %% OTP's map_next returns the requested key.
                           Stored = {identity_key, lists:seq(1, 5)},
                           Requested = {identity_key, lists:seq(1, 5)},
                           true = Stored =:= Requested,
                           false = erts_debug:same(Stored, Requested),
                           IdentityFlat = #{Stored => chosen_value},
                           lists:foreach(
                             fun(TargetMap) ->
                                     {[{Selected, chosen_value}], none} =
                                         receipt_iterator_batch(
                                           erts_internal:map_next(
                                             [Requested], TargetMap, iterator), []),
                                     true = erts_debug:same(Requested, Selected)
                             end, [IdentityFlat, maps:merge(Map, IdentityFlat)]),
                           true
                   end).
