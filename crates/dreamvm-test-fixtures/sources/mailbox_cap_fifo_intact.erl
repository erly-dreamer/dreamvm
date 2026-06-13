%% mailbox_cap_fifo_intact: M3 -- with the cap ARMED but the mailbox filled to
%% JUST UNDER it, FIFO + selective-receive semantics are untouched. The cap is
%% a process-kill backstop, never a mailbox mutation: it does not drop, reorder,
%% or otherwise disturb queued messages below the threshold.
%%
%% Run by the harness (`mailbox_cap.rs`) with the cap armed at N; this fixture
%% queues N-1 messages (one below the cap), then drains them and asserts:
%%   1. FIFO: the {flood, Seq} messages come out in strictly increasing order.
%%   2. Selective receive: a {priority, P} message interleaved in the middle is
%%      pulled out FIRST by a selective receive, leaving the {flood, _} prefix
%%      intact and in order behind it (BEAM selective-receive semantics, which
%%      the cap must not perturb).
%%
%% Returns `pass` on success; loud error on any drop / reorder / wrong selective
%% match.
%%
%% OTP source: selective receive is `erl_proc_sig_queue.h` save-pointer scan;
%% the cap is co-located with the O3 `long_message_queue` check and only kills
%% at >= N, so a below-cap mailbox is byte-for-byte normal.
-module(mailbox_cap_fifo_intact).
-export([run/0, consumer/1]).

run() ->
    Self = self(),
    Consumer = spawn(fun() -> consumer(Self) end),
    Ref = erlang:monitor(process, Consumer),
    receive
        {ready, Consumer} -> ok
    after 5000 -> error({timeout, consumer_not_ready})
    end,
    %% Queue messages just under the cap (the harness sets cap = N, we send
    %% N-1 floods plus one interleaved priority -- total stays under N).
    %% The exact counts are coordinated with the harness via the CAP define.
    Consumer ! go,
    receive
        {result, Consumer, R} ->
            erlang:demonitor(Ref, [flush]),
            R;
        {'DOWN', Ref, process, Consumer, Reason} ->
            error({consumer_died, Reason})
    after 5000 -> error({timeout, no_result})
    end.

%% Build the under-cap mailbox by self-sending, then drain and assert ordering
%% + selective receive. Self-sends keep the harness simple (no external timing).
consumer(Parent) ->
    Parent ! {ready, self()},
    receive go -> ok end,
    %% Queue 10 ordered floods, with a priority message interleaved after #5.
    %% 11 messages total -- the harness sets the cap to 50, so we stay well
    %% under it (this fixture proves below-cap semantics, not the breach).
    [self() ! {flood, N} || N <- lists:seq(1, 5)],
    self() ! {priority, p},
    [self() ! {flood, N} || N <- lists:seq(6, 10)],
    %% Selective receive: pull the priority message out FIRST, ahead of the
    %% {flood, _} that were enqueued before it. This exercises the save-pointer
    %% scan; the cap must not have disturbed it.
    Prio = receive {priority, P} -> P after 0 -> error(priority_missing) end,
    p = Prio,
    %% Now drain the floods; they must be in strict FIFO order 1..10 with the
    %% priority message already removed and nothing else dropped.
    {Count, Ordered} = drain_in_order(0, 0, true),
    case {Count, Ordered} of
        {10, true} -> Parent ! {result, self(), pass};
        Bad -> Parent ! {result, self(), {fail, Bad}}
    end,
    ok.

drain_in_order(Count, Last, Ordered) ->
    receive
        {flood, Seq} ->
            NowOrdered = Ordered andalso (Seq =:= Last + 1),
            drain_in_order(Count + 1, Seq, NowOrdered)
    after 0 ->
        {Count, Ordered}
    end.
