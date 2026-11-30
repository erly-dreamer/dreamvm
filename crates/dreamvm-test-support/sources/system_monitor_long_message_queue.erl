%% system_monitor_long_message_queue: exercises the {long_message_queue, {Off, On}}
%% monitor hook (OTP 29 addition).
%%
%% Sets up `erlang:system_monitor/2` with `{long_message_queue, {Off, On}}` and
%% then drives a victim process's mailbox length up past `On` (high watermark)
%% and back down to `Off` (low watermark). The monitor must observe exactly the
%% edge-triggered pair:
%%
%%   {monitor, VictimPid, long_message_queue, true}    (crossing up   to >= On)
%%   {monitor, VictimPid, long_message_queue, false}   (crossing down to <= Off)
%%
%% Returns `pass` when both edges arrive in that order with the victim pid;
%% raises an error otherwise (a missing/extra/out-of-order edge surfaces as a
%% fixture exception, never a silent pass).
%%
%% OTP source: `erl_proc_sig_queue.h:1979-1993` (the on/off watermark checks);
%% `erl_trace.c:1865-1925` (the edge-triggered toggle); message shape
%% `{monitor, Pid, long_message_queue, Bool}` is `monitor_generic` at
%% `erl_trace.c:1747-1761` / `:1889` / `:1914`.
-module(system_monitor_long_message_queue).
-export([run/0, options_roundtrip/0, invalid_watermark/0]).

run() ->
    Self = self(),
    %% Watermarks: low (Off) = 2, high (On) = 5.
    _Old = erlang:system_monitor(Self, [{long_message_queue, {2, 5}}]),

    %% Spawn a victim that parks until told to drain, so we can flood its
    %% mailbox above the high watermark while it is idle.
    Victim = spawn(fun() -> victim_park() end),

    %% Flood the victim past On (5): send 8 messages. The victim is parked in a
    %% receive with a long timeout, so these pile up in its mailbox. The high
    %% watermark crossing fires {monitor, Victim, long_message_queue, true}.
    [Victim ! {msg, N} || N <- lists:seq(1, 8)],

    %% Wait for the `true` edge.
    Victim = await_edge(true),

    %% Tell the victim to drain its mailbox down to <= Off (2). The low
    %% watermark crossing fires {monitor, Victim, long_message_queue, false}.
    Victim ! drain,
    Victim = await_edge(false),

    %% The pair is exact: no further edge may follow.
    receive
        {monitor, _, long_message_queue, Extra} ->
            erlang:system_monitor(undefined),
            error({extra_long_message_queue_edge, Extra})
    after 200 -> ok
    end,
    erlang:system_monitor(undefined),
    pass.

%% Take the next {monitor, Pid, long_message_queue, _} edge whatever its
%% Boolean, so an out-of-order edge fails; return Pid. Fail loudly on timeout
%% so a missing edge is an exception.
await_edge(Bool) ->
    receive
        {monitor, Pid, long_message_queue, Bool} ->
            Pid;
        {monitor, _Pid, long_message_queue, Other} ->
            erlang:system_monitor(undefined),
            error({unexpected_long_message_queue_edge, Bool, Other})
    after 3000 ->
        erlang:system_monitor(undefined),
        error({missing_long_message_queue_edge, Bool})
    end.

%% Park on a SELECTIVE receive that matches ONLY `drain`, leaving every
%% flood `{msg, N}` sitting in the mailbox so the length climbs past the high
%% watermark. Matching `drain` skips past the buffered flood messages (they stay
%% in the mailbox) and transitions to the drain phase.
victim_park() ->
    receive
        drain ->
            victim_drain()
    after 5000 ->
        ok
    end.

victim_drain() ->
    receive
        _Any ->
            victim_drain()
    after 0 ->
        %% Mailbox drained; idle forever (the test ends when run/0 returns).
        receive
            _ -> victim_drain()
        after 5000 -> ok
        end
    end.

%% Exercise the ordinary selected option parser and query roundtrip.
options_roundtrip() ->
    Self = self(),
    _ = erlang:system_monitor(Self,
        [busy_port, busy_dist_port, {long_message_queue, {2, 5}}]),
    {Self, Options} = erlang:system_monitor(),
    true = lists:member(busy_port, Options),
    true = lists:member(busy_dist_port, Options),
    true = lists:member({long_message_queue, {2, 5}}, Options),
    _ = erlang:system_monitor(undefined),
    undefined = erlang:system_monitor(),
    pass.

invalid_watermark() ->
    try erlang:system_monitor(self(), [{long_message_queue, {5, 5}}]) of
        _ -> error(expected_badarg)
    catch error:badarg -> ok
    end,
    _ = erlang:system_monitor(self(), [{long_message_queue, false}]),
    {_, Options} = erlang:system_monitor(),
    false = lists:keymember(long_message_queue, 1, Options),
    _ = erlang:system_monitor(undefined),
    pass.
