# Scheduler signal-arm readiness, 2026-07-16

## Question

Can the scheduler avoid locking the OS-signal subscription table merely to
learn that no native signal watcher needs arming?

`Env::trap_signal` subscriptions are rare, but the scheduler checks for them
at every fast-resume boundary and drains their requests at every normal slot.
The common case is an empty queue.

## Profile

Fresh release profiles used the standard process rows: `fib:fib(37)`,
`ring:run(1000, 750000)`, and `ping_pong_bench:run(300000)`. The ring profile
attributed 3.49% of samples to `OsSignalInbox::has_pending_arms`, which locked
the subscription mutex to inspect a vector. The corresponding row was much
smaller on ping-pong and absent on compute.

## Change

`OsSignalInbox` now publishes whether the protected arm queue is non-empty in
an `AtomicBool`. Subscription and draining still mutate the queue under its
existing mutex. The scheduler's readiness check is therefore one relaxed
atomic load, and the draining method rejects an empty queue before locking.

The drain resets the flag while it still holds the same mutex used by writers,
so a subscription added after the drain cannot be hidden. If a concurrent
writer arrives just after an empty fast rejection, its flag remains set and
the next scheduler boundary services it. Signal delivery, subscriber
ownership, and per-VM isolation are unchanged.

In the final release profiles, neither `has_pending_arms` nor
`take_pending_arms` appeared above the 0.05% reporting floor on any standard
row.

## Release counters

The table reports five interleaved A/B means from `perf stat instructions:u`.
Each binary's own five-run boot mean is subtracted from its workload. The
candidate returned the expected `24157817`, `750`, and `300000` results.

| Workload | Parent instructions | Candidate instructions | Change |
| --- | ---: | ---: | ---: |
| `fib:fib(37)` | 3,529,473,266 | 3,529,424,110 | -0.001% |
| `ring:run(1000, 750000)` | 9,185,248,685 | 9,161,679,346 | -0.257% |
| `ping_pong_bench:run(300000)` | 36,466,143,555 | 36,447,710,451 | -0.051% |

## Correctness checks

The focused resource test covers empty, published, drained, and reset
readiness states. The complete scheduler suite covers signal subscriptions,
delivery, VM isolation, fast-resume fairness, timers, migration, and mailbox
behavior. The repository gate covers formatting, clippy, rustdoc, layer rules,
SDK consumers, examples, and the Rust-surface lint.

## Verdict

Keep the atomic readiness flag. It removes an unrelated mutex from ordinary
message scheduling, leaves compute neutral, and improves both message rows
without retaining process state or changing signal semantics.
