#!/usr/bin/env escript
%%! -noshell
%%
%% arc-A ASan matrix -- TRACE-CONFIG-ENABLED slice.
%%
%% Guards the class of arc-A shared-source UAF that NEITHER the compute
%% (mscheduler/parscale) NOR the serving/ETS/spawn rigs reach: a boxed `Term`
%% stored in a process-INDEPENDENT Rust `static` by a trace/system-config BIF,
%% then read back after the SETTER's arena has been freed. Two prior UAFs of
%% exactly this class shipped and hid here -- ETS `tid_term` and
%% `system_monitor`/`system_profile` -- because no rig ever ENABLED a system
%% monitor / profiler / logger. This rig does, for all five stores.
%%
%% The hazard (moving-collector / `unsafe-arena` default): the setter stores the
%% RAW process-heap box; when the setter process EXITS its arena is freed to the
%% allocator, and the read-back then dereferences freed memory ->
%% heap-use-after-free. (Process exit is the definitive arena-free -- a bare
%% `garbage_collect/0` only RESETS the bump arena for reuse and leaves the stale
%% box readable, so it does not surface the dangle.) The fix at every such site
%% is `value.copy_into(&mut Arena::off_heap())` before the store
%% (heap-independent + atomic) -- the ETS / persistent_term rule.
%%
%% Each probe: a CHILD process stores a BOXED value and exits (freeing its
%% arena); the parent allocates to encourage the freed slab to be reused/poisoned
%% and then reads the value back and DEREFERENCES it. Under ASan pre-fix a site
%% that stored the raw box aborts on the read-back deref; post-fix the value
%% survives, equals what was stored, and the run is 0-ASan. The logic-level
%% `survived` boolean is the ASan-unavailable fallback: pre-fix it reads garbage
%% (=> false), post-fix the off-heap copy (=> true).
%%
%% Run under the nightly `-Zsanitizer=address` binary:
%%   ASAN_OPTIONS=detect_leaks=0:abort_on_error=1 \
%%     DREAM_OTP_ROOT=<mise-otp> DREAM_BIN=<asan-dreamvm> \
%%     <asan-dreamvm> escript scripts/perf-rigs/trace_config_uaf.escript
%% Exit 0 + "trace_config_uaf: all 5 sites survived" = clean; any ASan abort or a
%% non-zero exit = a live arc-A static-store UAF.

main(_) ->
    Results = [
        probe_flag(cpu_topology,
                   [{node, [{processor, [{core, {logical, 0}},
                                         {core, {logical, 1}}]}]}]),
        probe_flag(error_logger, {file, <<"trace_config_uaf_error.log">>}),
        probe_flag(system_logger, {file, <<"trace_config_uaf_system.log">>}),
        probe_monitor([{long_gc, 42}, {large_heap, 4000000}, busy_port]),
        probe_profile([runnable_procs, scheduler])
    ],
    case lists:all(fun({_, Ok}) -> Ok end, Results) of
        true ->
            io:format("trace_config_uaf: all 5 sites survived~n", []),
            halt(0);
        false ->
            Bad = [Name || {Name, false} <- Results],
            io:format("trace_config_uaf: FAILED sites=~p~n", [Bad]),
            halt(1)
    end.

%% Store `Boxed` under `Flag` from a CHILD that exits (freeing its arena), then
%% read it back. The `=:=` on `Prev` dereferences the stored box (UAF pre-fix);
%% the atom `undefined` handed back in is an immediate, so it never dangles.
%%
%% CRITICAL: the stored term must be a genuine CHILD-arena box, not a compile-
%% time constant. A literal built in the source is folded into a MODULE LITERAL
%% (baked into the shared `Arc<DreamModule>`, already off-heap + atomic under
%% arc-A) and never dangles -- so it would mask the bug. `freshen/1`
%% (`binary_to_term(term_to_binary(_))`) rebuilds the term from bytes at runtime,
%% guaranteeing a heap allocation in the CHILD's arena.
probe_flag(Flag, Boxed0) ->
    Boxed = freshen(Boxed0),
    store_from_child(fun() -> erlang:system_flag(Flag, freshen(Boxed)) end),
    Prev = erlang:system_flag(Flag, undefined),
    Survived = (Prev =:= Boxed),
    io:format("~p: prev=~p survived=~p~n", [Flag, Prev, Survived]),
    {Flag, Survived}.

%% Force a runtime heap term (defeats constant-folding into a module literal).
freshen(T) -> binary_to_term(term_to_binary(T)).

%% `erlang:system_monitor/2` stores the boxed opts list in the SYSTEM_MONITOR
%% static; `system_monitor/0` reads {Pid, Opts} back. Opts are canonicalised
%% (order not preserved), so compare as a set.
probe_monitor(Opts) ->
    Self = self(),
    store_from_child(fun() -> erlang:system_monitor(Self, freshen(Opts)) end),
    Read = erlang:system_monitor(),
    Survived = opts_match(Read, Self, Opts),
    io:format("system_monitor: read=~p survived=~p~n", [Read, Survived]),
    erlang:system_monitor(undefined),
    {system_monitor, Survived}.

%% `erlang:system_profile/2` stores the boxed opts list in the SYSTEM_PROFILE
%% static; `system_profile/0` reads {Pid, Opts} back.
probe_profile(Opts) ->
    Self = self(),
    store_from_child(fun() -> erlang:system_profile(Self, freshen(Opts)) end),
    Read = erlang:system_profile(),
    Survived = opts_match(Read, Self, Opts),
    io:format("system_profile: read=~p survived=~p~n", [Read, Survived]),
    erlang:system_profile(undefined, []),
    {system_profile, Survived}.

%% Run `StoreFun` in a child process, wait for it to finish AND exit (its arena
%% is freed on teardown), then allocate a volume of garbage into the parent's
%% arena so the freed child slab is reused/poisoned before the read-back.
store_from_child(StoreFun) ->
    Parent = self(),
    {Pid, Ref} = spawn_monitor(fun() ->
        _ = StoreFun(),
        Parent ! {stored, self()}
    end),
    receive {stored, Pid} -> ok end,
    receive {'DOWN', Ref, process, Pid, _} -> ok end,
    _ = lists:sum(lists:seq(1, 500000)),
    _ = lists:sum(lists:seq(1, 500000)),
    ok.

opts_match({P, O}, Self, Opts) when P =:= Self -> lists:sort(O) =:= lists:sort(Opts);
opts_match(_, _, _) -> false.
