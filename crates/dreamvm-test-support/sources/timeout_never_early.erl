%% Timeouts never fire early: each of `receive after`, `erlang:send_after/3`
%% and `erlang:start_timer/3` waits at least its full timeout, measured with
%% erlang:monotonic_time/1, however far into a millisecond it was armed. OTP
%% rounds the deadline up to the next clock tick (get_timeout_pos in
%% erl_hl_timer.c). Each line prints how many of `Rounds` arms fired early.
-module(timeout_never_early).
-export([run/1]).

run(Rounds) ->
    [{Kind, early(Kind, Rounds)} || Kind <- [receive_after, send_after, start_timer]].

early(Kind, Rounds) ->
    length([T || T <- timeouts(Rounds), elapsed_us(Kind, T) < T * 1000]).

elapsed_us(Kind, T) ->
    %% Spread the arms across the millisecond.
    spin(rand:uniform(900)),
    Start = erlang:monotonic_time(microsecond),
    wait(Kind, T),
    erlang:monotonic_time(microsecond) - Start.

wait(receive_after, T) ->
    receive never_sent -> ok after T -> ok end;
wait(send_after, T) ->
    Ref = make_ref(),
    erlang:send_after(T, self(), Ref),
    receive Ref -> ok end;
wait(start_timer, T) ->
    TRef = erlang:start_timer(T, self(), tick),
    receive {timeout, TRef, tick} -> ok end.

%% Busy-waits about `Us` microseconds.
spin(Us) ->
    Until = erlang:monotonic_time(microsecond) + Us,
    spin_until(Until).

spin_until(Until) ->
    case erlang:monotonic_time(microsecond) >= Until of
        true -> ok;
        false -> spin_until(Until)
    end.

%% `Rounds` timeouts of 1 to 4 milliseconds.
timeouts(Rounds) ->
    [1 + N rem 4 || N <- lists:seq(1, Rounds)].
