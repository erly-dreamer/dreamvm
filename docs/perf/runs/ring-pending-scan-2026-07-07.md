# Ring pending-scan A/B, 2026-07-07

## Question

The full throughput oracle had `ring` as the largest remaining row after the
JIT header and static `erlang:++/2` call_ext wins. A fresh frame-pointer
profile of an amplified `ring:run/2` workload showed two scheduler slot
drains collecting every live pid and re-looking each one up on every slot:

- `serve_parked_check_process_code_requests`
- `resume_completed_traps`

Pending introspection and async-BIF trap completions are rare on this
workload. The hypothesis was that scanning process values directly and
cloning only matching pids would cut the no-op scheduler drain cost without
changing behavior.

## Setup

Host conditions are the normal campaign conditions: powersave governor and
unavoidable shared-host background load. The A/B is therefore comparative,
not an absolute quiet-host measurement.

Both binaries were release builds with frame pointers enabled for profile
attribution:

```bash
RUSTFLAGS='-Cforce-frame-pointers=yes' cargo build --release -p dreamvm-cli
```

Baseline binary:

```text
/tmp/dreamvm-ring-front-before
```

After binary:

```text
/tmp/dreamvm-ring-scans-after
```

Workload:

```bash
run crates/dreamvm-test-fixtures/fixtures/ring.beam ring:run/2 1000 50000
```

The workload prints `50`, matching the fixture's expected token count.

## Result

Focused release A/B:

```text
Benchmark 1: /tmp/dreamvm-ring-front-before run crates/dreamvm-test-fixtures/fixtures/ring.beam ring:run/2 1000 50000
  Time (mean +- sigma):      1.562 s +-  0.146 s
  Range (min ... max):       1.493 s ... 1.974 s    10 runs

Benchmark 2: /tmp/dreamvm-ring-scans-after run crates/dreamvm-test-fixtures/fixtures/ring.beam ring:run/2 1000 50000
  Time (mean +- sigma):     259.5 ms +-  17.5 ms
  Range (min ... max):     244.2 ms ... 305.2 ms    10 runs

Summary
  /tmp/dreamvm-ring-scans-after ... ran
    6.02 +- 0.69 times faster than /tmp/dreamvm-ring-front-before ...
```

The patch keeps ordering equivalent to the prior `iter_pids` pass, because
both paths iterate the same local process map order. The difference is that
the steady-state no-op path no longer clones every pid and performs a second
table lookup for each one.

Full throughput oracle after rebuilding a normal release binary:

```text
REPS=5 WARMUP=1 scripts/perf-throughput.sh

workload    | D-cmp ms | C-cmp ms | ratio
------------+----------+----------+------
ring        |    12.45 |     1.69 |  7.38
callext_bif |   892.58 |    32.50 | 27.46
```

All covered workloads matched OTP. The `ring` row moved out of the top slot;
the next highest current row is `callext_bif`, which needs a fresh profile
after the static-BIF fast path.

## Rejected Side Experiment

The first hypothesis was that `enqueue_front` rebuilding priority lanes was
responsible for the hot `Vec::from_iter` frame. An owner-only front-stack
prototype with focused queue tests was neutral on `ring(1000,50000)` and
noisy on a shorter script-sized run. It was not kept. The debuginfo-guided
profile then mapped the hot frames to the parked introspection and trap drain
call sites instead.

## Post-Fix Profile

After the patch, the old all-pid collect stacks are gone. The remaining top
frames are the direct value scans themselves:

- `ProcessTable::pids_with_pending_introspect`
- `ProcessTable::pids_with_pending_traps`
- `ProcessTable::pids_with_spawn_intents`

That suggests a follow-on pending-work index or counter could remove the scan
entirely on no-op slots. That is a larger scheduler/process-table state
change and needs a mutation-site audit, because traps, introspection, and
spawn intents can be installed or cleared through several paths.

## v0.8 Conflict Check

Clear. The change is internal to `dreamvm-process` and `dreamvm-sched`.
It does not freeze the public `Term` representation, touch `#[bif]`
fast-entry codegen, expand `ProcessBifCtx`, or commit to a new `BifReturn`
shape. It also keeps the current scan-based truth source, so it does not
introduce new state coherence obligations for the native-boundary work.
