# Performance and scheduling

DREAM's performance characteristics come mostly from two things: which process
home your code runs in, and how much work it does between yields. This guide
covers both, plus the message-shape costs that show up at the Rust/BEAM
boundary, and how to measure any of it honestly.

## The scheduler and reductions

The BEAM keeps thousands of processes responsive by preemption on a budget. A
process is charged *reductions* for the work it does, and when its budget runs
out it yields so others can run. DREAM uses the same mechanism.

This is why fairness is a property of the system rather than of individual
processes: nobody has to remember to yield, because the budget runs out on its
own. For synchronous Rust functions registered with `#[bif]`, DREAM calibrates
reduction costs automatically on live schedulers from observed thread CPU time
and shallow input byte size (no static `cost = ...` annotation is required):

```rust
use dreamvm::bif::{BifCtx, BifRet, BifVal, bif};

#[bif(module = "my_codec", arity = 1)]
fn transform<'call>(ctx: &mut BifCtx<'call>, args: &[BifVal<'call>]) -> BifRet<'call> {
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
single blocking Rust call. When a turn overruns `2 ms`, the scheduler forces an
immediate yield on return, records a slice-overrun event, and emits a fairness
warning when a warm native function routinely exceeds `1 ms`. Work that cannot
stay sub-millisecond should leave the normal scheduler thread: move it to an
async or thread process, mark a typed BIF with
`#[bif(..., typed, schedule = "dirty_cpu" | "dirty_io")]`, or mark a Rustler
NIF with `#[rustler::nif(schedule = "DirtyCpu")]` or `"DirtyIo"`. See
[Environment and suspension](env-and-suspend.md).

## Process home tradeoffs

| Home | Spawn cost | Scales to | If you block |
| --- | --- | --- | --- |
| Async | Cheapest | Many thousands | Stalls a Tokio worker |
| Thread | One OS thread each | Bounded by `thread_ceiling` | Safe, the thread is its own |
| Fiber | Fixed stack | Moderate | Stalls the whole scheduler thread |

- **Async** multiplexes efficiently across cores and is the default for good
  reason. Use it unless something prevents you.
- **Threads** are expensive and deliberately scarce. Reserve them for CPU-heavy
  work and blocking FFI that cannot yield.
- **Fibers** give sequential code with cooperative yielding, but they run on a
  scheduler thread: only `Fiber` methods yield, and anything else that waits
  blocks every process on that thread.

[Process homes](process-homes.md) covers the choice in full.

## What blocking costs

A native function or async task that blocks its thread (a lock, a synchronous
read, or a long computation with no yield) stalls every process sharing that
thread. The damage is not to the blocking process, which finishes on time; it
is to everything else, as tail latency.

If work must block, or takes longer than roughly a millisecond:

1. Move it to a thread or async process (or a `DirtyCpu` / `DirtyIo` NIF), or
2. break it into bounded chunks so the scheduler can interleave other processes between steps.

## Runtime execution and codec fast paths

DREAM compiles hot BEAM functions through its 2-tier Cranelift JIT (and
supports static `.text` AOT via `--codegen aot|aot-only|aot-closed`), uses
compact 61-bit immediate integers and cache-friendly maps in safe Rust, and
accelerates string, JSON, binary, and `zstd` hot paths (`unicode`,
`binary:match`, `jiffy`, and zero-copy sub-binary `zstd` streaming) with
chunked binary scans.

## Message shape

Every message that crosses a process boundary is copied, so shape matters.

- **Immediates** (integers, atoms) are essentially free.
- **Nested terms** (large lists, maps, tuples) need structural copying and
  allocation in the receiver's arena. Cost scales with size.
- **Binaries over 64 bytes** share their backing `Arc<[u8]>`, so moving a large
  payload is cheap. The wrapper and refcount still cost something, just not
  proportionally to the data.

Two practical consequences:

**Batch.** One message carrying a meaningful unit of work beats a thousand
carrying one field each. The per-message overhead (envelope, copy, mailbox)
is paid per message, not per byte. Batching keeps the failure boundary you
wanted while paying that overhead once.

**Do not let mailboxes grow.** A mailbox is unbounded, so a process that
consumes slower than it receives does not fail; it accumulates, using memory
and adding latency until something else breaks. Either make the consumer keep
up or add explicit backpressure. Mailbox depth is the metric to alert on; see
[Observability](observability.md).

## Measuring

DREAM uses Criterion microbenchmarks for internal costs such as codec and
mailbox copying. They are useful for understanding relative costs, and they are
not latency promises for your machine, your payloads, or your workload.

For your own application:

- **Measure the whole boundary** (codec, scheduling, and delivery), not just
  the Rust function body. The function is usually not where the time goes.
- **Write application-shaped load tests** and read tail latency and memory, not
  averages. An average hides exactly the behaviour that matters here.
- **Never benchmark a debug build.** The difference is large enough to invert
  conclusions.

For SDK-level measurement tradeoffs and OTP/OS profiling recipes, see the
[Rust SDK performance reference](../reference/rust-sdk/performance.md) and
[Profiling on DREAM](../reference/operations/profiling.md).

## What to read next

For tuning and profiling a real workload:

- [VM tuning reference](../reference/operations/vm-tuning.md): the `vm.args` flags and
  `dream.toml` settings that affect scheduling, memory, and distribution.
- [Profiling on DREAM](../reference/operations/profiling.md): which OTP profiling modules
  work and how to use them here.

For the decisions upstream of tuning:

- [Process homes](process-homes.md): the choice with the largest performance
  consequence.
- [Environment and suspension](env-and-suspend.md): moving work off the
  scheduler.
- [Observability](observability.md): the signals to watch in production.
