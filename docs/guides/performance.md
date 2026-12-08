# Performance and scheduling

DREAM's performance characteristics come mostly from two choices: which process
home your code runs in, and how much work it does between yields. This guide
covers both, plus the message-shape costs that appear at the Rust/BEAM
boundary and how to measure them accurately.

## The scheduler and reductions

The BEAM keeps thousands of processes responsive by preempting them on a
budget. A process is charged *reductions* for the work it does, and when its
budget runs out it yields so other processes run. DREAM uses the same model.

Because the budget runs out automatically, fairness is a property of the system
rather than of individual loops. For synchronous Rust functions registered with
`#[bif]`, DREAM calibrates reduction costs automatically on live schedulers
from observed thread CPU time and shallow input byte size:

```rust
use dreamvm::bif::{BifEnv, BifRet, BifVal, bif};

#[bif(raw, module = "my_codec", arity = 1)]
fn transform<'call>(ctx: &mut BifEnv<'_, 'call>, args: &[BifVal<'call>]) -> BifRet<'call> {
    // Optional: when output or internal work grows faster than input size
    // (for example, decompressing a small header into a large payload),
    // report the extra work explicitly:
    ctx.charge_bytes(4096);
    BifRet::ok(args[0])
}
```

In deterministic simulation (`dreamvm test --sim`), host clocks are never read;
each synchronous `#[bif]` call charges `1` reduction plus any explicit
`ctx.charge_bytes`, `ctx.charge_items`, or `ctx.charge_work` calls so schedules
stay bit-for-bit reproducible across machines.

Reduction accounting keeps loops cooperative *between* calls, not inside a
single blocking Rust call. A call that measures slow bills a correspondingly
larger cost, up to a whole slice, so its process yields sooner. When a turn
overruns `2 ms`, the scheduler records a slice-overrun event without billing
extra reductions, and emits a fairness warning when a warm native function
routinely exceeds `1 ms`. Work that cannot stay sub-millisecond belongs off the
normal scheduler thread: use an `Async` process home for non-blocking async
I/O that awaits and yields, or move
synchronous blocking CPU or syscall work to a `Thread` process home, a blocking
pool, a `#[bif(..., schedule = "dirty_cpu" | "dirty_io")]` function, or
a `#[rustler::nif(schedule = "DirtyCpu" | "DirtyIo")]` NIF. See
[Process homes](process-homes.md).

## Process home tradeoffs

| Home | Spawn cost | Scales to | If you block |
| --- | --- | --- | --- |
| Async | Cheapest | Many thousands | Stalls a DREAM scheduler thread |
| Thread | One OS thread each | Bounded by `thread_ceiling` | Safe, the thread is its own |
| Fiber | Fixed stack | Moderate | Stalls the whole scheduler thread |

- **Async** multiplexes efficiently across cores and is the default choice for
  I/O and stateful actors.
- **Threads** carry an OS stack and context-switch cost, so reserve them for
  CPU-heavy work and blocking FFI that cannot yield.
- **Fibers** give sequential code with cooperative yielding on a scheduler
  thread: only `Fiber` methods yield, and blocking calls stall every process on
  that scheduler.

See [Process homes](process-homes.md) and the
[process homes example](../../examples/03-rust-process-homes/README.md) for a
runnable comparison.

## What blocking costs

A native function or async task that blocks its thread (a lock, a synchronous
read, or a long computation with no yield) stalls every process sharing that
thread. The blocking process finishes on time, while unrelated processes pay
the cost as tail latency.

If work blocks synchronously or runs longer than roughly a millisecond:

1. Move async I/O that awaits and yields to an `Async` process home, and route
   synchronous blocking CPU or syscall work to a `Thread` process home, a
   blocking pool, or a `dirty_cpu` / `dirty_io` typed BIF or Rustler NIF, or
2. break CPU work into bounded chunks so the scheduler interleaves other
   processes between steps.

## Runtime execution and codec fast paths

DREAM compiles hot BEAM functions through its 2-tier Cranelift JIT (and
supports static `.text` AOT via `--codegen aot|aot-only|aot-closed`), uses
compact 61-bit immediate integers and cache-friendly maps in safe Rust, and
accelerates string, JSON, binary, and `zstd` hot paths (`unicode`,
`binary:match`, `jiffy`, and zero-copy sub-binary `zstd` streaming) with
chunked binary scans.

## Message shape and batching

Every message crossing a process boundary is copied, so shape matters:

- **Immediates** (integers, atoms) are cheap to copy.
- **Nested terms** (large lists, maps, tuples) require structural copying and
  allocation in the receiver's heap.
- **Binaries over 64 bytes** share one reference-counted backing buffer, so a
  same-node send can share binary backing without copying the payload.

Because per-message overhead (envelope, scheduling, mailbox lock) is paid once
per send rather than per element, batch related updates into one message
instead of sending thousands of tiny messages:

```rust
# use dreamvm::prelude::*;
# #[derive(Encode)] struct Metric { latency_us: u64 }
# #[derive(Encode)] struct RecordMetric { item: Metric }
# #[derive(Encode)] struct RecordMetricBatch { items: Vec<Metric> }
// High per-message overhead: 1,000 mailbox round-trips.
async fn send_one_by_one(
    worker: &ProcessHandle,
    items: Vec<Metric>,
) -> Result<(), Box<dyn std::error::Error>> {
    for item in items {
        worker.cast(RecordMetric { item }).await?;
    }
    Ok(())
}

// Lower overhead: 1 mailbox send carrying the batch.
async fn send_batched(
    worker: &ProcessHandle,
    items: Vec<Metric>,
) -> Result<(), Box<dyn std::error::Error>> {
    worker.cast(RecordMetricBatch { items }).await?;
    Ok(())
}
# fn main() {}
```

When a batched handler performs blocking CPU or I/O work that cannot finish
within a millisecond, route it to a `Thread` process home or a
`schedule = "dirty_cpu"` / `"dirty_io"` typed BIF so normal scheduler threads
stay responsive.

Mailboxes are unbounded: a consumer that runs slower than its producers
accumulates queued messages and memory instead of failing immediately. Add
explicit backpressure (such as synchronous `call` admission or bounded worker
pools) and alert on mailbox depth; see [Observability](observability.md).

## Measuring

DREAM uses Criterion microbenchmarks for internal costs such as codec and
mailbox copying. They show relative costs, not latency guarantees for your
machine or payloads.

When benchmarking your own application:

- **Measure the whole boundary** (codec, scheduling, and delivery), not just
  the Rust function body.
- **Write application-shaped load tests** and read tail latency (`p95`/`p99`)
  and memory rather than averages.
- **Benchmark release builds.** Debug builds distort interpreter, codec, and
  JIT ratios enough to invert conclusions.

For SDK-level measurement tradeoffs and OTP/OS profiling recipes, see the
[Rust SDK performance reference](../reference/rust-sdk/performance.md) and
[Profiling on DREAM](../reference/operations/profiling.md).

## What to read next

- [VM tuning reference](../reference/operations/vm-tuning.md): `vm.args` flags
  and `dreamvm.toml` settings for scheduling, memory, and distribution.
- [Profiling on DREAM](../reference/operations/profiling.md): OTP profiling
  modules (`tprof`, `cprof`, `eprof`, `fprof`) and Linux `perf`.
- [Process homes](process-homes.md) and
  [Process homes SDK reference](../reference/rust-sdk/process-homes.md):
  choosing where code runs and keeping scheduler threads non-blocking.
- [Observability](observability.md): monitoring mailbox depth, wait profiles,
  and memory in production.
