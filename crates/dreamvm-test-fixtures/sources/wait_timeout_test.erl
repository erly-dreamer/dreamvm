%% Exercises: wait_timeout (block until message or timeout).
%%
%% OTP source: erts/emulator/beam/emu/msg_instrs.tab wait_timeout_*.
%% Semantics: if mailbox has a message, take it; otherwise block for
%% Timeout ms and return 'timeout' if no message arrives.
%%
%% Two paths are covered:
%%   - poll/0: a message is sent to self() before entering receive, so
%%     wait_timeout fires the message branch immediately (no sleeping).
%%   - block/0: no message is ever sent, so the process suspends and the
%%     timeout branch fires after the timer expires -- exercising the
%%     blocking-suspend + timer-wakeup interaction in the scheduler that
%%     poll/0 never reaches.
-module(wait_timeout_test).
-export([poll/0, block/0]).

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
