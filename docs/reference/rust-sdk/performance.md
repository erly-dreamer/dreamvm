# Performance at the Rust and BEAM boundary

Choose a boundary for its failure, state, and scheduling semantics first, then
measure it with representative payload shapes, concurrency, and latency
targets. An inline BIF avoids a mailbox hop; a process provides isolation,
state serialization, backpressure, and supervision.

For practical tuning workflows, read the
[performance guide](../../guides/observability-and-debugging/02-profiling-and-tuning.md) and
[Profiling](../operations/profiling.md).

## Boundary cost model

| Boundary shape | Use it when | Costs included in one round trip |
| --- | --- | --- |
| Synchronous `#[bif]` | Short, bounded work belongs inside the calling BEAM process | Argument decode, Rust body, result encode on caller heap |
| Dirty `#[bif(schedule = "dirty_cpu" \| "dirty_io")]` | Bounded CPU-heavy or blocking I/O call must leave the scheduler thread | Owned argument staging, pool handoff, caller trap/resume, result encode |
| Typed import (`#[import]`) or `Node::eval` | Rust calls a BEAM function in an isolated helper process | Argument encode, helper-process spawn/teardown, scheduling, result decode |
| Process import (`#[import(process)]`) or `apply` | Native process enters BEAM under its own pid | Argument encode, same-pid continuation switch, result decode |
| Native process or `TypedGenServer` | Rust owns state, a mailbox, or a supervised lifecycle | Request encode, mailbox copy/share, wakeup, handler decode, reply delivery |

Batching reduces per-message overhead on chatty protocols when failure and
latency requirements allow grouping items into a single request.

## Term ownership and `send_owned`

Use owned codec types that match the wire representation:

- `Bytes` encodes and decodes a BEAM binary (`Vec<u8>` encodes as a proper list
  and requires `#[term(byte_list)]` in derived structs).
- `String` owns a UTF-8 binary; `&str` and `&[u8]` borrow incoming binary bytes
  within a single `dreamvm::codec::raw::TurnDecoder` turn or `#[bif]`
  normal-scheduler call.
- `OwnedTerm` retains an arbitrary detached BEAM value across threads or
  suspensions.

When forwarding an existing `OwnedTerm`, call `send_owned` rather than generic
`send` to skip redundant structural re-traversal while keeping destination
resolution, VM identity checks, mailbox admission, and trace hooks intact. Do
not pre-encode typed structs into `OwnedTerm` manually: ordinary `send` moves
supported owned buffers directly. See
[Terms and the Rust codec](terms-and-codec.md).

## Messages and process homes

Every process call encodes the request, copies or shares its term representation
into the receiver's process heap, wakes the receiver, decodes the request, and
delivers the reply. Immediate values copy in one word; tuples, lists, and maps
allocate words in the receiver's heap; large binaries share underlying byte
storage while transferring term headers. Measure the actual mix of control
messages, nested structures, and binaries used by your workload.

Process homes trade off wakeup, stack, and thread resources:

- `TypedGenServer` runs synchronous `HandleCall`, `handle_cast`, and
  `handle_info` callbacks directly on a VM scheduler as a `RustService` process
  (using Tokio only when a handler opts into `AsyncHandleCall` or
  `TypedCallReply::defer`).
- `ProcessSpec::async_task` runs an async receive loop polled on a DREAM
  scheduler, using Tokio's context for timers and socket I/O.
- `ProcessSpec::thread` dedicates one OS thread bounded by
  `VmConfig::thread_ceiling`.
- `ProcessSpec::fiber` runs sequential code on a fixed-size coroutine stack
  pinned to one VM scheduler thread.

Inspect the [Rust process homes example](../../../examples/03-rust-process-homes/)
and [Choose where native Rust runs](process-homes.md) for home selection rules.

## Calls from Rust into BEAM

- **Isolated calls** (`Node::eval`, plain `#[import]`): spawn a fresh BEAM
  helper process per call with an independent timeout and crash boundary.
  Benchmark the complete helper lifecycle rather than comparing an `eval` round
  trip against an in-process Rust function call.
- **Same-pid calls** (`#[import(process)]`, `AsyncCtx::apply`, `Fiber::apply`,
  `TypedCallReply::import`): run BEAM code under the calling native process's
  own pid, mailbox, and process dictionary without spawning a helper process.
- **Resident services**: when Rust calls stateful BEAM logic at high frequency,
  addressing a long-lived supervised `GenServer` avoids per-call helper setup
  while making state ownership and backpressure explicit. See
  [Calling BEAM functions from Rust](imports.md).

## Dirty BIF pool offload

`#[bif(module = "...", schedule = "dirty_cpu")]` and
`schedule = "dirty_io"` stage owned arguments onto Tokio's blocking pool (or
the VM's bounded four-worker, 64-job fallback pool when running without Tokio)
and park only the calling BEAM process. Pool saturation raises
`error:system_limit` rather than spawning unbounded OS threads.

Because cross-thread staging carries fixed handoff overhead, keep sub-microsecond
operations on the normal scheduler and benchmark inline versus dirty crossover
on release builds with representative payload sizes. Check `CancelToken` at
natural chunk boundaries inside long dirty loops so killed callers stop wasting
worker capacity promptly. For long-lived stateful or streaming work, prefer
`ProcessSpec::async_task` or `ProcessSpec::thread`; see
[Process homes](process-homes.md).

## Running repository benchmarks

Run boundary and throughput benchmarks on a quiet host using release/bench
profiles:

```console
just native-boundary-bench
cargo bench -p dreamvm --bench native_boundary
just perf-throughput
```

- `just native-boundary-bench` (`cargo bench -p dreamvm --bench native_boundary`)
  exercises typed and raw `GenServer`s, async, thread, and fiber homes, `send`
  versus `send_owned`, and same-pid `apply` transitions across small control
  tuples and 64 KiB `Bytes` payloads.
- `just perf-throughput` compares BEAM compute and process workloads against
  the `mise.toml`-pinned OTP release.

When recording application boundary measurements, capture the release profile,
Rust and OTP versions, CPU and scheduler count, exact payload shapes, warmup
policy, concurrency, and both median and tail latency percentiles.
