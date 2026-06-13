%% #54 preemption + park-survival pins for the yieldable native HO BIFs.
%%
%% Each native higher-order `lists:*` / `maps:*` BIF that calls a user fun now
%% runs that fun as a reduction-counted, preemptible dispatch step (trap+resume)
%% instead of a synchronous `apply_fun` loop. Two properties this fixture pins:
%%
%%   1. PARK survival: a comparator/combiner/callback that does `receive after 0`
%%      (or any park) inside the HO BIF no longer trips `apply_fun_interp_fault`
%%      -- it parks and resumes, and the BIF completes with the correct value.
%%      Pre-#54 this faulted (the EtsFold migration fixed the same class for
%%      ets:foldl; see crates/dreamvm/tests/ets_foldl_receive_park.rs).
%%
%%   2. INTERLEAVING: a long-running HO BIF yields the scheduler so a sibling
%%      process makes progress concurrently rather than the HO BIF monopolising
%%      the slot until it finishes.
%%
%% All results are byte-identical to OTP; only yield timing changed.
%%
%% OTP version: 29.0.1.
-module(ho_bif_preempt).
-export([
    sort_receive_park/0,
    usort_receive_park/0,
    merge_receive_park/0,
    umerge_receive_park/0,
    filtermap_receive_park/0,
    zipwith_receive_park/0,
    zipwith3_receive_park/0,
    merge_with_receive_park/0,
    intersect_with_receive_park/0,
    iterator_fun_receive_park/0,
    interleave_sort/0,
    sort_comparator_raises/0,
    filtermap_callback_raises/0
]).

%% A `receive after 0` inside each fun forces a park+resume cycle per call.
%% The BIF must complete with the OTP-correct value.

sort_receive_park() ->
    lists:sort(fun(A, B) -> receive after 0 -> ok end, A =< B end, [5, 3, 1, 4, 2]).

usort_receive_park() ->
    lists:usort(fun(A, B) -> receive after 0 -> ok end, A =< B end, [3, 1, 2, 1, 3]).

merge_receive_park() ->
    lists:merge(fun(A, B) -> receive after 0 -> ok end, A =< B end, [1, 3, 5], [2, 4, 6]).

umerge_receive_park() ->
    lists:umerge(fun(A, B) -> receive after 0 -> ok end, A =< B end, [1, 2, 3], [2, 3, 4]).

filtermap_receive_park() ->
    lists:filtermap(
        fun(X) ->
            receive after 0 -> ok end,
            case X rem 2 of
                0 -> {true, X * 10};
                _ -> false
            end
        end,
        [1, 2, 3, 4, 5]
    ).

zipwith_receive_park() ->
    lists:zipwith(
        fun(X, Y) -> receive after 0 -> ok end, X + Y end,
        [1, 2, 3],
        [10, 20, 30]
    ).

zipwith3_receive_park() ->
    lists:zipwith3(
        fun(X, Y, Z) -> receive after 0 -> ok end, X + Y + Z end,
        [1, 2],
        [10, 20],
        [100, 200]
    ).

merge_with_receive_park() ->
    M = maps:merge_with(
        fun(_K, V1, V2) -> receive after 0 -> ok end, V1 + V2 end,
        #{1 => 10, 2 => 20},
        #{2 => 5, 3 => 30}
    ),
    {maps:get(1, M), maps:get(2, M), maps:get(3, M)}.

intersect_with_receive_park() ->
    M = maps:intersect_with(
        fun(_K, V1, V2) -> receive after 0 -> ok end, V1 * V2 end,
        #{1 => 10, 2 => 20, 3 => 30},
        #{2 => 3, 3 => 4}
    ),
    {maps:get(2, M), maps:get(3, M), map_size(M)}.

iterator_fun_receive_park() ->
    [Keys | _] = maps:iterator(
        #{3 => c, 1 => a, 2 => b},
        fun(A, B) -> receive after 0 -> ok end, A =< B end
    ),
    Keys.

%% Interleaving: a long lists:sort/2 must yield so the sibling's markers reach
%% the parent mailbox before the sort returns. The sibling sends `tick` markers
%% in a tight loop; the parent counts how many arrived by the time the sort
%% completes. Pre-#54 the sort monopolised the slot and zero markers arrived
%% until it finished; post-#54 it yields and the sibling interleaves, so at
%% least one marker is present. We return {SortHead, SortLast, MarkersSeen}.
interleave_sort() ->
    Parent = self(),
    Sib = spawn(fun() -> sib_loop(Parent) end),
    Big = lists:reverse(lists:seq(1, 4000)),
    Sorted = lists:sort(fun(A, B) -> A =< B end, Big),
    Sib ! {stop, self()},
    receive
        stopped -> ok
    end,
    Markers = drain_markers(0),
    {hd(Sorted), lists:last(Sorted), Markers}.

sib_loop(Parent) ->
    receive
        {stop, From} ->
            From ! stopped,
            ok
    after 0 ->
        Parent ! tick,
        sib_loop(Parent)
    end.

drain_markers(N) ->
    receive
        tick -> drain_markers(N + 1)
    after 0 ->
        N
    end.

%% Mid-iteration exception. With trap+resume the fun runs through the normal
%% dispatch loop, so a raise inside it propagates through the normal exception
%% machinery -- the fun is a genuine call frame (more OTP-faithful than the old
%% sync path's synthesised trace), and the partially-built result is discarded
%% with the continuation (no partial value escapes). We catch and return
%% {Class, Reason} so the Rust test can pin the class/reason against OTP 29.0.1
%% (error:boom). OTP: `lists:sort(fun(_,_) -> error(boom) end, [2,1])` raises
%% `error:boom` with the comparator fun on the stack.
sort_comparator_raises() ->
    try lists:sort(fun(_, _) -> error(boom) end, [2, 1, 3]) of
        V -> {ok, V}
    catch
        Class:Reason -> {Class, Reason}
    end.

%% Same for a filtermap callback that raises -- exercises the Group-A resume
%% path's exception unwind (partial `out` discarded).
filtermap_callback_raises() ->
    try lists:filtermap(fun(_) -> error(splat) end, [1, 2, 3]) of
        V -> {ok, V}
    catch
        Class:Reason -> {Class, Reason}
    end.
