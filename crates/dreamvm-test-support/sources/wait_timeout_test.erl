%% Exercises: wait_timeout (block until message or timeout).
%%
%% OTP source: erts/emulator/beam/emu/msg_instrs.tab wait_timeout_*.
%% Semantics: if mailbox has a message, take it; otherwise block for
%% Timeout ms and return 'timeout' if no message arrives.
%%
%% Runtime and boundary paths are covered:
%%   - poll/0: a message is sent to self() before entering receive, so
%%     wait_timeout fires the message branch immediately (no sleeping).
%%   - block/0: no message is ever sent, so the process suspends and the
%%     timeout branch fires after the timer expires, exercising the
%%     blocking-suspend + timer-wakeup interaction in the scheduler that
%%     poll/0 never reaches.
%%   - timeout_bound_report/0: invalid timeout classes raise once no message
%%     matches, a queued match wins before timeout validation, the accepted
%%     maximum is released by a short wake timer, and BIF timers prove that
%%     their separate timeout domain remains wider, and absolute BIF timers
%%     stay inside the monotonic clock's range.
-module(wait_timeout_test).
-export([poll/0, block/0, timeout_bound_report/0]).
-compile({no_inline, [id/1, classify_timeout/1]}).

poll() ->
    self() ! hello,
    receive
        hello -> got_hello
    after 100 ->
        timed_out
    end.

%% No prior message: the receive blocks, the after-timer fires, and the
%% timeout branch returns `timed_out`. A short timeout keeps the test fast.
block() ->
    receive
        _Any -> got_message
    after 10 ->
        timed_out
    end.

timeout_bound_report() ->
    [
        {negative, classify_timeout(id(-1))},
        {noninteger, classify_timeout(id(not_a_timeout))},
        {over_32, classify_timeout(id(1 bsl 32))},
        {bigint, classify_timeout(id(1 bsl 80))},
        {queued_match_precedes_invalid, queued_match_precedes_invalid()},
        {max_32, classify_timeout(id((1 bsl 32) - 1))},
        {bif_timers_wider, bif_timers_wider()},
        {abs_timer_bounds, abs_timer_bounds()}
    ].

queued_match_precedes_invalid() ->
    MatchRef = make_ref(),
    self() ! {timeout_bound_match, MatchRef},
    receive
        {timeout_bound_match, MatchRef} -> matched
    after id(not_a_timeout) ->
        expired
    end.

classify_timeout(Timeout) ->
    WakeRef = make_ref(),
    WakeTimer = erlang:send_after(100, self(), {timeout_bound_wake, WakeRef}),
    try
        Result =
            receive
                {timeout_bound_wake, WakeRef} -> accepted
            after Timeout ->
                expired
            end,
        _ = erlang:cancel_timer(WakeTimer),
        Result
    catch
        error:timeout_value ->
            _ = erlang:cancel_timer(WakeTimer),
            timeout_value
    end.

bif_timers_wider() ->
    Delay = id(1 bsl 32),
    SendRef = erlang:send_after(Delay, self(), never_deliver),
    StartRef = erlang:start_timer(Delay, self(), never_deliver),
    SendRemaining = erlang:cancel_timer(SendRef),
    StartRemaining = erlang:cancel_timer(StartRef),
    is_reference(SendRef) andalso
        is_reference(StartRef) andalso
        is_integer(SendRemaining) andalso
        is_integer(StartRemaining).

%% An absolute BIF timer must name a time inside the monotonic clock's range
%% (`parse_timeout_pos`): a past time after the clock's start fires at once,
%% while a time before the start or past its end raises badarg. The rows are
%% relative to `monotonic_time/1`, so they hold whatever the clock's origin.
abs_timer_bounds() ->
    Now = erlang:monotonic_time(millisecond),
    [abs_timer(send_after, Now - 10),
     abs_timer(start_timer, Now + (1 bsl 42)),
     abs_timer(send_after, Now + 9223372036000),
     abs_timer(start_timer, Now - (1 bsl 40)),
     abs_timer(send_after, not_a_time)].

abs_timer(Bif, Time) ->
    try erlang:Bif(id(Time), self(), abs_timer_probe, [{abs, true}]) of
        Ref ->
            _ = erlang:cancel_timer(Ref),
            receive {timeout, Ref, abs_timer_probe} -> ok; abs_timer_probe -> ok
            after 0 -> ok
            end,
            accepted
    catch
        error:badarg -> badarg
    end.

id(Value) -> Value.
