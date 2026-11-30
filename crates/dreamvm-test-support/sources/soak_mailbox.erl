%% soak_mailbox.erl -- many-to-one mailbox flood + FIFO/selective-receive soak.
%%
%% PURPOSE
%%   Sustained message-passing churn against a single consumer mailbox, with
%%   two correctness invariants the soak must hold under load:
%%     * NO MESSAGE LOSS: the consumer drains exactly the number of messages
%%       the producers sent (sum check),
%%     * FIFO PER SENDER: messages from any one producer arrive in send order
%%       (BEAM guarantees per-sender ordering; the consumer asserts the
%%       sequence number from each producer is strictly increasing).
%%   A selective-receive pass at the end pulls a sentinel out of a populated
%%   mailbox to exercise the scan-and-match path under a non-empty queue.
%%
%% API (via `dream run`):
%%   soak_mailbox:run(Producers, PerProducer) -> {ok, Total, OrderOk}
%%     Spawn `Producers` producers, each sending `PerProducer` tagged,
%%     sequence-numbered messages to the consumer (this process).  The
%%     consumer drains all of them, checks per-sender FIFO, then does one
%%     selective receive of a final sentinel.
%%     Returns the total drained (must == Producers*PerProducer) and whether
%%     per-sender FIFO held (must == true).
-module(soak_mailbox).
-export([run/2, fitting_run/2, producer/3]).

%% A fitting-send consumer sets the receiver's minimum before this entry.
%% Collection commits real vacant storage at that minimum before any producer
%% starts. A spawn minimum alone only establishes heap policy.
fitting_run(Producers, PerProducer) ->
    true = erlang:garbage_collect(),
    run(Producers, PerProducer).

run(Producers, PerProducer) when Producers > 0, PerProducer > 0 ->
    Consumer = self(),
    Total = Producers * PerProducer,
    %% Launch the producer fan-in.  Each producer is tagged with an integer id
    %% so the consumer can track per-sender sequence ordering.
    launch(Producers, PerProducer, Consumer),
    %% Drain exactly Total work messages, asserting per-sender FIFO via a map
    %% of last-seen sequence per producer id.
    Expected = maps:from_list([{Id, PerProducer + 1} || Id <- lists:seq(1, Producers)]),
    OrderOk = drain(Total, Expected),
    %% Selective receive: post a sentinel behind nothing (mailbox now empty of
    %% work) and pull it by pattern -- exercises the match scan path.
    Consumer ! {sentinel, done},
    receive {sentinel, done} -> ok end,
    {ok, Total, OrderOk}.

launch(0, _PerProducer, _Consumer) ->
    ok;
launch(P, PerProducer, Consumer) when P > 0 ->
    spawn(soak_mailbox, producer, [P, PerProducer, Consumer]),
    launch(P - 1, PerProducer, Consumer).

%% Producer Id sends Seq=1..PerProducer in order to the consumer.
producer(_Id, 0, _Consumer) ->
    ok;
producer(Id, Seq, Consumer) when Seq > 0 ->
    Consumer ! {work, Id, Seq},
    producer(Id, Seq - 1, Consumer).

%% Drain Remaining work messages, tracking per-sender FIFO.  Producer Id sends
%% Seq counting DOWN from PerProducer to 1, so each sender's next message must
%% be exactly one below the previous one.  LastSeen starts with every expected
%% producer at PerProducer + 1; an unknown producer, a skipped or repeated Seq,
%% or a producer that did not reach 0 when the count is met yields false.
drain(0, LastSeen) ->
    lists:all(fun(Last) -> Last =:= 1 end, maps:values(LastSeen));
drain(Remaining, LastSeen) when Remaining > 0 ->
    receive
        {work, Id, Seq} ->
            case maps:get(Id, LastSeen, undefined) of
                Prev when Seq =:= Prev - 1 ->
                    drain(Remaining - 1, maps:put(Id, Seq, LastSeen));
                _ ->
                    %% FIFO violation or unexpected producer.  Keep draining so
                    %% the run terminates, but the result is now false.
                    _ = drain(Remaining - 1, LastSeen),
                    false
            end
    end.
