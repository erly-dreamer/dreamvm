%% subsys_timers: high-cardinality timer churn for the perf subsystem rig.
%%
%% Starts `N` timers, cancels the first half, and drains the second half as
%% they fire. section A of the zeek distillation flags the timer service as a
%% HashMap + BinaryHeap where cancellation leaves heap tombstones; this drives
%% N insertions + N div 2 cancellations + N div 2 firings through it.
%%
%% The firing delay is chosen large relative to how long cancelling N div 2
%% timers takes, so a cancel always wins the race against its own timer:
%% Cancelled = N div 2 and Fired = N - N div 2 deterministically, independent
%% of machine load. Answer {N, Fired, Cancelled}.
-module(subsys_timers).
-export([run/1]).

-define(DELAY_MS, 300).

run(N) ->
    Self = self(),
    Refs = [erlang:start_timer(?DELAY_MS, Self, ok) || _ <- lists:seq(1, N)],
    {ToCancel, ToFire} = lists:split(N div 2, Refs),
    Cancelled = lists:foldl(fun(Ref, Acc) ->
                                case erlang:cancel_timer(Ref) of
                                    false -> Acc;
                                    _Remaining -> Acc + 1
                                end
                            end, 0, ToCancel),
    Fired = collect(length(ToFire), 0),
    {N, Fired, Cancelled}.

collect(0, Acc) ->
    Acc;
collect(Remaining, Acc) ->
    receive
        {timeout, _Ref, ok} -> collect(Remaining - 1, Acc + 1)
    after 60000 ->
        Acc
    end.
