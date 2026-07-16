# Scheduler slot local-key retention, 2026-07-16

## Question

Can the scheduler derive the running process's packed local key once and reuse
it for its own slot-boundary work, instead of repeatedly resolving the same
full pid before and after dispatch?

The process-row design permits retaining identity but not a `Process` borrow.
The acceptance bar was neutral `fib`, better message rows, and no change to
process ownership or mailbox behavior.

## Profile

A post-pending-work-cache release profile of `ring:run(1000, 150000)` attributed
2.16% of samples to `ProcessTable::get` and 1.58% to
`ProcessTable::get_mut`. An ordinary receive slot resolved the same full pid at
slot entry, arena or allocation-pressure setup, reduction accounting, and the
waiting result. The interpreter then derived a local key and retained it in
`CurrentProcessSlot` for its own table access.

## Change

The scheduler now derives `LocalPidKey` immediately after dequeuing an
interpreter-backed process. It reuses that value for:

- the slot-entry status, signal-cap, tracing, and rare-work snapshot;
- arena or allocation-pressure setup;
- post-dispatch reduction accounting;
- the common waiting and timed-waiting results; and
- the yield path's entry-cache check and status write.

The same value is passed into `CurrentProcessSlot`; it is no longer derived a
second time while constructing `ProcessBifCtx`.

Only identity crosses dispatch. Every operation still performs a short table
borrow, so table growth may move the by-value process safely. Migration remains
a slot-boundary operation, and the already-enforced invariant that a scheduled
process is resident and local is unchanged. The change does not touch inbox
representation, message or signal ordering, `AwaitMailbox`, or
`AliasTarget::Channel`.

The candidate profile attributed 0.93% to `ProcessTable::get`, 0.18% to
`ProcessTable::get_mut`, and 0.74% to `get_mut_by_local_key`. Sampling took
place on a contended host, so these rows explain direction rather than serving
as the acceptance result.

## Release counters

The table reports five-run means from `perf stat`. Each binary's own boot-only
instruction count is subtracted from its workload. The parent and candidate
binaries returned the same result on every repeat.

| Workload | Parent instructions | Candidate instructions | Change |
| --- | ---: | ---: | ---: |
| `fib:fib(37)` | 3,529,509,399 | 3,529,486,996 | -0.001% |
| `ring:run(1000, 750000)` | 9,272,305,612 | 9,185,367,802 | -0.938% |
| `ping_pong_bench:run(300000)` | 36,551,329,026 | 36,465,272,528 | -0.235% |

Expected results matched: `24157817`, `750`, and `300000`, respectively.

## Correctness checks

The scheduler suite covers slot entry and exit states, reduction yields,
receive parking and timed waits, migration handoff, mailbox ordering,
`AwaitMailbox`, alias-channel replies, process exit, and multi-VM isolation.
The repository gate covers formatting, clippy, rustdoc, layer rules, SDK
consumers, examples, and the Rust-surface lint.

## Verdict

Keep the retained key. It removes repeated full-pid resolution from a coherent
scheduler slot, leaves compute neutral, and improves both message rows. It does
not introduce a second process record or a borrow that can survive table
movement.
