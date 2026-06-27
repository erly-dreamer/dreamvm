%% statistics_profile_probe.erl -- observability probe for
%% erlang:statistics(garbage_collection | io) and erlang:system_profile/2.
%%
%% Pins the OTP 29.0.1 message + tuple SHAPES that the observability surface
%% must reproduce. The differential oracle asserts DREAM matches these.
%%
%% API:
%%
%%   gc_shape/0 -> {Before, After}
%%     Each is the 3-tuple returned by erlang:statistics(garbage_collection):
%%     {NumGcs, WordsReclaimed, 0}. The oracle asserts:
%%       - both are 3-tuples
%%       - the THIRD element is always 0 (OTP hard-codes it)
%%       - the counters are monotone (After's NumGcs >= Before's; words >= )
%%     OTP 29.0.1: statistics(garbage_collection) -> {352,430476,0} then
%%     {375,830898,0} after a lists:seq + garbage_collect; third element 0.
%%
%%   io_shape/0 -> {{input, In}, {output, Out}}
%%     The exact tuple returned by erlang:statistics(io). The oracle asserts
%%     the nested-tuple shape with the `input` / `output` tag atoms and
%%     non-negative integer byte counts.
%%     OTP 29.0.1: statistics(io) -> {{input,50},{output,11}}.
%%
%%   profile_shape/0 -> {Count, Sample}
%%     Registers self() as the system profiler for [runnable_procs], spawns a
%%     short busy worker, lets it run, deregisters, then drains its own mailbox
%%     for {profile, ...} messages. Returns the count and the first sample (or
%%     the atom `none`).
%%     OTP 29.0.1 emits {profile, Pid, active, {M,F,A}, {Mega,Sec,Micro}} --
%%     a 5-tuple: the `profile` tag, the worker pid, an activity atom
%%     (active | inactive), the current MFA (or 0), and the NOW timestamp triple.
%%     The oracle asserts the sample is a 5-tuple led by `profile` with an
%%     activity atom in {active, inactive}.
%%
%%   cpu_runnable_counts/0 -> {ActiveCount, InactiveCount}
%%     Registers self() as the [runnable_procs] profiler, spawns (and monitors)
%%     a CPU-bound worker that spans MANY reduction slots WITHOUT ever blocking,
%%     then exits, and counts the worker's `active` / `inactive` profile events.
%%     OTP fires runnable_procs events only at true runnable<->non-runnable
%%     transitions, NOT per scheduler slot, so a worker that is spawned, runs
%%     across many slots, and exits goes `active` exactly ONCE (at spawn) no
%%     matter how many slots it spans. A per-slot emitter would instead fire one
%%     `active` per slot. The ACTIVE count is the discriminator and is race-free
%%     (it does not depend on collecting the exit `inactive`, which is emitted as
%%     the process dies and races with teardown).
%%     OTP 29.0.1: ActiveCount = 1.
%%
%%   block_runnable_counts/0 -> {ActiveCount, InactiveCount}
%%     Like cpu_runnable_counts/0 but the worker blocks on `receive` first
%%     (going `inactive`), is woken by a message (going `active` again), runs
%%     across many slots, then exits. The worker therefore goes `active` exactly
%%     TWICE: spawn and wake. The multi-slot burn after the wake adds no further
%%     `active` -- the per-slot bug would.
%%     OTP 29.0.1: ActiveCount = 2, InactiveCount >= 1 (the block; the exit
%%     `inactive` may or may not be collected).
-module(statistics_profile_probe).
-export([gc_shape/0, io_shape/0, profile_shape/0,
         cpu_runnable_counts/0, block_runnable_counts/0]).

gc_shape() ->
    Before = erlang:statistics(garbage_collection),
    %% Allocate + force a collection so the counters move.
    _ = alloc_pressure(2000, []),
    erlang:garbage_collect(),
    After = erlang:statistics(garbage_collection),
    {Before, After}.

io_shape() ->
    erlang:statistics(io).

profile_shape() ->
    Self = self(),
    %% Register self as the profiler for runnable_procs activity.
    erlang:system_profile(Self, [runnable_procs]),
    %% Spawn a worker that runs across scheduler slots so it is scheduled in
    %% and out at least once, producing active/inactive profile events.
    _Worker = spawn(fun() -> busy(2000, 0) end),
    %% Yield a few times so the worker is scheduled and the emitter fires.
    yield_loop(20),
    %% Deregister the profiler.
    erlang:system_profile(undefined, []),
    %% Drain profile messages from our own mailbox.
    Profiles = drain_profiles([]),
    Sample = case Profiles of
        [First | _] -> First;
        [] -> none
    end,
    {length(Profiles), Sample}.

%% Allocate a list to create heap pressure; returns the built list so it is
%% live until the caller drops it.
alloc_pressure(0, Acc) -> Acc;
alloc_pressure(N, Acc) when N > 0 ->
    alloc_pressure(N - 1, [N | Acc]).

busy(0, Acc) -> Acc;
busy(N, Acc) when N > 0 -> busy(N - 1, Acc + N).

%% Burn reductions across slots without needing timer (which may not be loaded).
yield_loop(0) -> ok;
yield_loop(N) when N > 0 ->
    _ = erlang:yield(),
    spin(500),
    yield_loop(N - 1).

spin(0) -> ok;
spin(N) when N > 0 -> spin(N - 1).

%% Collect every {profile, ...} message currently in the mailbox, newest first
%% reversed to delivery order.
drain_profiles(Acc) ->
    receive
        {profile, _Pid, _Activity, _Where, _Ts} = M ->
            drain_profiles([M | Acc]);
        {profile, _What, _Id, _Activity, _Count, _Ts} = M ->
            drain_profiles([M | Acc])
    after 0 ->
        lists:reverse(Acc)
    end.

%% ---------------------------------------------------------------------------
%% runnable_procs activity-COUNT probes (transition-faithful)
%% ---------------------------------------------------------------------------

%% The worker runs across many scheduler slots and EXITS; the collector counts
%% its `active` / `inactive` events. Termination is via the worker's monitor
%% `DOWN` -- a signal, which reliably reaches the (self-profiling) collector even
%% though regular profile messages can interleave with the collector's own
%% transitions. The ACTIVE count is the race-free discriminator: it is decided
%% by the worker's true runnable<->non-runnable transitions, independent of
%% whether the worker's exit `inactive` is collected before the `DOWN`.

cpu_runnable_counts() ->
    Self = self(),
    erlang:system_profile(Self, [runnable_procs]),
    %% Worker burns across MANY scheduler slots (never blocking -> stays
    %% runnable -> exactly one `active`), then exits. A per-slot emitter would
    %% instead fire one `active` per slot.
    {W, Ref} = spawn_monitor(fun() -> burn(50000) end),
    {Active, Inactive} = collect_counts(W, Ref, 0, 0, none),
    erlang:system_profile(undefined, []),
    {Active, Inactive}.

block_runnable_counts() ->
    Self = self(),
    erlang:system_profile(Self, [runnable_procs]),
    %% spawn (active) -> block on `go` (inactive) -> woken, burn (active) ->
    %% exit. The collector sends `go` on the first `inactive` (the worker has
    %% parked), so the wake -- the SECOND `active` -- is exercised. The burn
    %% after the wake adds no further `active` under transition-faithful emission.
    {W, Ref} = spawn_monitor(fun() ->
                  receive go -> ok end,
                  burn(50000)
              end),
    {Active, Inactive} = collect_counts(W, Ref, 0, 0, wake),
    erlang:system_profile(undefined, []),
    {Active, Inactive}.

%% Count the worker's active/inactive profile events until it exits (`DOWN`).
%% `Handshake` is `wake` to send `go` the first time the worker goes `inactive`
%% (it has parked on its receive), then `none`.
collect_counts(W, Ref, Active, Inactive, Handshake) ->
    receive
        {profile, W, active, _Where, _Ts} ->
            collect_counts(W, Ref, Active + 1, Inactive, Handshake);
        {profile, W, inactive, _Where, _Ts} ->
            Handshake1 = case Handshake of
                             wake -> W ! go, none;
                             _ -> Handshake
                         end,
            collect_counts(W, Ref, Active, Inactive + 1, Handshake1);
        {profile, _Other, _A, _Wh, _Ts} ->
            collect_counts(W, Ref, Active, Inactive, Handshake);
        {'DOWN', Ref, process, W, _Reason} ->
            %% Drain any worker profile events still queued (the exit `inactive`
            %% may trail the DOWN), then report. `after 0` is fine: anything
            %% emitted before the worker died is already queued by now.
            drain_counts(W, Active, Inactive)
    end.

drain_counts(W, Active, Inactive) ->
    receive
        {profile, W, active, _Where, _Ts} ->
            drain_counts(W, Active + 1, Inactive);
        {profile, W, inactive, _Where, _Ts} ->
            drain_counts(W, Active, Inactive + 1);
        {profile, _Other, _A, _Wh, _Ts} ->
            drain_counts(W, Active, Inactive)
    after 0 ->
        {Active, Inactive}
    end.

%% Burn reductions across many scheduler slots without blocking.
burn(0) -> ok;
burn(N) when N > 0 -> burn(N - 1).
