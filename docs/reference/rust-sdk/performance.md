# Performance at the Rust and BEAM boundary

Choose a boundary for its behavior first, then measure it with the payload,
concurrency, and latency target your application will use. An inline call avoids
a mailbox round trip. A process adds isolation, state, supervision, and
backpressure. The right choice depends more on those semantics and the work done
per call than on a repository-wide ratio.

This guide covers the costs a DREAM application can control. Run benchmarks on
your own target hardware, because absolute numbers change as the VM evolves;
see [Performance and scheduling](../../guides/performance.md) and
[Profiling](../operations/profiling.md) for measurement workflows.

## Choose the boundary

| Shape | Use it when | Cost to include in a measurement |
| --- | --- | --- |
| Synchronous BIF | Small, bounded work belongs to the calling BEAM process | Argument decode, Rust work, result encode |
| Trapping or dirty BIF | One call needs asynchronous, blocking, or CPU-heavy work | Codec work, pool handoff, cancellation checks, result delivery |
| Typed import or `Node::eval` | Rust calls a BEAM function and awaits one result | Argument and result conversion, helper-process lifecycle, scheduling |
| Native process or typed service | Rust owns state, a mailbox, or a supervised lifecycle | Message encode, mailbox copy, scheduling, receive decode, reply path |

Do not replace a process with an inline call merely to remove a hop. A process
may be the feature: it provides a failure boundary, serializes state, admits or
rejects work, and participates in supervision. Conversely, a stateless helper
does not become easier to operate because it has acquired a mailbox.

Batching can help a chatty protocol when it preserves the required failure and
latency behavior. Prefer a request that carries a useful unit of work over many
requests that each move one field, byte, or counter.

For the authoring APIs and exact reduction-cost syntax, start with [Writing
native functions](native-functions.md).

## Inline work

A synchronous BIF runs on the calling process's scheduler thread. Keep it
bounded. It must not wait on a condition variable, perform a blocking system
call, call `Handle::block_on`, or run an unbounded loop.

Use owned codec values at the native boundary:

- `Bytes` represents a binary. `Vec<u8>` has list wire semantics; derived
  fields require `#[term(byte_list)]` to acknowledge that choice.
- `String` owns a UTF-8 binary.
- `OwnedTerm` retains a value whose application shape is not known. It supports
  encoding and direct owned sends, but is not a generic typed decoding target.

The destination scheduler installs encoding recipes and decodes replies under
bounded work. Moving an owned source avoids an application-side clone, but
encoding and destination installation may still allocate or copy. Measure the
complete call or message path with the actual payload and concurrency.

See [Terms and the codec](terms-and-codec.md) for the complete ownership and
wire-shape contract.

## Messages and process homes

Every process boundary includes more than the Rust handler body. A call normally
encodes the request, copies or shares its term representation into the receiver,
schedules the receiver, decodes the request, encodes the reply, and performs the
same delivery work in the other direction. Monitors, timeouts, name resolution,
and cross-node distribution can add more work.

Message shape matters. Immediate values are cheap to copy. Tuples, lists, and
maps require storage in the receiver's selected process heap. Binaries may
share byte backing while their term owners still move through admission and
delivery. Measure the actual mix of small control messages, nested terms, and
binaries used by the application on the selected runtime.

Choose a process home from its scheduling needs:

- `TypedGenServer` is the usual choice for callback-shaped state and typed
  request/reply services. It runs as a Tokio host task.
- `ProcessSpec::async_task` fits async Rust libraries and I/O.
- `ProcessSpec::thread` fits blocking or thread-affine libraries. Each live
  process owns an OS thread, and `VmConfig::thread_ceiling` bounds admission.
- `ProcessSpec::fiber` fits a sequential mailbox loop that benefits from
  blocking-looking control flow. Fibers run on a VM scheduler, are pinned to
  one scheduler thread, use a fixed stack, and remain experimental.

The homes have different wakeup, stack, and scheduling costs. There is no
single ranking that selects the right home for an application. Use the
[`process-homes` example](../../../examples/process-homes) to understand their
behavior, then measure the homes whose scheduling contracts fit the work.

The native-boundary benchmark sends one protocol through raw and typed
gen_servers and the async, thread, and fiber homes:

```console
just native-boundary-bench
```

It reports two request shapes. `control` is a small tagged tuple containing a
named map. `copied_binary_64k` carries a 64 KiB binary as `Bytes`. Cloning the
typed protocol and encoding or decoding its binary copies bytes into owned
buffers. The codec rows run selected recipe publication and bounded request
decoding followed by reply encoding and decoding without a VM. The full
rows use eight concurrent caller tasks against one resident service in a
single-scheduler VM with a four-worker Tokio runtime. Each Criterion sample
creates and joins those caller tasks once, then amortizes that setup across its
calls. Each service gets a fresh VM so an idle fiber or host task cannot affect
another row.

The raw gen_server is a favorable ETF baseline: its callback returns the
request term by value without decoding it or constructing a new reply. The row
still includes conversion into and out of the ETF callback. ETF owns binary
bytes in a `Vec<u8>`, while the typed path can retain DREAM's shared binary
backing. Choose the raw API when the callback needs ETF values; it is not a
zero-conversion version of the typed API.

The same benchmark includes `native_boundary_retained_send`. It compares
generic `send(owned_term)` with `send_owned(owned_term)` for a small value, a
1,024-element list, and a shared 64 KiB binary. Both rows clone the same
detached template. The direct row removes the generic path's redundant detach
and structural traversal; it does not bypass destination resolution, VM
identity admission, bounded ingress, mailbox delivery, or scheduling. A
receiver-side barrier drains every sample outside its timed interval.

Use `send_owned` when the application already has an `OwnedTerm`. Do not
encode a typed value early merely to select this method: ordinary `send`
retains the clearer typed boundary and its owned encoder can move supported
buffers directly.

Boot, process spawn, smoke calls, and shutdown are outside the timed sections.
The full rows include the public `ProcessHandle::call` path: codec work,
mailbox delivery, scheduling, alias routing, and reply decoding. This means the
codec-only and full-service estimates do not isolate `Node` overhead by simple
subtraction: the full rows use eight concurrent callers and include task setup
and two scheduler crossings. They do show whether codec work is material beside
the complete boundary. The thread handler performs no blocking work; its row
is the message-boundary floor, not a model of a blocking library.
`TypedGenServer` is the callback-shaped service comparison rather than another
`ProcessSpec` home.

Criterion builds the optimized bench profile and reports aggregate time and
throughput. It does not report per-request tail latency, memory use, startup,
distribution, or an equivalent C BEAM service. Run an application-shaped load
test for those questions. Do not use debug-build timings or turn these rows
into universal home rankings. See
[Performance and scheduling](../../guides/performance.md) for workload
measurement guidance.

The `native_boundary_same_pid_apply` group measures loaded BEAM calls from
`AsyncCtx`, `ThreadCtx` and `Fiber`. Each result is returned as an `OwnedTerm`, decoded,
and checked against the original process pid. The thread row also checks that
Rust resumes on its original OS thread; Fiber checks its original scheduler
thread. First-operation processes acknowledge readiness through an empty
receive, then wait for the existing sample command sent after spawn returns.
Readiness and command waiting remain outside timing. `first_in_process_mfa` measures the
first apply in a newly spawned native process; it is not a VM-cold measurement.
`warm_mfa` reuses one native process after an untimed apply. The
`warm_send_receive` operation sends one compound message to self, consumes it
through a loaded BEAM selective receive, and decodes and checks the owned
result. Only one message is outstanding, and each sample checks for an empty
mailbox afterwards.

All three rows include complete apply, result decoding, and result checks in
the reported duration. The queued row includes send and BEAM receive as well.
VM boot, fixture loading, native process spawn, sample-command handoff,
post-sample empty-mailbox checks, and process shutdown are outside timing.
The bounded Rust control channel carries sample sizes only; logical messages
use the ordinary resident mailbox. Setup uses isolated `Node::eval` to preload
and check the committed fixtures, and does not count that helper process as a
same-pid call. These rows measure a small local boundary, not substantial BEAM
or linked Rust handler work, garbage collection, tail latency, or scaling.

The `native_boundary_service_apply` group covers typed and raw services.
These rows include an incoming public host call, the service's same-pid BEAM
apply, owned-result checks, and reply encoding, delivery and decoding.
`first_in_service_mfa` starts a fresh service outside timing and measures its
first apply; the VM and code are already warm. `warm_mfa` reuses a service after
an untimed operation. `warm_send_receive` also queues and consumes one compound
self-message. Each result proves the original service pid. An untimed BEAM
queue-length probe verifies that the sample leaves no unread mail.

`warm_caller_owned_call` uses `TypedCallReply::call` or raw `CallReply::call`
to issue an ordinary `gen_server:call/3` under the service's pid. The separate
reply target reports the actual caller it observes, rather than echoing a pid
supplied in the request. This row includes the incoming host-call envelope,
name lookup, caller-owned request encoding, BEAM reply waiting, typed result
decoding, and the outgoing host reply. Committed OTP dependencies are admitted
explicitly during setup. Only one operation is outstanding. Services stop with
a reply and are awaited outside timing, preventing accumulation between first
operation samples. Other groups keep their empty-code configuration.

`just gate` runs Criterion's one-iteration test mode to verify every row's
codec shape, service lifecycle, call path, and same-pid observations. It does
not use those debug-build smoke timings as measurements.

## Mixed-language progress and scheduler counts

`native_boundary_mixed_c4` runs four independent callers against Async,
Thread, Fiber, and typed service homes, with one operation outstanding per
caller. Each complete incoming host call queues a compound self-message,
applies BEAM work under the original pid, runs a separate BEAM sibling,
retains the consumed payload across a forced collection, and checks the
sequence, checksum and both work results before replying. Thread and Fiber
also check that Rust resumes on the original OS thread.

Rows configure one or four schedulers. Untimed warm operations print the
actual caller and sibling scheduler IDs; the configured count alone does not
prove placement or balanced work. The timed interval includes public call
encoding, delivery, handler work, same-pid apply, result checks, reply decoding,
and creation and joining of the four caller tasks per sample. Each caller
waits for its reply before issuing another request. Fixture admission, process
and sibling startup, warm placement probes, post-sample empty-mailbox probes,
and monitored sibling and original-process teardown remain outside timing.

These are complete-operation mean and throughput observations with bounded
load. They do not qualify latency tails, fairness under saturation, larger
scheduler counts, or universal home rankings. The committed companion fixture
has an independent pinned-OTP control; it leaves the retained workload fixture
bytes unchanged.

## Idle native population states

The private `native_population` example exercises a bounded receiving
population through the public SDK. Rust-only mode admits no application code;
`--mixed` first applies the committed identity function in half the original
processes, then parks all processes at receive. Run it on a quiet host with an
external measurement controller, rather than treating its state checks as
performance results:

```console
cargo run --release -p dreamvm --example native_population -- --count 10000
cargo run --release -p dreamvm --example native_population -- --count 100000 --mixed
```

At `baseline`, the receiving population, and `reclaimed_live_vm`, the child
flushes a marker and waits for one stdin line. This lets the controller sample
RSS/PSS before releasing each phase. The program verifies the original pids,
empty mailboxes, Rust capture drops, restoration of baseline live-process and
occupied heap totals after population exit, and drained VM shutdown. Host
readiness channels and process-handle storage are released before the relevant
snapshots.

These are idle population and post-peak states, not active throughput or an
allocation decomposition. Public `MemoryStats` excludes Rust allocations,
allocator metadata and binary backing. External RSS/PSS includes retained
VM directory capacity, host/runtime storage and allocator behavior; this
embedded consumer does not install or attribute the CLI's allocator provider.
The small tests exercise the same lifecycle without taking measurements.

## Calls from Rust into BEAM

`Node::eval` runs the target MFA in a fresh BEAM helper process. The helper owns
its reductions, mailbox, and failure boundary. Generated typed imports invoked
through an application-facing `Node` use the same isolated model and add
generated argument and result conversion. Plain imports use the declared name
for the timeout-bounded async wrapper and add an explicit `_blocking` wrapper
for synchronous callers. The blocking wrapper runs directly on an ordinary OS
thread or Tokio blocking-pool thread. A direct multi-thread Tokio call enters
`block_in_place`; a current-thread runtime or DREAM scheduler/fiber rejects it.
Prefer the async or fiber wrapper in those execution contexts so the calling
task or process can make progress independently.

A native process can instead use `AsyncCtx::apply`, `ThreadCtx::apply` or
`Fiber::apply` to enter BEAM as its own pid. Typed and raw services use an owned
callback action to suspend and resume their original state.
The applied function shares its mailbox and dictionary, and returns an
`OwnedTerm` to the original Rust body. This has different state and failure
semantics from isolated eval; the same-pid benchmark above measures that
resident transition separately.

For performance work:

- Include the isolated helper lifecycle in the measurement. Do not compare an
  eval round trip with a local Rust function and call the difference a codec
  cost.
- When Rust code already runs inside a native process (`AsyncCtx`, `ThreadCtx`,
  `Fiber`, or a service callback), `#[import(process)]` runs the BEAM function
  under the caller's own pid without spawning a helper process. Plain `#[import]`
  and `#[import(process)]` have different failure and state-isolation semantics,
  so choose based on ownership first and measure both when comparing costs.

For a fixed, frequently called protocol with state, a resident BEAM or Rust
service may be a better model than creating an eval helper for every operation.
That is a design change, not a free optimization: the resident service also
changes state ownership, failure isolation, and supervision.

These benchmarks exercise the current eval path and a BEAM gen-server path
independently:

```console
cargo bench -p dreamvm --bench eval_roundtrip
cargo bench -p dreamvm --bench gen_server_ping_pong
```

They are useful regression instruments. They do not compare identical
application semantics, and neither measures a typed native service. See
[Calling BEAM functions from Rust](imports.md) for the current import modes.

## Offload work that cannot stay on a scheduler

A dirty BIF created with `schedule = "dirty_cpu"` or `"dirty_io"` uses owned
arguments and accepts a `CancelToken`. Under a scheduler slot it always hands
work to another thread and returns a trap so the BEAM process can yield. Tokio
runtimes use their blocking pool; a scheduler without a Tokio handle uses the
VM's bounded four-worker fallback and a 64-job queue. Saturation raises
`error:system_limit` rather than growing the host-thread population. The
handoff has a fixed cost, so it is a poor trade for tiny work even when it is
required for responsiveness at larger sizes.

Check cancellation at natural chunk boundaries. Checking on every primitive
operation may cost more than the useful work; checking only after a multi-second
operation makes cancellation decorative. Measure both cancellation cadence and
tail latency under load.

Measure inline versus offloaded `#[bif(typed, schedule = "dirty_cpu" | "dirty_io")]`
crossover on a representative application workload with release builds. The
crossover point depends on the target CPU, Tokio runtime configuration, and
payload size rather than a single universal byte or iteration threshold.

Only a direct wrapper call outside a scheduler slot runs the dirty body
synchronously; that path has no scheduler that could resume a trap. Attributed
calls trap in current-thread and no-runtime VM drives as well as in the
multithreaded runtime. Dirty work still consumes a worker until it completes or
cooperatively observes cancellation. For long-lived async or blocking work, an
async or thread process home is often clearer than repeated dirty BIF calls.

See [Environment and suspension](env-and-suspend.md) for traps, cancellation,
and the scheduler-safety rules.

## Measure an application boundary

Start with the question the application needs answered: request latency,
throughput at a concurrency target, scheduler responsiveness, memory per
process, or tail latency during cancellation and failure. A useful boundary
benchmark records at least:

- release profile, DREAM version, Rust toolchain, OTP version, CPU, and
  scheduler count;
- the exact request and reply shapes, including representative binary sizes;
- warmup policy and whether VM boot or application startup is included;
- concurrency, mailbox depth, timeout, and process home;
- median and a tail percentile for latency-sensitive work; and
- allocation or copy counts when the proposed change is about ownership.

Keep setup outside the timed section unless startup is the subject. Exercise
the public `dreamvm` facade and the same runtime profile used in
production. Run before and after cases interleaved on a quiet host; a single
Criterion estimate or one `perf` sample is not enough to distinguish a small
change from host noise.

For a VM-wide comparison against the `mise.toml`-pinned OTP, start with:

```console
just perf-throughput
```

That script is a diagnostic suite for BEAM compute and process rows, not a Rust
interop workload. See [Performance and scheduling](../../guides/performance.md)
and [Profiling](../operations/profiling.md) for workload measurement and OS
profiling guidance, and add an application-shaped benchmark when a generic rig
omits the boundary being changed.
