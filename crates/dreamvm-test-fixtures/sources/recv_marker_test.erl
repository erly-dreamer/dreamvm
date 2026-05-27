%% Exercises: recv_marker_reserve, recv_marker_bind, recv_marker_use,
%% recv_marker_clear.
%%
%% These four opcodes implement the selective-receive marker optimisation
%% introduced in OTP 25 (JIT-only performance feature).  The pattern that
%% triggers them is: create a reference, then receive a message tagged with
%% that reference.  The compiler inserts recv_marker_reserve before the
%% make_ref call, recv_marker_bind + recv_marker_use after it, and
%% recv_marker_clear in both the matching and the timeout arms.
%%
%% Each exported function is one exercise:
%%   recv_with_timeout/0   -- reserves a marker, uses it, clears on timeout.
%%   recv_and_match/1      -- receives a message in a {Ref, Result} envelope.
-module(recv_marker_test).
-export([recv_with_timeout/0, recv_and_match/1]).

%% recv_with_timeout/0
%% Creates a reference, enters a receive with a 0ms timeout.
%% The compiler emits all four recv_marker_* opcodes; the timeout arm
%% fires immediately (no matching message in the mailbox).
recv_with_timeout() ->
    Ref = make_ref(),
    receive
        {Ref, Result} -> Result
    after 0 ->
        timeout
    end.

%% recv_and_match/1
%% Sends a {Ref, Payload} message to self and receives it.
%% The compiler emits recv_marker_* for the receive; erlang:self/0 and
%% the send are exercised as well.
recv_and_match(Payload) ->
    Ref = make_ref(),
    self() ! {Ref, Payload},
    receive
        {Ref, V} -> V
    after 1000 ->
        timeout
    end.
