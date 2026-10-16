%% Pinned-OTP reference for the PRIORITY half of the "Selective receive and
%% priority" semantics under the process contract in
%% docs/design/process/rust-beam-process-convergence.md. The receive half lives in
%% convergence_apply_mailbox.erl.
%%
%% ADR 0045 requires ONE logical queue shared by the Rust and BEAM sides of a
%% process, and the design's observability section requires standard
%% introspection to describe that one queue. Priority messages are the case
%% where "one queue" is least obvious: OTP 28 gives a process a second arrival
%% class that jumps ahead of everything already queued, and both the ordering
%% and the introspection that reports it have to survive convergence.
%%
%% The rules this pins, all of which a converged mailbox must reproduce:
%%
%%   1. Priority reception is OFF until the process creates a priority alias,
%%      and `process_info(P, priority_messages)` reports that state.
%%   2. BOTH sides must opt in. A plain send to a priority alias is an ordinary
%%      message; only `erlang:send(Alias, Msg, [priority])` is a priority
%%      message. This is the same two-sided rule `exit_signal/2` documents.
%%   3. A priority message is delivered ahead of ordinary messages already in
%%      the queue, not merely ahead of later ones.
%%   4. `unalias/1` deactivates the alias and the flag returns to false.
%%
%% OTP 29.0.5 authority:
%%   erts/preloaded/src/erlang.erl:2148 alias/1 `priority` option -- creates a
%%     "priority process alias".
%%   erts/preloaded/src/erlang.erl:2610 exit_signal/2 -- the two-sided rule:
%%     the option must be passed AND Dest must be an active priority alias, or
%%     the signal is handled as an ordinary one.
%%   erts/preloaded/src/erlang.erl:8609 process_info `priority_messages` item,
%%     since OTP 28.0.
-module(convergence_priority_messages).
-export([run/0]).

run() ->
    Before = flag(),
    Alias = alias([priority]),
    AfterAlias = flag(),

    %% (1) A plain send to a priority alias is an ORDINARY message. Both sides
    %% have to opt in, so this row is what stops a mailbox from treating every
    %% aliased send as urgent.
    self() ! {ordinary, 1},
    Alias ! {plain_to_alias, 1},
    self() ! {ordinary, 2},
    PlainOrder = drain([]),

    %% (2) `send/3` with the priority option jumps ahead of messages ALREADY in
    %% the queue.
    self() ! {ordinary, 1},
    self() ! {ordinary, 2},
    Sent = erlang:send(Alias, {urgent, 1}, [priority]),
    self() ! {ordinary, 3},
    PriorityOrder = drain([]),

    %% (3) A selective receive picks the priority message first even when an
    %% ordinary message matching the same pattern arrived earlier.
    self() ! {tagged, ordinary_first},
    _ = erlang:send(Alias, {tagged, priority_second}, [priority]),
    Selected = receive {tagged, V} -> V after 0 -> nothing end,
    SelectedRest = drain([]),

    %% (4) Deactivation restores the initial state, and a priority send to a
    %% dead alias is an ordinary message again.
    Unaliased = unalias(Alias),
    AfterUnalias = flag(),
    self() ! {ordinary, 1},
    _ = erlang:send(Alias, {after_unalias, 1}, [priority]),
    self() ! {ordinary, 2},
    AfterUnaliasOrder = drain([]),

    %% Reception follows live owners, not unread messages in the priority lane.
    First = alias([priority]),
    Last = alias([priority]),
    true = unalias(First),
    AfterFirstOfTwo = flag(),
    _ = erlang:send(Last, retained_priority, [priority]),
    {messages, [retained_priority]} = process_info(self(), messages),
    true = unalias(Last),
    LastOwnerReadback = process_info(self(), [priority_messages, messages]),
    Retained = receive retained_priority -> true after 0 -> false end,

    {
        {alias_is_a_reference, is_reference(Alias)},
        {flag_before_alias, Before},
        {flag_after_alias, AfterAlias},
        {plain_send_to_alias_is_ordinary, PlainOrder},
        {priority_send_result, Sent},
        {priority_send_jumps_the_queue, PriorityOrder},
        {selective_receive_prefers_priority, Selected},
        {selective_receive_remainder, SelectedRest},
        {unalias_result, Unaliased},
        {flag_after_unalias, AfterUnalias},
        {priority_send_after_unalias_is_ordinary, AfterUnaliasOrder},
        {flag_after_first_of_two, AfterFirstOfTwo},
        {last_owner_readback_with_unread, LastOwnerReadback},
        {retained_priority_message, Retained}
    }.

flag() ->
    case erlang:process_info(self(), priority_messages) of
        {priority_messages, Enabled} -> Enabled;
        Other -> {unexpected_process_info_shape, Other}
    end.

drain(Acc) ->
    receive
        Message -> drain([Message | Acc])
    after 0 ->
        lists:reverse(Acc)
    end.
