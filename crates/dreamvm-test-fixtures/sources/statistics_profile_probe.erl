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
-module(statistics_profile_probe).
-export([gc_shape/0, io_shape/0, profile_shape/0]).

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
