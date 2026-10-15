# Scheduler child-request drain workloads

The drain captures its cleanup sender and shutdown gate on the first dequeued
request, then reuses that capture through the batch. Empty and cutoff drains
capture neither owner. Accepted children retain their original escaping owners;
FIFO, admission, startup cancellation and unreleased-drive requeue are unchanged.

Run the owning normal-library workload with `cargo bench -p dreamvm-sched
--features child-request-bench --bench child_request_drain`. Set the
`DREAM_CHILD_WORK`, `DREAM_CHILD_CASE`, `DREAM_CHILD_BATCH`, `DREAM_CHILD_TOTAL`
and `DREAM_CHILD_CPUS` environment variables from the
[fixed inputs](sched-child-request-lazy-sender-inputs-2026-10-15.json).
Timing requires an ordinary release library without test configuration or
optional observers and the [quiet-host procedure](../quiet-host-measurement.md).

One or four pinned SchedulerSet workers share the actual VM registries and
retain their own child lanes. Every Store is claimed and destroyed on its final
thread. Ready/done barriers keep all homes alive through validation. Cutoff
uses a real retained off-VM send. Accepted, rejected and abandoned child plans
check factory order, receipts, exact destructor counts and restored resident
counts. Complete-slot controls reject interpreter exceptions; compute controls
execute the committed `jit_tailchain.beam` and verify its result.

Four workers divide the aggregate fixed work. Whole-command counters include
VM setup, plans, validation and cleanup; they measure neither isolated owner
operations nor application throughput. Compare populated controls as well as
empty drains: lazy admission adds a per-request check. Runtime footprint needs
its own evidence; a smaller executable does not establish a memory saving.
