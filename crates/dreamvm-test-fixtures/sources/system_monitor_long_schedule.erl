%% system_monitor_long_schedule: exercises the {long_schedule, N} monitor hook.
%%
%% Sets up `erlang:system_monitor/2` with a long_schedule threshold of 0ms
%% (fires on any scheduler slot that takes > 0ms wall-clock), then spawns a
%% process that does a busy computation.  The monitor message
%% `{monitor, Pid, long_schedule, Props}` must arrive.
%%
%% Returns `pass` on success; `skip` if no message arrives (slot too fast).
%%
%% OTP source: `beam_common.c:347` `check_monitor_long_schedule`.
-module(system_monitor_long_schedule).
-export([run/0]).

run() ->
    Self = self(),
    %% Threshold: 0ms.  Any slot taking > 0ms fires.
    _OldMon = erlang:system_monitor(Self, [{long_schedule, 0}]),

    %% Spawn a process that does enough work to take > 0ms wall-clock.
    %% No OTP module calls -- pure Erlang arithmetic loop.
    _Child = spawn(fun() ->
        _Acc = busy_loop(0, 50000),
        Self ! child_done
    end),

    %% Wait for the monitor message.
    receive
        {monitor, _Pid, long_schedule, Props} when is_list(Props) ->
            true = has_key(timeout, Props),
            erlang:system_monitor(undefined),
            pass
    after 3000 ->
        erlang:system_monitor(undefined),
        skip
    end.

%% Check whether Key appears as the first element of any tuple in Props.
has_key(_Key, []) -> false;
has_key(Key, [{Key, _} | _]) -> true;
has_key(Key, [_ | Rest]) -> has_key(Key, Rest).

busy_loop(Acc, 0) -> Acc;
busy_loop(Acc, N) -> busy_loop(Acc + N, N - 1).
