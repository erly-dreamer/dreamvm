%% Fairness oracle: the PRODUCER/CONSUMER workload (multi-scheduler M4 / M5
%% trigger).
%%
%% WHY THIS EXISTS: this is the named, reproducible trigger for M5 (the periodic
%% push-rebalance, deferred). The oracle ships the corresponding test
%% `#[ignore]` -- a failing test that DOCUMENTS the deferral rather than a silent
%% gap (scope-and-completeness discipline). When M5 lands it is un-ignored and
%% must pass.
%%
%% The topology steal-on-idle CANNOT balance: a slow `producer/1` floods a fast
%% `consumer/1`'s mailbox; the consumer is ALWAYS runnable (it always has a
%% message to drain), so it NEVER goes idle, so it NEVER steals. Pull-based
%% balancing only fires from the idle arm -- a scheduler that never parks never
%% probes a victim. So a backlog that piles up behind the producer's scheduler
%% is never pulled away by the busy consumer's scheduler. Under steal-only the
%% no-starvation assertion fails (some process's reductions stall while others
%% advance), and THAT failure is the M5 gate: OTP's `check_balance`
%% (`erl_process.c:4894`) is a periodic PUSH precisely to catch this
%% slow-producer/fast-consumer case that pull misses.
%%
%% `consumer/1` drains its mailbox and recurses (always runnable while messages
%% remain, then blocks in `receive` -- the steal-only blind spot is that it is
%% rarely idle). `producer/2` sends a bounded burst to a peer then keeps itself
%% CPU-busy via `spin/1` so it stays runnable too. The oracle seeds an imbalanced
%% producer/consumer pairing and asserts the same structural fairness properties
%% as the balanced fixture; the difference is that this one is expected to FAIL
%% no-starvation under steal-only, marking the M5 trigger.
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
%% producer's scheduler keeps a runnable process -- the backlog that steal-only
%% cannot redistribute to the never-idle consumer's scheduler).
producer(_Peer, 0) ->
    spin(1000000);
producer(Peer, K) when is_integer(K), K > 0 ->
    Peer ! {work, K},
    producer(Peer, K - 1).

%% A tight CPU-bound countdown shared with the producer's busy tail: keeps a
%% process runnable across many slots so its reductions advance every slot.
spin(0) -> done;
spin(N) when is_integer(N), N > 0 -> spin(N - 1).
