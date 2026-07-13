# Parked performance branches

`main` describes the shipped implementation. This file lists unmerged
performance branches that still contain useful code. Remove a branch from the
list when it merges or no longer warrants retention.

- `lane/yield-state-pooling`: rejected thread-local pooling experiment for
  typed-recursion yield buffers. Instruction counts increased across the
  measured rows, and the allocation attributed to buffer traffic was actually
  `Arc<[NativeRecursionSite]>` reference-count churn. The branch remains useful
  as a starting point for a leaner experiment. See
  [the measured result](runs/yield-state-pooling-2026-07-09.md) and the R1b
  follow-up in [the backlog](../process/backlog.md).
