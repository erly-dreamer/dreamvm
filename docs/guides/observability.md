# Observability

When diagnosing a live node or slow service, start with the four surfaces you
reach for first: live process and memory rankings (`dreamvm top`), Rust actor
heap and resource counts (`DreamVM.Native.info/0,1` and
`dreamvm_native:resource_info/0,1`), unified Erlang/Rust logs, and offline
crashdump triage (`dreamvm inspect crashdump`). Every Rust process reports its
own pid, mailbox depth, memory, and lifecycle state through standard
`process_info/2`, and typed services expose redacted snapshots through
`#[derive(Inspect)]`.

For deeper post-mortem forensics, DREAM also maintains per-scheduler event
rings and tiered crash snapshots described later in this guide. See
[the single-binary operations example](../../examples/13-single-binary-and-ops/README.md)
for a runnable walkthrough of `dreamvm:snapshot/1`, `dreamvm top`, and
`dreamvm inspect crashdump`.

## Logging and tracing

DREAM bridges Erlang's `logger` and Rust's `tracing`. A `tracing::info!` in a
Rust service and a `logger:info/1` in Erlang share one output destination, so
requests crossing the boundary keep one unified log stream. The Erlang
`logger` filters with its own level configuration before the bridge forwards
an event to `tracing`; the host subscriber then applies one filter to every
event it receives, host or bridged. `DREAMVM_LOG_LEVEL` sets the startup
level; `DREAMVM_LOG` (or `RUST_LOG`) overrides the host filter directive.

In development, logs go to stderr:

```console
DREAMVM_LOG_LEVEL=debug dreamvm daemon --config dreamvm.toml
```

In production, configure structured JSON logs with rotation in `dreamvm.toml`:

```toml
[logging]
level = "info"
format = "json"
file = "/var/log/dream/api.log"
rotate_bytes = "100MiB"
rotate_files = 5
```

To raise verbosity on one component without flooding the rest of the node, pass
per-target filters in `DREAMVM_LOG`:

```console
DREAMVM_LOG='dreamvm=debug,my_app=trace' dreamvm daemon
```

`DREAMVM_LOG` takes precedence over `RUST_LOG` for DREAM host events while
leaving an embedded Rust application in control of its own `tracing`
subscriber.

For OTP call, message, sequential, and GC tracing (`erlang:trace/3`,
`erlang:trace_pattern/3`, `trace:send/3`, `seq_trace`), give production trace
sessions a queue budget so a slow tracer process stops receiving events
while its mailbox is full:

```erlang
Session = trace:session_create(bounded_trace, TracerPid, #{budget => {max_queue, 1000}}),
{dropped, Dropped} = trace:info(Session, trace, dropped).
```

The budget is a sampled admission check, not a hard bound. Each scheduler
admits an event when the tracer's mailbox, as sampled during that
scheduler's current turn, plus the events that turn has already produced
for it, is below `max_queue`. Schedulers do not reserve room from each
other, so each one running a traced process can deliver up to a full
budget before the tracer reads anything. The check covers call, return,
send, receive, spawn, and link events to a tracer process. Exit,
scheduling, garbage-collection, port, and sequential trace events, and
events for a tracer port or tracer module, are not counted or dropped.

See [Profiling on DREAM](../reference/operations/profiling.md) for trace
match-spec details and profiler recipes, and
[OTP implementation differences](../reference/otp-implementation-differences.md)
for how DREAM reports reduction counts, `erlang:memory/0,1`, and GC counters.

## Inspecting processes from BEAM and Rust

Ordinary BEAM processes and native Rust processes both answer `process_info/2`:

```erlang
process_info(NativePid, [status, message_queue_len, memory, backtrace]).
```

For native Rust processes, `process_info/2` `memory` reports VM-managed storage
such as the mailbox. Call `dreamvm_native:info/1` (or `DreamVM.Native.info/1`
in Elixir) to inspect per-actor Rust heap bytes (`rust_heap_bytes`), and
`dreamvm_native:resource_info/0,1` to inspect live resources and leaked
destructors by type. To inspect live stack frames and registers of a suspended
BEAM process, boot with `dreamvm erl +D` and call `erl_debugger` while holding
`suspend_process/1` / `resume_process/1`.

Host Rust code and tests can inspect a process directly through `ProcessHandle`:

```rust
use dreamvm::prelude::*;

# async fn check(process: &ProcessHandle) -> Result<(), Box<dyn std::error::Error>> {
let Some(summary) = process.summary().await? else {
    // The process has already exited.
    return Ok(());
};
println!("mailbox depth: {}", summary.message_queue_len);
# Ok(())
# }
```

`None` indicates the process has exited. Watch `message_queue_len` closely: a
steadily growing mailbox is the earliest sign that a consumer is falling behind
its producers.

## Exposing and pausing service state

How you inspect a Rust service depends on whether it uses `ServiceSpec::typed`
or `ServiceSpec::gen_server`:

- **Typed services (`ServiceSpec::typed` and `ServiceSpec::typed_inspectable`):**
  typed services answer OTP `sys` status requests with opaque state by default.
  Derive `Inspect` on your state struct (marking secrets with
  `#[inspect(redact)]` or `#[inspect(skip)]`) and start with
  `ServiceSpec::typed_inspectable` so operators can query safe structured
  snapshots via `dreamvm_native:get_state/1,2` and
  `dreamvm_native:inspect_state/1,2`.
- **Raw `gen_server` services (`ServiceSpec::gen_server`):** answer OTP's `sys`
  protocol directly. Pause a raw service from another process in the same VM to
  inspect its status safely:

```erlang
ok = sys:suspend(ServicePid, 2000),
try
    sys:get_status(ServicePid, 2000)
after
    sys:resume(ServicePid, 2000)
end.
```

While suspended, ordinary calls, casts, and info messages wait in the service's
mailbox and run in arrival order after `sys:resume/2`. Implement
`GenServer::handle_sys` to include a custom term representation of Rust state
in `sys:get_status/2`. If `sys:suspend/2` times out, the service may still end
up suspended; see the
[Rust SDK observability reference](../reference/rust-sdk/observability.md#otp-sys-protocol-on-services).

## Always-on `FlightRing`, wait profiles, and incidents

Every scheduler owns a lock-free `2 MiB` `FlightRing` (`65,536` `32`-byte
event slots); the slots themselves materialize lazily in `8 KiB` chunks on
first write, so a scheduler that has not recorded anything holds no event
storage. The ring records `SchedIn`, `SchedOut`, `Send`, `Recv`, `Spawn`,
`Exit`, `Gc`, and Rust/BEAM boundary crossings, alongside per-actor
four-bucket wait profiles (`executing_ns`, `run_queue_wait_ns`,
`receive_wait_ns`, and `trap_offload_wait_ns`).

When a process exits abnormally (any reason other than `normal`, `shutdown`,
or `{shutdown, _}`), DREAM assigns a monotonic `IncidentId` and records the
crashed pid, exit reason, causal context, and recent senders. A helper that
exits with its result, as the Erlang and Elixir compilers do with
`exit({ok, Result})`, also records an incident.
`dreamvm:incident_info/1` returns `{ok, Incident}` for `latest` or an id,
`{ok, [Incident]}` for `all`, and `{error, not_found}` when no such incident
is retained. The stitched stacktrace is in the exception's crash report and
exit reason, not in this map:

```erlang
{ok, IncidentMap} = dreamvm:incident_info(1).
```

An incident map has these keys: `incident_id`, `crashed_pid`, `reason` (the
exit reason as a charlist), `recent_senders` (pids), `senders_verdict` (a
charlist saying how complete that list is), `context_id` and
`causal_ingress` (the causal context's integer id and route label, or
`undefined`), `causal_hops_len`, and `lineage_len`.

To follow one request across processes, tag it with a causal context.
`dreamvm:context(Route)` tags the calling process and returns
`{ok, ContextId}`; the processes it sends to and spawns inherit the
context. `Route` is a label (an atom, charlist, or binary) or a map with an
optional `route` label. `dreamvm:context_info/1` reads a context back by
its id, by pid, as `self`, or as `all`:

```erlang
{ok, Id} = dreamvm:context(<<"checkout">>),
{ok, #{context_id := Id, ingress_route := "checkout"}} = dreamvm:context_info(Id).
```

`dreamvm_debug:arm_context({Module, Function, Arity}, Options)` instead gives
a process a fresh context whenever it calls that function, until the rule
expires. `Options` is a route label or a map with an optional `route` label
and an optional `ttl_ms` lifetime in milliseconds (a positive integer,
`300000` by default). An option that is present with the wrong type raises
`badarg` rather than falling back to its default.

Export an incident bundle from the CLI with `dreamvm debug export` to share or
replay outside the live node.

## Live triage (`dreamvm:top/0,1` and `dreamvm top`)

Sample schedulers, combined VM and Rust memory totals, and the busiest processes
from BEAM code or the command line:

```erlang
Top = dreamvm:top(#{sort => memory, limit => 25, native_only => false}).
```

`sort` takes `executing` (the default), `memory`, or `mailbox`. Each process
row reports `executing_us`, the microseconds it has spent executing on a
scheduler; `total_reductions` and each scheduler's `reductions` count the
reductions the schedulers ran.

From the shell, query a live distributed node, boot the short-lived local VM
that `dreamvm top` starts when neither `--node` nor `--dump` is given
(preloading any `--pa DIR` paths you pass), or read an offline CBOR crashdump:

```console
$ dreamvm top --node api@127.0.0.1 --cookie local-dev --sort memory
$ dreamvm top --native --sort mailbox --json --dump erl_crash.dump.cbor
```

Add `--grains` on a live node to inspect active durable grains and hot keys.

## Snapshots and crashdumps

Capture a live unified CBOR snapshot without stopping the node using
`dreamvm:snapshot/1`:

```erlang
ok = dreamvm:snapshot(#{path => <<"live.dump.cbor">>, tier => summary}).
```

Without `path`, the call returns `{ok, CborBinary}`. `max_bytes` caps the
encoded size whether the snapshot goes to a file or comes back as a binary.
When a `section` or `full` snapshot exceeds the cap, DREAM falls back to a
`summary` snapshot and records a `max_bytes` truncation marker. When even
the summary does not fit, the call returns `{error, Message}` with a binary
message and writes nothing:

```erlang
{error, Message} = dreamvm:snapshot(#{tier => full, max_bytes => 1}).
```

A `summary` snapshot keeps at most 64 process rows, taking native Rust
processes first. It still records the live process count and each
scheduler's reductions, so `dreamvm top --dump live.dump.cbor` reports the
whole VM.

DREAM also writes a diagnostic crashdump on an uncaught panic or on `SIGUSR1`:

```console
kill -USR1 "$APP_PID"
```

Query CBOR snapshots by tier (`summary`, `section`, or `full`) with
`dreamvm inspect crashdump` so operators inspect bounded summaries before
pulling full process tables:

```console
dreamvm inspect crashdump query --tier summary erl_crash.dump.cbor
dreamvm inspect crashdump query --tier section --section incidents erl_crash.dump.cbor
dreamvm inspect crashdump erl_crash.dump.cbor \
  | jq '.processes[] | select(.message_queue_len > 100)'
```

## Health probes, resource counts, and memory stats

Configure `[observability] health_bind` in `dreamvm.toml` (or pass
`dreamvm daemon --healthz-addr HOST:PORT`) to serve `GET /healthz` and
`GET /readyz` for orchestrators such as Kubernetes.

To watch for leaked Rust resources, `dreamvm_native:resource_info/0` reports live
allocation counts and leaked destructor counts per registered resource type:

```erlang
#{socket_handle := #{live := LiveCount}} = dreamvm_native:resource_info().
```

From Rust, query VM-managed live and peak byte counts across process memory,
off-heap binaries, code, and ETS:

```rust
# use dreamvm::prelude::*;
# async fn check(node: &Node) -> Result<(), Box<dyn std::error::Error>> {
let memory = node.memory_stats().await?;
println!("live bytes: {}", memory.total_bytes());
# Ok(())
# }
```

DREAM does not expose a built-in Prometheus `/metrics` endpoint; standard BEAM
`telemetry` libraries run directly on DREAM for application metrics.

## What to read next

- [Single-binary operations example](../../examples/13-single-binary-and-ops/README.md):
  capturing snapshots and running `dreamvm top` and `dreamvm inspect crashdump`.
- [Operator observability reference](../reference/operations/observability.md):
  log schemas, crashdump JSON schema, `os_mon`, and limits.
- [Diagnostic runbook](../reference/operations/diagnostics.md): symptom-first
  triage for live production issues.
- [Deployment reference](../reference/operations/deployment.md): health probes
  and daemon configuration.
- [Performance and scheduling](performance.md): interpreting reductions, wait
  profiles, and mailbox depth.
