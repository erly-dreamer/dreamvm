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
    update_with3_receive_park/0,
    update_with4_receive_park/0,
    update_with3_extfun_receive_park/0,
    interleave_sort/0,
    interleave_update_with/0,
    bump/1,
    spin/1,
    sort_comparator_raises/0,
    filtermap_callback_raises/0,
    filtermap_cons_gc_survives/1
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

%% maps:update_with/{3,4} -- single-key HO BIFs. The updater fun runs as a
%% reduction-counted, preemptible dispatch step (trap+resume) the same way the
%% other HO maps BIFs do. A `receive after 0` inside the fun forces a park+
%% resume cycle; the BIF must complete with the OTP-correct value (the updated
%% map). Pre-fix the synchronous fallback ran the fun inline and a park tripped
%% apply_fun_interp_fault.
update_with3_receive_park() ->
    M = maps:update_with(
        a,
        fun(V) -> receive after 0 -> ok end, V + 100 end,
        #{a => 1, b => 2}
    ),
    {maps:get(a, M), maps:get(b, M)}.

update_with4_receive_park() ->
    M = maps:update_with(
        a,
        fun(V) -> receive after 0 -> ok end, V + 100 end,
        999,
        #{a => 1, b => 2}
    ),
    {maps:get(a, M), maps:get(b, M)}.

%% Same, but the updater is an EXTERNAL fun (`fun M:F/A`) targeting a user-module
%% export rather than an anonymous closure. The external-fun path used to fall to
%% the synchronous apply_fun fallback (a recursive dispatch_loop call) which is
%% NOT preemptible; the park inside `bump/1` tripped apply_fun_interp_fault. With
%% the external-fun trap wiring it parks and resumes like the closure path.
update_with3_extfun_receive_park() ->
    M = maps:update_with(a, fun ?MODULE:bump/1, #{a => 1, b => 2}),
    {maps:get(a, M), maps:get(b, M)}.

%% Target of the external-fun update_with. Parks once (forcing a trap+resume
%% through the scheduler) then returns V + 100, matching the closure cases.
bump(V) ->
    receive after 0 -> ok end,
    V + 100.

%% Long-running updater: spins through many parks so the BIF yields repeatedly
%% and a sibling can interleave. Returns the loop count so the result is
%% deterministic. Used by interleave_update_with/0 as an external fun.
spin(V) ->
    spin(V, 200).

spin(V, 0) ->
    V;
spin(V, N) ->
    receive after 0 -> ok end,
    spin(V + 1, N - 1).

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

%% Interleaving for update_with: the updater fun spins through many parks
%% (`receive after 0`) so the BIF yields repeatedly; a sibling sending `tick`
%% markers must interleave at least one before the BIF returns. Pre-fix the
%% synchronous external-fun fallback ran the fun inline and the sibling never
%% got a slot. Uses `fun ?MODULE:spin/1` so the EXTERNAL-fun path is exercised.
interleave_update_with() ->
    Parent = self(),
    Sib = spawn(fun() -> sib_loop(Parent) end),
    M = maps:update_with(k, fun ?MODULE:spin/1, #{k => 0}),
    Sib ! {stop, self()},
    receive
        stopped -> ok
    end,
    Markers = drain_markers(0),
    {maps:get(k, M), Markers}.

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

%% C11 (the inets_probe copying-collector UAF) regression. The exact dangling
%% shape: filtermap over CONS-bearing elements (`{Key, Value}` tuples whose
%% values are lists), where the user closure ALLOCATES heavily (forcing a
%% slot-boundary minor GC mid-iteration), then the result spine is CONSUMED by
%% pattern-matching every key+value (the `GetList` / `select_val` the inets httpd
%% header parser runs). Pre-fix, the parked filtermap continuation's `input`
%% snapshot shared the caller's young arena cells and was NOT rooted at the
%% pre-install slot-boundary GC, so an element dangled into a reclaimed slab --
%% silent corruption under the C4 flip. `Pairs` arrives as a RUNTIME ARG so erlc
%% cannot constant-fold the filtermap to a literal (the constant-folding lesson:
%% a literal-list filtermap is pre-evaluated and never exercises the dispatch
%% path). Returns the reconstructed key/value sum so a corrupt element surfaces
%% as a wrong value (or a crash under DREAMVM_GC_LEAK_POISON).
filtermap_cons_gc_survives(Pairs) ->
    %% Pre-fill the young generation to near H_DEFAULT_SIZE (233 slots) and keep
    %% it LIVE so the filtermap's park-slot allocation tips young over the GC
    %% limit -- driving a collection in the narrow window after the BIF returns
    %% its continuation but before the scheduler installs it in the rootset (the
    %% inets_probe pre-install GC window). The retained list is returned-through
    %% so it is not optimised away.
    Ballast = lists:seq(1, 220),
    Customised = lists:filtermap(
        fun({K, V}) ->
            %% Allocate a large throwaway list per call so each closure call
            %% blows past the young limit and forces a minor GC mid-iteration.
            _Garbage = lists:seq(1, 1000),
            {true, {K, [99 | V]}}
        end,
        Pairs
    ),
    %% Consume the result spine: walk every {Key, Value} and fold the tail. This
    %% is the GetList + element read that read poison pre-fix. Fold the ballast
    %% length in so the compiler keeps it live across the filtermap.
    consume(Customised, length(Ballast) - 220).

consume([], Acc) ->
    Acc;
consume([{K, V} | Tail], Acc) ->
    consume(Tail, Acc + K + lists:sum(V)).
