%% maps_advanced_diff.erl -- differential battery for advanced maps:* funcs.
%%
%% Drives the maps functions that are NOT native DREAM BIFs (they run through
%% the OTP maps.beam user-module body via the erts_internal:map_next/3 iterator
%% protocol) alongside the native ones (intersect_with/3, merge_with/3,
%% update_with/3,4, keys/values/to_list, iterator/2). Each probe returns a
%% term whose shape is pinned against OTP 29.0.5 by the Rust harness in
%% crates/dreamvm-bif-maps/tests/maps_advanced_diff.rs.
%%
%% Map-valued results are normalised with lists:sort(maps:to_list(M)) so the
%% comparison is independent of DREAM's vs OTP's internal iteration order --
%% EXCEPT for groups_from_list, where the per-group element order IS specified
%% (insertion order is preserved) and is asserted directly.
%%
%% OTP source: lib/stdlib/src/maps.erl (groups_from_list/2,3, intersect/2,
%% filter/2, filtermap/2, map/2, fold/3, foreach/2, with/2, without/2) and the
%% erts map BIFs for the native surface.
-module(maps_advanced_diff).
-export([run/0, iterator_contract/0, constructor_nested_hybrid/0]).

-define(M3, #{1 => 10, 2 => 20, 3 => 30}).

run() ->
    Ma = ?M3,
    Mb = #{2 => 200, 3 => 300, 4 => 400},
    [
        {iterator_contract, iterator_contract()},
        {flat_merge_physical_order, flat_merge_physical_order()},
        %% Duplicate keys cross merge runs, including distinct numeric keys.
        {from_list_reverse_duplicates,
         begin
             Descending = lists:reverse(lists:seq(1, 48)),
             Pairs = [{I, {first, I}} || I <- Descending] ++
                 [{1.0, first_float}] ++
                 [{I, {last, I}} || I <- Descending] ++
                 [{1.0, last_float}],
             Constructed = maps:from_list(Pairs),
             maps:size(Constructed) =:= 49 andalso
                 maps:get(1.0, Constructed) =:= last_float andalso
                 lists:all(fun(I) -> maps:get(I, Constructed) =:= {last, I} end,
                           lists:seq(1, 48))
         end},
        %% Representation-order merge must keep Map2 precedence for compound keys.
        {merge_compound_large,
         begin
             Left = maps:from_list([{{key, I}, {left, [I]}} || I <- lists:seq(1, 40)]),
             Right = maps:from_list([{{key, I}, {right, [I]}} || I <- lists:seq(20, 60)]),
             Merged = maps:merge(Left, Right),
             maps:size(Merged) =:= 60 andalso
                 maps:get({key, 1}, Merged) =:= {left, [1]} andalso
                 maps:get({key, 20}, Merged) =:= {right, [20]} andalso
                 maps:get({key, 60}, Merged) =:= {right, [60]}
         end},
        %% Nested Hybrid map keys exercise the shared constructor comparator.
        {constructor_nested_hybrid, constructor_nested_hybrid()},
        %% --- groups_from_list/2: group by key fun ----------------------------
        {g2_even_odd,
         norm(maps:groups_from_list(fun(X) -> X rem 2 end, [1, 2, 3, 4, 5, 6, 7]))},

        %% groups_from_list preserves ELEMENT order within each group (the
        %% specified, load-bearing contract). All elements share one key here,
        %% so the single group's list must be the input order, NOT sorted.
        {g2_order_preserved,
         maps:groups_from_list(fun(_) -> k end, [5, 3, 1, 4, 2])},

        %% --- groups_from_list/3: map each element through a value fun --------
        {g3_squares,
         norm(maps:groups_from_list(fun(X) -> X rem 2 end,
                                    fun(X) -> X * X end,
                                    [1, 2, 3, 4, 5]))},

        %% --- from_keys/2 -----------------------------------------------------
        {from_keys, norm(maps:from_keys([c, a, b, a], 0))},

        %% --- intersect/2: common keys only, Map2 value wins -----------------
        {intersect, norm(maps:intersect(Ma, Mb))},

        %% --- intersect_with/3: combiner(K, V1, V2); V1 from Map1 ------------
        {intersect_with,
         norm(maps:intersect_with(fun(_K, V1, V2) -> {V1, V2} end, Ma, Mb))},

        %% --- merge_with/3: combiner(K, V1, V2); V1 from Map1 ---------------
        {merge_with,
         norm(maps:merge_with(fun(_K, V1, V2) -> {V1, V2} end, Ma, Mb))},

        %% --- update_with/3: present key -> Fun(OldValue) -------------------
        {update_with_3, norm(maps:update_with(2, fun(V) -> V + 1 end, ?M3))},

        %% --- update_with/4: absent key -> insert Init (no Fun call) --------
        {update_with_4_absent,
         norm(maps:update_with(9, fun(V) -> V + 1 end, 99, ?M3))},

        %% --- filter/2 -------------------------------------------------------
        {filter, norm(maps:filter(fun(_K, V) -> V > 15 end, ?M3))},

        %% --- filtermap/2 ----------------------------------------------------
        {filtermap,
         norm(maps:filtermap(
                fun(_K, V) ->
                    case V > 15 of
                        true -> {true, V * 2};
                        false -> false
                    end
                end,
                ?M3))},

        %% --- map/2 ----------------------------------------------------------
        {map, norm(maps:map(fun(_K, V) -> V + 1 end, ?M3))},

        %% --- fold/3: small map folds in ascending key order ----------------
        {fold_keys, maps:fold(fun(K, _V, Acc) -> Acc ++ [K] end, [], ?M3)},

        %% --- foreach/2: returns the atom ok --------------------------------
        {foreach, maps:foreach(fun(_K, _V) -> ok end, ?M3)},

        %% --- with/2 (absent key 9 is ignored) ------------------------------
        {with, norm(maps:with([1, 3, 9], ?M3))},

        %% --- without/2 (absent key 9 is a no-op) ---------------------------
        {without, norm(maps:without([2, 9], ?M3))},

        %% --- take/2: {Value, Map2} ------------------------------------------
        {take, take_norm(maps:take(2, ?M3))},

        %% --- keys/values/to_list mutual consistency (small map) ------------
        {kv_zip_small,
         lists:zip(maps:keys(?M3), maps:values(?M3)) =:= maps:to_list(?M3)},

        %% --- keys/values/to_list mutual consistency (large/hash map) -------
        %% The internal iteration order is unspecified, but keys, values and
        %% to_list MUST agree with each other -- this is the specified contract.
        {kv_zip_large, large_consistency()},

        %% --- iterator(M, ordered) is canonical term order (small + large) --
        {iter_ordered_small, consume(maps:iterator(?M3, ordered)) =:= [1, 2, 3]},
        {iter_ordered_large,
         consume(maps:iterator(large(), ordered)) =:= lists:seq(1, 40)},

        %% --- iterator(M, reversed) is reverse term order -------------------
        {iter_reversed_small, consume(maps:iterator(?M3, reversed)) =:= [3, 2, 1]},

        %% --- get/2 badkey / badmap reason shapes ---------------------------
        {get_badkey, reason(fun() -> maps:get(99, ?M3) end)},
        {get_badmap, reason(fun() -> maps:get(99, notamap) end)},

        %% --- update_with/3 badkey on absent key ----------------------------
        {update_with_3_badkey,
         reason(fun() -> maps:update_with(99, fun(V) -> V end, ?M3) end)},

        %% --- combiner arg-order under ASYMMETRIC map sizes -----------------
        %% OTP iterates the smaller map and reverses the combiner so the caller
        %% always sees Combiner(K, V1, V2) with V1 from Map1, V2 from Map2 --
        %% regardless of which map is larger. DREAM does not size-optimise, but
        %% must observe the SAME arg order. Map1 is the 40-key hash map, Map2 is
        %% a 2-key flatmap; the combiner returns {V1, V2}.
        {merge_with_big_small_k5,
         maps:get(5, maps:merge_with(fun(_K, V1, V2) -> {V1, V2} end,
                                     large(),
                                     #{5 => 500, 10 => 1000}))},
        {intersect_with_big_small_k5,
         maps:get(5, maps:intersect_with(fun(_K, V1, V2) -> {V1, V2} end,
                                         large(),
                                         #{5 => 500, 10 => 1000}))},
        %% Reversed: Map1 small, Map2 big -- V1 must now be the small map's value.
        {intersect_with_small_big_k5,
         maps:get(5, maps:intersect_with(fun(_K, V1, V2) -> {V1, V2} end,
                                         #{5 => 500, 10 => 1000},
                                         large()))},

        %% groups_from_list/3 preserves element order within a group AND maps
        %% each through the value fun (X * 2 here): [5,3,1,4,2] -> [10,6,2,8,4].
        {g3_order_preserved,
         maps:groups_from_list(fun(_) -> k end, fun(X) -> X * 2 end, [5, 3, 1, 4, 2])},

        %% with/2 with no matching keys returns the empty map (size 0).
        {with_none, norm(maps:with([98, 99], #{1 => 10}))}
    ].

%% Normalise a map to a sorted proplist so the comparison is independent of
%% internal iteration order.
norm(M) -> lists:sort(maps:to_list(M)).

%% Normalise a take/2 result {Value, Map} -- sort the map half.
take_norm({V, M}) -> {V, norm(M)}.

%% Build a 40-key map (a hash map: > 32 keys).
large() -> maps:from_list([{I, I * 10} || I <- lists:seq(1, 40)]).

%% keys/values/to_list must all agree on the same (unspecified) order.
large_consistency() ->
    M = large(),
    lists:zip(maps:keys(M), maps:values(M)) =:= maps:to_list(M).

%% Capture the reason term from an error:Reason raised by Fun.
reason(Fun) ->
    try Fun() of
        V -> {no_error, V}
    catch
        error:Reason -> Reason
    end.

%% Walk an iterator via maps:next/1, accumulating keys in visit order.
consume(I) ->
    case maps:next(I) of
        none -> [];
        {K, _V, Next} -> [K | consume(Next)]
    end.

%% Numeric iterator paths belong to their originating VM and map layout.
%% Drive returned paths through the ordinary maps module, and compare only
%% portable associations. List mode must preserve its supplied accumulator.
iterator_contract() ->
    M = large(),
    Expected = norm(M),
    Traversal = lists:sort(consume_associations(maps:iterator(M))),
    WithTail = finish_map_list(erts_internal:map_next(0, M, [sentinel])),
    {Traversal =:= Expected,
     WithTail =:= maps:to_list(M) ++ [sentinel],
     [reason(fun() -> erts_internal:map_next(0, M, invalid_mode) end),
      reason(fun() -> erts_internal:map_next(0, notamap, iterator) end),
      reason(fun() -> erts_internal:map_next(-(1 bsl 80), M, iterator) end),
      reason(fun() -> erts_internal:map_next([missing], M, iterator) end),
      reason(fun() -> erts_internal:map_next([1 | improper], M, iterator) end),
      reason(fun() -> erts_internal:map_next(invalid_path, M, iterator) end)]}.

consume_associations(I) ->
    case maps:next(I) of
        none -> [];
        {K, V, Next} -> [{K, V} | consume_associations(Next)]
    end.

finish_map_list([Path, M | Acc]) when is_integer(Path), is_map(M) ->
    finish_map_list(erts_internal:map_next(Path, M, Acc));
finish_map_list(Acc) -> Acc.

constructor_nested_hybrid() ->
    Base = lists:foldl(fun(I, M) -> maps:put(I, I, M) end,
                       #{}, lists:seq(1, 40)),
    Keys = [#{base => Base, changed => maps:put(17, {I, I}, Base)}
            || I <- lists:reverse(lists:seq(1, 256))],
    Pairs = [{K, first} || K <- Keys] ++
            [{1, integer}, {1.0, float}] ++
            [{K, last} || K <- Keys],
    Built = maps:from_list(Pairs),
    Common = maps:from_keys(Keys ++ [1, 1.0] ++ Keys, common),
    Right = maps:from_list([{K, right} || K <- lists:reverse(Keys)] ++
                           [{1.0, right_float}]),
    Merged = maps:merge(Built, Right),
    maps:size(Built) =:= 258 andalso maps:size(Common) =:= 258 andalso
        maps:size(Merged) =:= 258 andalso
        maps:get(1, Merged) =:= integer andalso
        maps:get(1.0, Merged) =:= right_float andalso
        lists:all(fun(K) -> maps:get(K, Built) =:= last andalso
                           maps:get(K, Common) =:= common andalso
                           maps:get(K, Merged) =:= right end, Keys).

%% OTP uses atom registry order for top-level Flat keys. A literal tuple and
%% a runtime constructor must agree before a raw tuple graft can be valid.
flat_merge_physical_order() ->
    Flags = #{strategy => one_for_one, intensity => 1,
              period => 5, auto_shutdown => never},
    Intensity = erlang:system_info(schedulers_online) + 17,
    Runtime = maps:from_list([{strategy, one_for_all}, {intensity, Intensity},
                              {period, 13}, {auto_shutdown, any_significant}]),
    true = flat_merge_physical_order(Flags, Runtime, Intensity),
    Mixed = #{-1 => before_atoms, strategy => one_for_one, intensity => 1,
              period => 5, auto_shutdown => never, {} => after_atoms},
    MixedRuntime = maps:from_list([{{}, after_runtime}, {period, 13},
                                   {strategy, one_for_all}, {-1, before_runtime},
                                   {auto_shutdown, any_significant}, {intensity, Intensity}]),
    flat_merge_physical_order(Mixed, MixedRuntime, Intensity).

flat_merge_physical_order(Left, Right, Intensity) ->
    LiteralKeys = erts_internal:map_to_tuple_keys(Left),
    RuntimeKeys = erts_internal:map_to_tuple_keys(Right),
    true = LiteralKeys =:= RuntimeKeys,
    Expected = lists:sort(maps:to_list(Right)),
    Result = maps:merge(Left, Right),
    true = erts_debug:same(Result, Right),
    true = erts_debug:same(LiteralKeys, erts_internal:map_to_tuple_keys(Result)),
    true = Result =:= Right,
    Expected = lists:sort(maps:to_list(Result)),
    Expected = maps:to_list(maps:iterator(Result, ordered)),
    one_for_all = maps:get(strategy, Result),
    Intensity = maps:get(intensity, Result),
    13 = maps:get(period, Result),
    any_significant = maps:get(auto_shutdown, Result),
    Updated = maps:put(strategy, rest_for_one, Result),
    rest_for_one = maps:get(strategy, Updated),
    one_for_all = maps:get(strategy, Result),
    false = maps:is_key(period, maps:remove(period, Updated)),
    true.
