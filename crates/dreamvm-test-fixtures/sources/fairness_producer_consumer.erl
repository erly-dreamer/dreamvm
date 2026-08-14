%% Historical producer/consumer scheduler workload.
%%
%% This fixture supplied the real `.beam` workload for the retired pull-steal
%% and proposed push-rebalance experiments. No current test treats it as a
%% movement oracle. It remains a reproducible slow-producer, fast-consumer
%% topology for future owner-granted transfer research.
%%
%% `consumer/1` drains its mailbox and recurses (always runnable while messages
%% remain, then blocks in `receive`). `producer/2` sends a bounded burst to a
%% peer, then keeps itself CPU-busy via `spin/1`.
-module(fairness_producer_consumer).
-export([consumer/1, producer/2, spin/1]).

%% Drain the mailbox; stay runnable while messages remain, then recurse to
%% wait for more. A fast consumer that never idles under sustained load.
consumer(Count) ->
    receive
        {work, _Payload} -> consumer(Count + 1);
        stop -> Count
    end.

%% Send a bounded burst of work to `Peer`, then spin to stay CPU-busy (so the
%% the producer's scheduler keeps a runnable process).
producer(_Peer, 0) ->
    spin(1000000);
producer(Peer, K) when is_integer(K), K > 0 ->
    Peer ! {work, K},
    producer(Peer, K - 1).

%% A tight CPU-bound countdown shared with the producer's busy tail: keeps a
%% process runnable across many slots so its reductions advance every slot.
spin(0) -> done;
spin(N) when is_integer(N), N > 0 -> spin(N - 1).
