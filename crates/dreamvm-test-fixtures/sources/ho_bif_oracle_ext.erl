%% Higher-order BIF differential oracle -- EXPANSION fixture (ADR 0008).
%%
%% Companion to ho_bif_oracle.erl. Where the base fixture established a first
%% pass over the common lists/maps HO BIFs, this module COMPREHENSIVELY covers
%% the fun-driven surface and -- crucially -- the behaviours that stress the
%% trap/resume substrate and error semantics, exactly where DREAM's native HO
%% BIFs are most likely to diverge from C BEAM:
%%
%%   * a fun that RAISES (error / throw / exit) -- the exact OTP exception
%%     CLASS + REASON must propagate, and the user fun must be the topmost
%%     stacktrace frame (BEAM-faithful: the BIF does not appear above the fun).
%%   * a fun that returns the WRONG SHAPE -- OTP transforms these into specific
%%     reasons ({bad_filter, V}, {case_clause, V}, function_clause, badkey).
%%   * the EMPTY collection (the n=0 short-circuit).
%%   * a LARGE collection (>= 5000 elements) -- forces preemption / yield
%%     mid-fold, exercising the trap/resume continuation path.
%%   * ORDERING (foldl vs foldr accumulation order; sort/usort stability;
%%     mapfoldl vs mapfoldr; takewhile/dropwhile/splitwith boundaries).
%%
%% DREAM intercepts a subset of these natively (lists: sort/2, usort/2,
%% merge/3, umerge/3, filtermap/2, zipwith/3, zipwith3/4; maps: update_with/3,4,
%% merge_with/3, intersect_with/3, iterator/2); the rest run the OTP lists.beam
%% / maps.beam body through the interpreter. Both classes are covered here --
%% the native intercepts because the Rust impl must match C BEAM, the OTP-body
%% ones because the interpreter's closure + trap/resume handling must too.
%%
%% Error entries return {caught, Class, Reason} so the Rust harness compares the
%% behaviourally-significant pair without depending on OTP-internal line
%% numbers. One entry (lists_map_raise_top_frame/0) additionally returns the top
%% stacktrace frame's function name to prove the user fun -- not the BIF -- sits
%% at the top of the trace, per OTP.
%%
%% All values verified against OTP 29.0.1 (mise-pinned):
%%   erlc +deterministic; erl -noshell -pa . -s <mod> <fn>
%% OTP source: lib/stdlib/src/lists.erl, lib/stdlib/src/maps.erl
%% OTP version: 29.0.1
-module(ho_bif_oracle_ext).
-export([
    %% -- lists OTP-body BIFs: results + ordering --
    lists_foldl_order/0,
    lists_foldr_order/0,
    lists_flatmap_doubles/0,
    lists_mapfoldl_pair/0,
    lists_mapfoldr_pair/0,
    lists_partition_split/0,
    lists_search_found/0,
    lists_search_none/0,
    lists_takewhile_prefix/0,
    lists_dropwhile_suffix/0,
    lists_splitwith_boundary/0,
    %% -- lists OTP-body BIFs: large (preemption / yield) --
    lists_foldl_large/0,
    lists_map_large_sum/0,
    %% -- lists OTP-body BIFs: empty --
    lists_flatmap_empty/0,
    lists_partition_empty/0,
    %% -- lists native intercepts: stress --
    lists_sort_large_head/0,
    lists_usort_stable_keep_first/0,
    lists_filtermap_large_len/0,
    lists_zipwith_empty/0,
    %% -- lists: fun RAISES (class+reason propagation) --
    lists_map_raise/0,
    lists_map_raise_top_frame/0,
    lists_foldl_throw/0,
    lists_foreach_exit/0,
    lists_foldr_raise/0,
    lists_flatmap_raise/0,
    lists_mapfoldl_raise/0,
    lists_partition_raise/0,
    lists_search_raise/0,
    lists_takewhile_raise/0,
    lists_dropwhile_raise/0,
    lists_splitwith_raise/0,
    lists_sort_raise/0,
    lists_zipwith_raise/0,
    %% -- lists: fun returns WRONG SHAPE --
    lists_filter_bad_filter/0,
    lists_all_case_clause/0,
    lists_any_case_clause/0,
    lists_filtermap_case_clause/0,
    lists_zipwith_function_clause/0,
    %% -- maps OTP-body BIFs: results + large + empty --
    maps_map_with_keys/0,
    maps_map_large/0,
    maps_filter_large/0,
    maps_fold_large/0,
    maps_fold_keys/0,
    maps_foreach_ok/0,
    maps_filtermap_keep_double/0,
    %% -- maps native intercepts: update_with arms --
    maps_update_with3_present/0,
    maps_update_with4_present/0,
    maps_update_with4_absent_default/0,
    maps_merge_with_empty/0,
    %% -- maps: fun RAISES / WRONG SHAPE / bad key --
    maps_map_raise/0,
    maps_fold_throw/0,
    maps_foreach_exit/0,
    maps_filter_case_clause/0,
    maps_filtermap_case_clause/0,
    maps_update_with3_raise/0,
    maps_update_with3_badkey/0,
    maps_merge_with_raise/0,
    maps_intersect_with_raise/0
]).

%% ===========================================================================
%% Catch helpers. `caught/1` keeps only the behaviourally-significant Class +
%% Reason; `caught_with_top_frame/1` also surfaces the top stacktrace frame's
%% function name (an atom like '-fun-name-/arity-N-') so a test can prove the
%% user fun is the topmost frame -- the BIF must not appear above it.
%% ===========================================================================

caught(F) ->
    try F() of
        V -> {ok, V}
    catch
        Class:Reason -> {caught, Class, Reason}
    end.

caught_with_top_frame(F) ->
    try F() of
        V -> {ok, V}
    catch
        Class:Reason:Stack ->
            {_M, TopFun, _A, _Loc} = hd(Stack),
            {caught, Class, Reason, TopFun}
    end.

big_list() -> lists:seq(1, 10000).
mid_list() -> lists:seq(1, 5000).
big_map() -> maps:from_list([{X, X} || X <- lists:seq(1, 1000)]).

%% ===========================================================================
%% lists OTP-body BIFs: results + ordering
%% ===========================================================================

%% Accumulation order distinguishes foldl from foldr.
%% lists:foldl(fun(X,A)->[X|A] end, [], [1,2,3]) = [3,2,1]
lists_foldl_order() ->
    lists:foldl(fun(X, A) -> [X | A] end, [], [1, 2, 3]).

%% lists:foldr(fun(X,A)->[X|A] end, [], [1,2,3]) = [1,2,3]
lists_foldr_order() ->
    lists:foldr(fun(X, A) -> [X | A] end, [], [1, 2, 3]).

%% lists:flatmap(fun(X)->[X,X] end, [1,2,3]) = [1,1,2,2,3,3]
lists_flatmap_doubles() ->
    lists:flatmap(fun(X) -> [X, X] end, [1, 2, 3]).

%% lists:mapfoldl(fun(X,A)->{X*2,A+X} end, 0, [1,2,3]) = {[2,4,6],6}
lists_mapfoldl_pair() ->
    lists:mapfoldl(fun(X, A) -> {X * 2, A + X} end, 0, [1, 2, 3]).

%% lists:mapfoldr(fun(X,A)->{X*2,A+X} end, 0, [1,2,3]) = {[2,4,6],6}
lists_mapfoldr_pair() ->
    lists:mapfoldr(fun(X, A) -> {X * 2, A + X} end, 0, [1, 2, 3]).

%% lists:partition(fun(X)->X rem 2==0 end, [1,2,3,4,5]) = {[2,4],[1,3,5]}
lists_partition_split() ->
    lists:partition(fun(X) -> X rem 2 =:= 0 end, [1, 2, 3, 4, 5]).

%% lists:search(fun(X)->X>2 end, [1,2,3,4]) = {value, 3}
lists_search_found() ->
    lists:search(fun(X) -> X > 2 end, [1, 2, 3, 4]).

%% lists:search(fun(X)->X>9 end, [1,2,3]) = false
lists_search_none() ->
    lists:search(fun(X) -> X > 9 end, [1, 2, 3]).

%% lists:takewhile(fun(X)->X<3 end, [1,2,3,4,1]) = [1,2]  (stops at first false)
lists_takewhile_prefix() ->
    lists:takewhile(fun(X) -> X < 3 end, [1, 2, 3, 4, 1]).

%% lists:dropwhile(fun(X)->X<3 end, [1,2,3,4,1]) = [3,4,1]
lists_dropwhile_suffix() ->
    lists:dropwhile(fun(X) -> X < 3 end, [1, 2, 3, 4, 1]).

%% lists:splitwith(fun(X)->X<3 end, [1,2,3,1]) = {[1,2],[3,1]}
lists_splitwith_boundary() ->
    lists:splitwith(fun(X) -> X < 3 end, [1, 2, 3, 1]).

%% ===========================================================================
%% lists OTP-body BIFs: large (force preemption / yield mid-fold)
%% ===========================================================================

%% lists:foldl(fun(X,A)->X+A end, 0, seq(1,10000)) = 50005000
lists_foldl_large() ->
    lists:foldl(fun(X, A) -> X + A end, 0, big_list()).

%% lists:sum(lists:map(fun(X)->X*2 end, seq(1,5000))) = 25005000
lists_map_large_sum() ->
    lists:sum(lists:map(fun(X) -> X * 2 end, mid_list())).

%% ===========================================================================
%% lists OTP-body BIFs: empty
%% ===========================================================================

%% lists:flatmap(fun(X)->[X] end, []) = []
lists_flatmap_empty() ->
    lists:flatmap(fun(X) -> [X] end, []).

%% lists:partition(fun(_)->true end, []) = {[],[]}
lists_partition_empty() ->
    lists:partition(fun(_) -> true end, []).

%% ===========================================================================
%% lists native intercepts: stress (large + stability + empty)
%% ===========================================================================

%% Sort 5000 reversed elements; head must be 1 (full correctness across yields).
lists_sort_large_head() ->
    hd(lists:sort(fun(A, B) -> A =< B end, lists:reverse(mid_list()))).

%% usort with fun keeps the FIRST of equal-key elements.
%% lists:usort(fun(A,B)->element(1,A)=<element(1,B) end, [{1,a},{1,b},{2,c}])
%%   = [{1,a},{2,c}]
lists_usort_stable_keep_first() ->
    lists:usort(
        fun(A, B) -> element(1, A) =< element(1, B) end,
        [{1, a}, {1, b}, {2, c}]
    ).

%% filtermap over 10000 elements; even count = 5000.
lists_filtermap_large_len() ->
    length(lists:filtermap(
        fun(X) when X rem 2 =:= 0 -> {true, X};
           (_) -> false
        end,
        big_list()
    )).

%% lists:zipwith(fun(X,Y)->X+Y end, [], []) = []
lists_zipwith_empty() ->
    lists:zipwith(fun(X, Y) -> X + Y end, [], []).

%% ===========================================================================
%% lists: fun RAISES -- exact CLASS + REASON propagation
%% ===========================================================================

%% error:boom raised inside the map fun propagates as error:boom.
lists_map_raise() ->
    caught(fun() -> lists:map(fun(_) -> error(boom) end, [1, 2, 3]) end).

%% Same raise, but also return the top stacktrace frame's function name. Per
%% OTP the topmost frame is the USER FUN ('-...-fun-N-'), never the BIF.
lists_map_raise_top_frame() ->
    caught_with_top_frame(fun() -> lists:map(fun(_) -> error(boom) end, [1, 2, 3]) end).

%% throw:stop out of foldl propagates as throw:stop.
lists_foldl_throw() ->
    caught(fun() -> lists:foldl(fun(_, _) -> throw(stop) end, 0, [1, 2, 3]) end).

%% exit:bye out of foreach propagates as exit:bye.
lists_foreach_exit() ->
    caught(fun() -> lists:foreach(fun(_) -> exit(bye) end, [1]) end).

lists_foldr_raise() ->
    caught(fun() -> lists:foldr(fun(_, _) -> error(boom) end, 0, [1, 2, 3]) end).

lists_flatmap_raise() ->
    caught(fun() -> lists:flatmap(fun(_) -> error(boom) end, [1]) end).

lists_mapfoldl_raise() ->
    caught(fun() -> lists:mapfoldl(fun(_, _) -> error(boom) end, 0, [1]) end).

lists_partition_raise() ->
    caught(fun() -> lists:partition(fun(_) -> error(boom) end, [1]) end).

lists_search_raise() ->
    caught(fun() -> lists:search(fun(_) -> error(boom) end, [1]) end).

lists_takewhile_raise() ->
    caught(fun() -> lists:takewhile(fun(_) -> error(boom) end, [1]) end).

lists_dropwhile_raise() ->
    caught(fun() -> lists:dropwhile(fun(_) -> error(boom) end, [1]) end).

lists_splitwith_raise() ->
    caught(fun() -> lists:splitwith(fun(_) -> error(boom) end, [1]) end).

%% Native intercept: the comparator raises -> error:boom propagates.
lists_sort_raise() ->
    caught(fun() -> lists:sort(fun(_, _) -> error(boom) end, [3, 1, 2]) end).

%% Native intercept: the combiner raises -> error:boom propagates.
lists_zipwith_raise() ->
    caught(fun() -> lists:zipwith(fun(_, _) -> error(boom) end, [1], [2]) end).

%% ===========================================================================
%% lists: fun returns WRONG SHAPE -- OTP-transformed reasons
%% ===========================================================================

%% filter predicate must return a boolean; non-bool -> error:{bad_filter, V}.
lists_filter_bad_filter() ->
    caught(fun() -> lists:filter(fun(_) -> not_a_bool end, [1, 2, 3]) end).

%% all/2 predicate non-bool -> error:{case_clause, V}.
lists_all_case_clause() ->
    caught(fun() -> lists:all(fun(_) -> maybe_val end, [1]) end).

%% any/2 predicate non-bool -> error:{case_clause, V}.
lists_any_case_clause() ->
    caught(fun() -> lists:any(fun(_) -> maybe_val end, [1]) end).

%% filtermap fun must return true | false | {true, V}; a bare tuple
%% {true} (arity 1) is none of these -> error:{case_clause, {true}}.
lists_filtermap_case_clause() ->
    caught(fun() -> lists:filtermap(fun(_) -> {true} end, [1]) end).

%% Native intercept: zipwith on unequal-length lists -> error:function_clause.
lists_zipwith_function_clause() ->
    caught(fun() -> lists:zipwith(fun(X, Y) -> X + Y end, [1, 2], [1]) end).

%% ===========================================================================
%% maps OTP-body BIFs: results + large + empty
%% ===========================================================================

%% maps:map sees the key too: fun(K,V)->{K,V}.
%% maps:get(2, maps:map(fun(K,V)->{K,V} end, #{1=>10,2=>20})) = {2,20}
maps_map_with_keys() ->
    M = maps:map(fun(K, V) -> {K, V} end, #{1 => 10, 2 => 20}),
    maps:get(2, M).

%% maps:map over 1000 entries; get(500) of doubled values = 1000.
maps_map_large() ->
    M = maps:map(fun(_K, V) -> V * 2 end, big_map()),
    maps:get(500, M).

%% maps:filter over 1000 entries; keep evens -> size 500.
maps_filter_large() ->
    map_size(maps:filter(fun(_K, V) -> V rem 2 =:= 0 end, big_map())).

%% maps:fold over 1000 entries summing values = 500500.
maps_fold_large() ->
    maps:fold(fun(_K, V, A) -> A + V end, 0, big_map()).

%% maps:fold visits every key (order is map-impl-defined; sort for determinism).
%% sort(maps:fold(fun(K,_,A)->[K|A] end, [], #{3=>c,1=>a,2=>b})) = [1,2,3]
maps_fold_keys() ->
    lists:sort(maps:fold(fun(K, _V, A) -> [K | A] end, [], #{3 => c, 1 => a, 2 => b})).

%% maps:foreach always returns ok.
maps_foreach_ok() ->
    maps:foreach(fun(_K, _V) -> ok end, #{a => 1, b => 2}).

%% maps:filtermap keep-and-transform: V>10 -> {true, V*2}, else drop.
%% sort(to_list(maps:filtermap(... , #{1=>5,2=>20,3=>30}))) = [{2,40},{3,60}]
maps_filtermap_keep_double() ->
    lists:sort(maps:to_list(maps:filtermap(
        fun(_K, V) when V > 10 -> {true, V * 2};
           (_K, _V) -> false
        end,
        #{1 => 5, 2 => 20, 3 => 30}
    ))).

%% ===========================================================================
%% maps native intercepts: update_with arms
%% ===========================================================================

%% update_with/3 on a present key applies the fun. get(a) = 1+100 = 101.
maps_update_with3_present() ->
    maps:get(a, maps:update_with(a, fun(V) -> V + 100 end, #{a => 1})).

%% update_with/4 on a present key applies the fun (default ignored). 5*10 = 50.
maps_update_with4_present() ->
    maps:get(a, maps:update_with(a, fun(V) -> V * 10 end, 99, #{a => 5})).

%% update_with/4 on an absent key inserts the default (fun NOT called). = 42.
maps_update_with4_absent_default() ->
    maps:get(b, maps:update_with(b, fun(V) -> V + 1 end, 42, #{a => 1})).

%% merge_with on two empty maps -> empty map (size 0).
maps_merge_with_empty() ->
    map_size(maps:merge_with(fun(_K, A, B) -> A + B end, #{}, #{})).

%% ===========================================================================
%% maps: fun RAISES / WRONG SHAPE / bad key
%% ===========================================================================

maps_map_raise() ->
    caught(fun() -> maps:map(fun(_K, _V) -> error(boom) end, #{a => 1}) end).

maps_fold_throw() ->
    caught(fun() -> maps:fold(fun(_K, _V, _A) -> throw(stop) end, 0, #{a => 1}) end).

maps_foreach_exit() ->
    caught(fun() -> maps:foreach(fun(_K, _V) -> exit(bye) end, #{a => 1}) end).

%% maps:filter predicate non-bool -> error:{case_clause, V}.
maps_filter_case_clause() ->
    caught(fun() -> maps:filter(fun(_K, _V) -> not_bool end, #{a => 1}) end).

%% maps:filtermap bad return -> error:{case_clause, V}.
maps_filtermap_case_clause() ->
    caught(fun() -> maps:filtermap(fun(_K, _V) -> bad end, #{a => 1}) end).

%% Native intercept: the update fun raises -> error:boom propagates.
maps_update_with3_raise() ->
    caught(fun() -> maps:update_with(a, fun(_V) -> error(boom) end, #{a => 1}) end).

%% update_with/3 on an absent key -> error:{badkey, Key} (fun never called).
maps_update_with3_badkey() ->
    caught(fun() -> maps:update_with(z, fun(V) -> V end, #{a => 1}) end).

%% Native intercept: the combiner raises -> error:boom propagates.
maps_merge_with_raise() ->
    caught(fun() -> maps:merge_with(fun(_K, _A, _B) -> error(boom) end, #{a => 1}, #{a => 2}) end).

%% Native intercept: the combiner raises -> error:boom propagates.
maps_intersect_with_raise() ->
    caught(fun() -> maps:intersect_with(fun(_K, _A, _B) -> error(boom) end, #{a => 1}, #{a => 2}) end).
