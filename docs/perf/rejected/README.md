# Rejected performance changes

One file per crate, named after the crate (`dreamvm-alloc.md`), records
performance changes that were tried and not adopted, so nobody repeats an
experiment without knowing its result. Ideas not yet tried belong in
[investigate later](../investigate-later.md); adopted changes belong in
[performance status](../status.md) and their owning reports. A lever investigated over many steps
keeps its explanation in [experiments](../experiments/README.md); its entry here
carries the verdict and links to it.

A change that spans crates goes in the file of the crate that owns the
mechanism it changes.

## Rules

- **Self-contained.** An entry states the change, workload, replay command, relevant
  settings, useful numbers, and limits concisely. Link to an existing summary
  rather than duplicating a long explanation. Raw session captures stay in a
  working directory outside the repository; permanent sidecars are not required.
  Review the entry for host paths, identifiers, and incidental environment
  details before committing.
- **Verified before recording.** Record only a result measured against the
  current code at the time of recording, by whoever is deciding the change.
  A rejection found in older documents is a lead, not a ledger entry:
  re-measure it against the current code first, or queue it in
  [investigate later](../investigate-later.md) with its description and
  prior numbers marked unverified.

## Entry format

Each entry is a `##` heading naming the idea, then:

- **Idea:** one or two sentences, and where in the code it applies.
- **Verdict:** one of
  - `slower`: a matched comparison measured a regression;
  - `not worth its complexity`: a real but small gain that does not pay for
    the code it adds;
  - `inconclusive`: the difference was inside the measurement noise;
  - `superseded`: the code it targeted has changed so it no longer applies,
    confirmed by reading the current code.
- **Evidence:** the date, what the baseline was, the workload or bench and
  how it was run (pinning, repetitions, interleaving), the host class, and the
  medians as deltas against the baseline.
- **Source:** describe the changed mechanism or inline a short diff or sketch.
  Retain useful rejected source in normal Git history rather than creating
  backup branches or evidence tags. Exact frozen identities belong in a dated
  run when needed; do not put commit hashes in durable source descriptions.
- **Reopen when:** the condition that would change the answer.

Verdicts follow [performance](../../stewardship/performance.md): a candidate
is judged against the code it would replace, not against a fixed percentage.

## Rejected changes by crate

- [`dreamvm-alloc`](dreamvm-alloc.md)
- [`dreamvm-bif-inet`](dreamvm-bif-inet.md)
- [`dreamvm-distribution`](dreamvm-distribution.md)
- [`dreamvm-etf`](dreamvm-etf.md)
- [`dreamvm-ets`](dreamvm-ets.md)
- [`dreamvm-host-runtime`](dreamvm-host-runtime.md)
- [`dreamvm-interp`](dreamvm-interp.md)
- [`dreamvm-jit-cranelift`](dreamvm-jit-cranelift.md)
- [`dreamvm-messaging`](dreamvm-messaging.md)
- [`dreamvm-node-substrate`](dreamvm-node-substrate.md)
- [`dreamvm-process`](dreamvm-process.md)
- [`dreamvm-resources`](dreamvm-resources.md)
- [`dreamvm-sched`](dreamvm-sched.md)
- [`dreamvm-term`](dreamvm-term.md)
- [`dreamvm-timer`](dreamvm-timer.md)
- [`dreamvm-trace`](dreamvm-trace.md)
