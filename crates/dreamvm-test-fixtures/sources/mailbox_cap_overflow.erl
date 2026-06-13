%% mailbox_cap_overflow: M3 -- the additive `max_message_queue_len` hard cap.
%%
%% DREAM-only resilience bound (OTP has NO mailbox cap of any kind). When the
%% cap is armed (`[resilience] max_message_queue_len = N`) and a process's
%% mailbox length reaches N, the OWNING process is terminated with the trappable
%% reason `{message_queue_overflow, N}` at its next scheduler slot boundary.
%% Messages are never dropped or reordered.
%%
%% This fixture is run TWICE by the harness (`mailbox_cap.rs`):
%%
%%   1. CAP ARMED (DREAM-only; no OTP oracle -- OTP has no equivalent): the
%%      consumer is flooded past the cap while parked in a non-matching
%%      selective receive. The consumer dies with `{message_queue_overflow, N}`;
%%      a LINKED observer (spawned by run/0) receives the propagated reason via
%%      `trap_exit`. run/0 returns `{killed, N}`.
%%
%%   2. CAP OFF (the default -- the additive proof, differential vs C BEAM):
%%      the same flood does NOT kill the consumer. It drains its whole mailbox
%%      in FIFO order, proving no drop / no reorder, and acks the parent. run/0
%%      returns `{survived, Count}` where Count is the number of flood messages
%%      drained (must equal the number sent, in order). With the cap off DREAM
%%      behaves exactly as C BEAM: unbounded mailbox, same ordering.
%%
%% The consumer signals which path it took; run/0 reports it so the Rust test
%% asserts the right outcome per mode. Either way, NO message is dropped or
%% reordered -- the cap kills the process, it never discards a message.
%%
%% Returns `{killed, N}` (cap armed) or `{survived, Count}` (cap off).
%%
%% OTP source: there is no mailbox cap in OTP (`erl_trace.c:1765` documents the
%% `long_message_queue` *signal*, not a cap); the exit-reason propagation to a
%% linked process is the standard EXIT cascade (`erl_process.c::send_exit_signal`).
-module(mailbox_cap_overflow).
-export([run/0, consumer/2]).

%% Number of flood messages. The cap (when armed by the harness) is set BELOW
%% this so the flood crosses it; when off, all FLOOD survive and drain.
-define(FLOOD, 40).

run() ->
    process_flag(trap_exit, true),
    Self = self(),
    %% Link to the consumer so its `{message_queue_overflow, N}` exit propagates
    %% to us as a trapped EXIT signal (the linked-observer assertion).
    Consumer = spawn_link(fun() -> consumer(Self, ?FLOOD) end),
    %% Wait for the consumer to confirm it is parked before flooding, so the
    %% flood lands in its mailbox rather than racing its setup.
    receive
        {ready, Consumer} -> ok
    after 5000 ->
        error({timeout, consumer_not_ready})
    end,
    %% Flood past the cap with ordered, distinguishable messages.
    [Consumer ! {flood, N} || N <- lists:seq(1, ?FLOOD)],
    %% Release the consumer so it runs a slot (cap check fires here if armed).
    Consumer ! go,
    receive
        %% CAP ARMED: linked EXIT carries the typed overflow reason.
        {'EXIT', Consumer, {message_queue_overflow, N}} ->
            {killed, N};
        %% CAP OFF: consumer drained everything in order and acked.
        {drained, Consumer, Count, Ordered} ->
            true = Ordered,
            {survived, Count};
        {'EXIT', Consumer, Other} ->
            error({unexpected_exit_reason, Other})
    after 5000 ->
        error({timeout, no_consumer_result})
    end.

%% Park on a SELECTIVE receive that matches ONLY `go`, leaving every {flood, _}
%% sitting in the mailbox so the length climbs to (and past) the cap. After
%% matching `go` we PARK AGAIN on a timeout-only receive that does NOT match the
%% floods -- so the process goes Waiting with its mailbox still full, and the
%% scheduler's slot-boundary cap check observes the over-cap queue:
%%
%%   - cap ARMED: the slot boundary after `go` sees mailbox >= cap and kills us
%%     with `{message_queue_overflow, N}` BEFORE the timeout elapses.
%%   - cap OFF: the timeout elapses, we fall through and drain the flood in
%%     FIFO order (proving no drop / no reorder), then ack.
consumer(Parent, Expected) ->
    Parent ! {ready, self()},
    receive
        go -> ok
    end,
    %% Park with the full flood still queued. The cap check fires at this slot
    %% boundary (we are now Waiting with mailbox >= cap). If the cap is off the
    %% timeout elapses and we proceed to drain.
    receive
        %% Matches nothing in the flood; only here to force a Waiting slot.
        never_sent -> ok
    after 50 ->
        ok
    end,
    %% Reached only when the cap is OFF. Drain the flood and verify it arrived
    %% in order with nothing missing (no drop / no reorder).
    {Count, Ordered} = drain_in_order(0, 0, true),
    true = (Count =:= Expected),
    Parent ! {drained, self(), Count, Ordered},
    ok.

%% Drain every {flood, Seq} and assert Seq is strictly increasing from 1
%% (FIFO preserved). Returns {Count, OrderedBool}.
drain_in_order(Count, Last, Ordered) ->
    receive
        {flood, Seq} ->
            NowOrdered = Ordered andalso (Seq =:= Last + 1),
            drain_in_order(Count + 1, Seq, NowOrdered)
    after 0 ->
        {Count, Ordered}
    end.
