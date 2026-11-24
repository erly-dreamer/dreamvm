%% Pinned-OTP differential for the built-in process tracer's self-delivery
%% rule. Installing a process as its own tracer succeeds, but erl_tracer
%% discards events when tracer and tracee are identical. A distinct process
%% tracer must still receive the forced collection's start/end pair.
-module(trace_self_gc).

-export([run/0]).

run() ->
    Self = self(),

    SelfOn = erlang:trace(Self, true, [garbage_collection]),
    true = erlang:garbage_collect(),
    SelfDelivery =
        receive
            {trace, Self, _Tag, _Info} -> delivered
        after 0 ->
            suppressed
        end,
    SelfOff = erlang:trace(Self, false, [garbage_collection]),

    Tracer = spawn(fun() -> collect_gc_pair(Self, Self) end),
    OtherOn = erlang:trace(
        Self,
        true,
        [garbage_collection, {tracer, Tracer}]
    ),
    true = erlang:garbage_collect(),
    OtherDelivery =
        receive
            {gc_trace_events, Tracer, Events} -> Events
        after 1000 ->
            timeout
        end,
    OtherOff = erlang:trace(Self, false, [garbage_collection]),
    Tracer ! stop,

    {SelfOn, SelfDelivery, SelfOff, OtherOn, OtherDelivery, OtherOff}.

collect_gc_pair(Tracee, Owner) ->
    First = receive_gc_event(Tracee),
    Second = receive_gc_event(Tracee),
    Owner ! {gc_trace_events, self(), [First, Second]},
    receive
        stop -> ok
    end.

receive_gc_event(Tracee) ->
    receive
        {trace, Tracee, Tag, _Info} -> gc_phase(Tag)
    after 1000 ->
        timeout
    end.

gc_phase(gc_minor_start) -> start;
gc_phase(gc_major_start) -> start;
gc_phase(gc_minor_end) -> 'end';
gc_phase(gc_major_end) -> 'end';
gc_phase(Other) -> {unexpected, Other}.
