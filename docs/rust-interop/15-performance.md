# Performance at the Rust and BEAM boundary

Choose a boundary for its behavior first, then measure it with the payload,
concurrency, and latency target your application will use. An inline call avoids
a mailbox round trip. A process adds isolation, state, supervision, and
backpressure. The right choice depends more on those semantics and the work done
per call than on a repository-wide ratio.

This guide covers the costs a DREAM application can control. Current VM-wide
performance results and the comparison with OTP live in
[the performance notebook](../perf/README.md); they change too often to copy
into an API guide.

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
native functions](19-native-functions.md).

## Inline work

A synchronous BIF runs on the calling process's scheduler thread. Keep it
bounded. It must not wait on a condition variable, perform a blocking system
call, call `Handle::block_on`, or run an unbounded loop.

Borrowed codec values are useful here. `DecodeRef` can expose a byte-aligned
binary as `&[u8]` or valid UTF-8 as `&str` without allocating or copying the
payload. The borrow ends with the activation and cannot move into a trap,
offloaded closure, or another process.

Use an owned type when work crosses that boundary:

- `Bytes` represents an owned BEAM binary. `ByteList` is the explicit boundary
  type for a list of byte integers; `Vec<u8>` has the same list wire shape in
  generic codec use.
- `String` owns a UTF-8 binary; `&str` borrows one.
- `OwnedTerm` detaches a term whose application shape is not known.
- Owned encoding paths can move buffers instead of cloning them. Derived
  protocol types use `Encode::encode_owned` where the surrounding API accepts
  ownership.

The conversion benchmark checks the allocation contract as well as timing it:

```console
cargo bench -p dreamvm-nif --bench b2b3_conversion
```

It currently asserts that borrowed byte and string decodes, scalar decodes, and
small-integer encoding allocate nothing. Owned `Bytes` and `String` decodes each
perform one owning allocation. Treat the Criterion timings as a local baseline,
not as a latency promise for a different machine or payload.

See [Terms and the codec](02-terms-and-codec.md) for the complete ownership and
wire-shape contract.

## Messages and process homes

Every process boundary includes more than the Rust handler body. A call normally
encodes the request, copies or shares its term representation into the receiver,
schedules the receiver, decodes the request, encodes the reply, and performs the
same delivery work in the other direction. Monitors, timeouts, name resolution,
and cross-node distribution can add more work.

Message shape matters. Immediate values are cheap to copy. Tuples, lists, and
maps have structure that must be copied into the receiver's term arena. DREAM
binaries share their `Arc<[u8]>` byte backing across a term copy, but the term
wrapper and atomic reference count still have a cost. Measure the actual mix of
small control messages, nested terms, and binaries used by the application.

The focused copy benchmark covers immediates, gen-server-shaped tuples, lists,
maps, nested terms, and binaries from 64 bytes through 1 MiB:

```console
cargo bench -p dreamvm-term --bench term_copy --features unsafe-arena
```

The `unsafe-arena` feature selects the copying-collector path shipped by the
default `dreamvm` runtime. Running the benchmark without that feature measures
the alternative RAII term path and is not a substitute for the shipped-path
result.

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
[`process-homes` example](../../examples/process-homes/) to understand their
behavior, then measure the homes whose scheduling contracts fit the work.

The native-boundary benchmark sends one protocol through raw and typed
gen_servers and the async, thread, and fiber homes:

```console
just native-boundary-bench
```

It reports two request shapes. `control` is a small tagged tuple.
`shared_binary_64k` carries a 64 KiB binary as `OwnedTerm`, so cloning the
protocol and copying its term between mailboxes retain the binary backing
instead of materializing another `Vec<u8>`. The codec rows run request encoding
and decoding followed by reply encoding and decoding without a VM. The full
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
into universal home rankings. The [performance notebook](../perf/README.md)
owns measurement runs and their environment details.

`just gate` runs Criterion's one-iteration test mode to verify every row's
codec shape, service lifecycle, and concurrent call path. It does not use those
debug-build smoke timings as measurements.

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

For performance work:

- Include the isolated helper lifecycle in the measurement. Do not compare an
  eval round trip with a local Rust function and call the difference a codec
  cost.
- `#[import(inline)]` removes the helper-process hop, but it is available only
  from an in-scheduler BIF context through `EnvImportHost`. The callee shares
  the caller's reductions and cannot suspend. A plain import and an inline
  import accept different host types, so one cannot silently substitute for
  the other.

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
[Calling BEAM functions from Rust](06-imports.md) for the current import modes.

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

The diagnostic benchmark compares inline and offloaded work at several sizes:

```console
cargo bench -p dreamvm-bif-file --bench dirty_offload
```

Its crossover is a property of that machine, Tokio runtime, and synthetic loop.
Use it to detect regressions and to shape an application benchmark, not to set a
universal byte or iteration threshold.

Only a direct wrapper call outside a scheduler slot runs the dirty body
synchronously; that path has no scheduler that could resume a trap. Attributed
calls trap in current-thread and no-runtime VM drives as well as in the
multithreaded runtime. Dirty work still consumes a worker until it completes or
cooperatively observes cancellation. For long-lived async or blocking work, an
async or thread process home is often clearer than repeated dirty BIF calls.

See [Environment and suspension](03-env-and-suspend.md) for traps, cancellation,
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
the public `dreamvm-native` facade and the same runtime profile used in
production. Run before and after cases interleaved on a quiet host; a single
Criterion estimate or one `perf` sample is not enough to distinguish a small
change from host noise.

For a VM-wide comparison against the `mise.toml`-pinned OTP, start with:

```console
just perf-throughput
```

That script is a diagnostic suite for BEAM compute and process rows, not a Rust
interop workload. The realistic Phoenix and distribution rigs, quiet-host
procedure, and current results are indexed from
[DREAM performance](../perf/README.md). Add an application-shaped row when a
generic rig omits the boundary being changed.
