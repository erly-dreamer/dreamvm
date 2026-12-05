%% subsys_timers: high-cardinality timer churn for the perf subsystem rig.
%%
%% Starts `N` timers, cancels the first half, and drains the second half as
%% they fire. Cancellation can leave heap tombstones in timer storage;
%% this workload drives
%% N insertions + N div 2 cancellations + N div 2 firings through it.
%%
%% The firing delay (?DELAY_MS) is large relative to how long cancelling
%% N div 2 timers normally takes, so a cancel usually wins the race against
%% its own timer: Cancelled = N div 2 and Fired = N - N div 2. Under extreme
%% load a timer can fire before its cancel: `cancel_timer/1` returns `false`
%% and the timer counts in neither Cancelled nor Fired (failed cancellations
%% never join ToFire). Its timeout message then either triggers
%% `unexpected_timer` during collection or remains unread once collection
%% has finished. Answer {N, Fired, Cancelled}.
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
    Fired = collect(sets:from_list(ToFire), 0),
    {N, Fired, Cancelled}.

collect(Pending, Acc) ->
    case sets:size(Pending) of
        0 -> Acc;
        Remaining ->
            receive
                {timeout, Ref, ok} ->
                    case sets:is_element(Ref, Pending) of
                        true -> collect(sets:del_element(Ref, Pending), Acc + 1);
                        false -> error({unexpected_timer, Ref})
                    end
            after 60000 ->
                error({timers_incomplete, Remaining})
            end
    end.
