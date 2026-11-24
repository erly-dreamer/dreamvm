# Rejected performance changes

Rejected performance experiments are recorded here so nobody repeats an
experiment without knowing its measured result against current code. Ideas not
yet tried belong in [investigate later](../investigate-later.md); adopted
changes belong in [performance status](../status.md) and their owning reports.
Historical pre-Wave-6 per-crate rejection ledgers (`dreamvm-alloc.md`,
`dreamvm-interp.md`, `dreamvm-sched.md`, etc.) are retained in Git history.

## Rules

- **Self-contained.** An entry states the change, workload, replay command, relevant
  settings, useful numbers, and limits concisely. Raw session captures stay in a
  working directory outside the repository; permanent sidecars are not required.
  Review the entry for host paths, identifiers, and incidental environment
  details before committing.
- **Verified before recording.** Record only a result measured against the
  current `dreamvm-core-*` code at the time of recording. An older rejection found
  in historical logs is a lead, not a current ledger entry: re-measure it against
  the current code first, or queue it in
  [investigate later](../investigate-later.md) with its prior numbers marked
  unverified.

## Entry format

Each entry is a `##` heading naming the idea, then:

- **Idea:** one or two sentences, and where in the code it applies.
- **Verdict:** one of `slower`, `not worth its complexity`, `inconclusive`, or
  `superseded`.
- **Evidence:** the date, baseline, workload or bench and replay settings
  (pinning, repetitions, interleaving), and medians as deltas against the
  baseline.
- **Source:** describe the changed mechanism or inline a short sketch. Retain
  useful rejected source in normal Git history rather than backup branches;
  do not put commit hashes in durable source descriptions.
- **Reopen when:** the condition that would change the answer.

Verdicts follow [performance](../../stewardship/performance.md): a candidate is
judged against the code it would replace, not against a fixed percentage.

## Active `dreamvm-core-*` ledger

Record future rejected `dreamvm-core-*` candidates in per-crate files beside
this index (`dreamvm-core-word.md`, `dreamvm-core-heap.md`,
`dreamvm-core-bif.md`, `dreamvm-core-code.md`, `dreamvm-core-actor.md`,
`dreamvm-core-exec.md`, `dreamvm-core-jit.md`) as experiments are evaluated.
