%% Exercises: wait_timeout (block until message or timeout).
%%
%% OTP source: erts/emulator/beam/emu/msg_instrs.tab wait_timeout_*.
%% Semantics: if mailbox has a message, take it; otherwise block for
%% Timeout ms and return 'timeout' if no message arrives.
%%
%% In this fixture we test the poll-for-message path: a message is sent
%% to self() before entering receive, so wait_timeout fires the message
%% branch immediately (no actual sleeping).
-module(wait_timeout_test).
-export([poll/0]).

poll() ->
    self() ! hello,
    receive
        hello -> got_hello
    after 100 ->
        timed_out
    end.
