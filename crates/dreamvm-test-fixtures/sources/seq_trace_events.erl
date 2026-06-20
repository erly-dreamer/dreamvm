%% seq_trace event-surface fixture (observability -- the seq_trace event chunk).
%%
%% Proves the seq_trace EVENT surface: a process with an active token + the
%% send / receive / print flags causes `{seq_trace, Label, {send|receive|print,
%% {Lastcnt, Serial}, Sender, Receiver, Msg}}` events to be delivered to the
%% node-global system seq tracer (`seq_trace:set_system_tracer/1`). The token
%% propagation half (set/get/serial/label threading through send -> mailbox ->
%% receive) was wired earlier (O6); this fixture exercises the EVENTS that ride
%% on top of it.
%%
%% The fixture calls the raw BIFs directly (`erlang:seq_trace/2`,
%% `erlang:seq_trace_print/1`) so it is self-contained -- no OTP `seq_trace.beam`
%% kernel module need be loaded. `seq_trace:set_token/2` is a thin wrapper over
%% `erlang:seq_trace/2`; `seq_trace:print/1` over `erlang:seq_trace_print/1`.
%%
%% Determinism (design section 7: single-order workloads): the tracee sends a
%% message to ITSELF and then receives it, so the SEND and RECEIVE events fire
%% in a fixed order on a single process with no inter-process scheduling race.
%% A final `seq_trace_print/1` adds the PRINT event. The system tracer (set up
%% by the harness, not the fixture) collects exactly three events:
%%
%%   {seq_trace, 17, {send,    {0, 1}, Self, Self, hello}}
%%   {seq_trace, 17, {receive, {1, 1}, Self, Self, hello}}
%%   {seq_trace, 17, {print,   {1, 2}, Self, [],   done}}
%%
%% The serial pairs are the lamport-clock {Lastcnt, Serial}: send advances the
%% clock 0->1 (lastcnt 0); receive re-installs the arrived token (lastcnt 1,
%% serial 1); print advances the clock again 1->2 (lastcnt 1).
%%
%% OTP source citations:
%%   - erts/emulator/beam/erl_trace.c::seq_trace_output_generic (event tuple)
%%   - erts/emulator/beam/bif.c::seq_trace_2 / seq_trace_print_1 (the BIFs)
%%   - lib/kernel/src/seq_trace.erl::set_system_tracer/1 (the tracer registry)
-module(seq_trace_events).
-export([run/0, run_term_label/0]).

run() ->
    erlang:seq_trace(label, 17),
    erlang:seq_trace(send, true),
    erlang:seq_trace('receive', true),
    erlang:seq_trace(print, true),
    self() ! hello,
    receive
        hello -> ok
    end,
    erlang:seq_trace_print(done),
    %% Clear the token flags so the token does not leak into post-workload
    %% sends (the harness' own `Parent ! done` reply, code-server loads, etc.).
    %% OTP keeps the token active on the process otherwise, and every later
    %% send/receive on this process would fire an event. Resetting the three
    %% event flags bounds the captured sequence to exactly the three events
    %% above.
    erlang:seq_trace(send, false),
    erlang:seq_trace('receive', false),
    erlang:seq_trace(print, false),
    ok.

%% Same single-process send/receive/print sequence, but with a NON-INTEGER
%% label (a tuple). OTP 21+ allows any term as the seq_trace label; the label
%% rides every event's `Label` slot verbatim:
%%
%%   {seq_trace, {tag,7}, {send,    {0, 1}, Self, Self, hello}}
%%   {seq_trace, {tag,7}, {receive, {1, 1}, Self, Self, hello}}
%%   {seq_trace, {tag,7}, {print,   {1, 2}, Self, [],   done}}
%%
%% This is the differential that catches an integer-only label store: a VM that
%% coerces the label to 0 (or badargs on a non-integer label) renders a wrong
%% `Label` slot here. `seq_trace:print/2` is also exercised with the tuple label
%% to prove the `=:=` label match accepts a non-integer Label arg.
run_term_label() ->
    erlang:seq_trace(label, {tag, 7}),
    erlang:seq_trace(send, true),
    erlang:seq_trace('receive', true),
    erlang:seq_trace(print, true),
    self() ! hello,
    receive
        hello -> ok
    end,
    %% print/2 with a matching tuple label fires; a non-matching label does not.
    false = erlang:seq_trace_print({tag, 8}, skipped),
    true = erlang:seq_trace_print({tag, 7}, done),
    erlang:seq_trace(send, false),
    erlang:seq_trace('receive', false),
    erlang:seq_trace(print, false),
    ok.
