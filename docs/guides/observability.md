# Observability

DREAM exposes BEAM process inspection, tracing, crashdumps, structured logging,
always-on flight rings, and health probes. Rust process homes report their own
pid, mailbox, memory, and lifecycle state through `process_info/2`, while
`sys` support depends on the service protocol (such as `TypedGenServer` or
`GenServer`).

This guide covers logging, tracing, process inspection from BEAM and Rust,
exposing service state, live cluster triage, crashdumps, and health probes.

## Reading reductions and GC activity

Use `process_info(Pid, reductions)` to observe accounted BEAM work, and
`erlang:trace(Pid, true, [garbage_collection])` to trace collections:

```erlang
erlang:trace(Pid, true, [garbage_collection]),
erlang:garbage_collect(Pid, [{type, major}]).
```

Key behaviors to keep in mind when profiling or reading counters:

- **Reduction counts are runtime-local:** exact totals are not guaranteed to
  match C ERTS instruction-for-instruction (for example, enabling `save_calls`
  alters entry paths, and equality comparisons `==`/`=:=` complete without
  per-element reduction charges). Use reductions for relative hotspot ranking
  and fairness observation; see
  [OTP implementation differences](../reference/otp-implementation-differences.md).
- **`call_memory` allocation profiles:** count newly allocated compound terms
  and boxed big integers; immediate small integers, reused terms, and GC
  relocations do not add new allocations.
- **GC `max_heap_size` breaches:** if a collection exceeds `max_heap_size`
  before copying, GC tracing reports collection start and `gc_max_heap_size`
  without a collection-end event, and `erlang:statistics(garbage_collection)`
  does not count the aborted attempt.

## Logging and tracing

DREAM bridges Erlang's `logger` and Rust's `tracing`. A `tracing::info!` in a
Rust service and a `logger:info/1` in Erlang share one output destination and
one set of filtering thresholds, so a request that crosses the boundary does
not cross a logging boundary too.

In development, logs go to stderr:

```console
DREAM_LOG_LEVEL=debug dreamvm daemon --config dream.toml
```

In production, configure structured logs with rotation in `dream.toml`:

```toml
[logging]
level = "info"
format = "json"
file = "/var/log/dream/api.log"
rotate_bytes = "100MiB"
rotate_files = 5
```

To debug one component without raising the level everywhere, `DREAM_LOG` takes
per-target filters:

```console
DREAM_LOG='dreamvm=debug,my_app=trace' dreamvm daemon
```

`DREAM_LOG` takes precedence over `RUST_LOG` and affects host events only. Your
own embedded Rust application keeps control of its own `tracing` subscriber
rather than having DREAM reconfigure it underneath you.

### Sequential tracing across distributed spawns

Sequential tracing follows a distributed `spawn_request/5` through its reply
and child messages. Install a system tracer on each participating node before
sending the request:

```erlang
seq_trace:set_system_tracer(Tracer),
seq_trace:set_token(label, {request, RequestId}),
seq_trace:set_token(send, true),
seq_trace:set_token('receive', true),
Ref = spawn_request(Peer, worker, run, [Input], []).
```

Accepted children inherit the token label (which may hold tuples, lists,
binaries, floats, big integers, or references and survives GC), and their
replies continue the serial clock. Compare event order per node tracer rather
than expecting a single global total order across nodes.

### Trace match specifications

Test match specifications before enabling them live with
`erlang:match_spec_test(Against, Spec, trace | table)`:

```erlang
Spec = [{{'$1', '$2', '$3'}, [], ['$$']}],
{ok, false, [], []} = erlang:match_spec_test(abc, Spec, table),
{ok, [a, b, c], [], []} = erlang:match_spec_test({a, b, c}, Spec, table).
```

Call tracing accepts match specifications via `erlang:trace_pattern/3`, and
message tracing accepts per-session patterns via `trace:send/3` and
`trace:recv/3` (or `erlang:trace_pattern(send | 'receive', Spec, [])` on the
default session). A send pattern matches `[Destination, Message]`, and a
receive pattern matches `[Node, Sender, Message]`:

```erlang
erlang:trace_pattern(send,
    [{['_', hit], [], [{message, tagged}]}], []).
```

Useful match-spec details when tracing on DREAM:

- **`{caller}` tail-call collapse:** `{message, {caller}}` resolves to the
  nearest surviving return frame (collapsing tail calls just like OTP) and
  returns `undefined` when called directly from the process entry point.
- **`{process_dump}` and `backtrace`:** DREAM accepts `{process_dump}` as a
  standalone action in call and send trace patterns and discards it.
  Using it as a value, such as inside
  `{message, {process_dump}}`, is unsupported: the event is still traced as a
  plain match, with no message. Use `process_info(Pid, backtrace)`
  for a human-readable stack summary.
- **Nesting bound:** match specifications deeper than 4,096 levels raise
  `error:system_limit`. The limit counts nested lists, tuples, and maps
  throughout the specification, including inside `{const, Value}`. Elements
  in the same list, tuple, or map share a level.
- **Session tracer replacement:** default-session send patterns support
  changing the tracer with `{trace, [], {const, [{tracer, OtherPid}]}}`; named
  sessions reject in-action tracer replacement and receive patterns reject
  trace-changing actions at installation.

## Inspecting processes from BEAM code

Start the node with `dreamvm erl +D` to enable debugger support. From another
process, inspect a suspended local process:

```erlang
true = suspend_process(Pid),
try
    {erl_debugger:xregs_count(Pid), erl_debugger:stack_frames(Pid, 16)}
after
    resume_process(Pid)
end.
```

`peek_xreg/3` and `peek_stack_frame_slot/4` read live registers and saved
frame slots up to a caller-supplied word limit (`{too_large, Words}` if
exceeded; `undefined` if out of range; `running` if the target is not
suspended). A frame's `code` field is an opaque positive integer for
comparison, not a machine address.

Ordinary and native processes both answer `process_info/2`:

```erlang
process_info(NativePid, [status, message_queue_len, memory]).
```

Key `process_info/2` shapes to know:

- **Hibernated processes:** report `current_function` as
  `{erlang, hibernate, 3}`, `current_stacktrace` as `[]`, and `stack_size` and
  `catchlevel` as `0`, while preserving the process dictionary.
- **`backtrace`:** returns a human-readable `Module:Function/Arity` stack
  summary.
- **Priority messages:** query `priority_messages` to check whether the process
  currently holds a live priority alias, monitor, or port link
  (`link(Port, [priority])`). The flag tracks live owners and can read `false`
  while an earlier priority message is still queued.
- **Native Rust processes:** `memory` covers VM-managed storage such as the
  mailbox; use `dreamvm_native:info/0,1` (below) to see per-actor Rust heap
  bytes as well.

### VM-wide memory and term sizing

The standard `dreamvm` CLI reports VM-wide live allocation bytes through
`erlang:memory/0` and `erlang:memory/1`:

```erlang
erlang:memory([total, processes, atom, binary, code, ets, system]).
```

`total` equals `processes + system`, where `system` counts `atom`, `binary`,
`code`, `ets`, and other runtime allocations once without double-counting
shared backing. Because DREAM has no separately reserved empty process or atom
arenas, `processes_used` equals `processes` and `atom_used` equals `atom`.
Embedded VMs without DREAM's global allocation tracker installed return
`error:notsup` from `erlang:memory/0,1` (which tools like `etop` handle as
unavailable memory data).

For term identity and sizing:

- **`erts_debug:same/2` and 61-bit small integers:** `erts_debug:same/2` checks
  object identity while `=:=` compares values. DREAM uses 61-bit signed
  immediate integers (`-2^60` through `2^60 - 1`); larger integers are boxed,
  so two runtime `binary_to_integer/1` calls on `<<"1152921504606846976">>`
  (`2^60`) produce equal values with distinct boxed object identities.
- **`erts_debug:flat_size/1`:** reports the logical BEAM words needed to copy a
  term (including literals and repeated references); equal large maps can
  report slightly different sizes across runs because internal hash routing is
  representation-local.

## Inspecting processes from Rust

Host control logic and tests can query without dropping into Erlang:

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

The `Option` is the interesting part: a process that has exited is a normal
answer, not an error. Mailbox depth is the number to watch, because a queue
growing without bound is the usual first symptom of a consumer that cannot keep
up.

## Exposing service state

`sys:get_status/2` is how BEAM operators inspect a `gen_server`. A Rust service
started with `ServiceSpec::gen_server` answers it as an Erlang `gen_server`
does, and `sys:suspend/2` and `sys:resume/2` pause and continue it. Its Rust
state has no term form, so the status omits OTP's state item unless
`GenServer::handle_sys` answers the request. Typed services started with
`ServiceSpec::typed_inspectable` and `#[derive(Inspect)]` (carrying
`#[inspect(redact)]` on secret fields) answer `dreamvm_native:get_state/1,2` and
`dreamvm_native:inspect_state/1,2` safely without exposing redacted credentials.
See
[Observing native processes](../reference/rust-sdk/observability.md#pause-and-inspect-a-raw-gen_server-service).

## Always-on `FlightRing`, wait profiles, and native memory attribution

Every scheduler maintains a lock-free `2 MiB` `FlightRing` (`65,536` `32`-byte
events) recording `SchedIn`, `SchedOut`, `Send`, `Recv`, `Spawn`, `Exit`, `Gc`,
and polyglot boundary crossings with zero atomic RMW instructions on the hot
path, alongside per-actor four-bucket wait profiles (`executing_ns`,
`run_queue_wait_ns`, `receive_wait_ns`, and `trap_offload_wait_ns`).

When a process crashes abnormally, DREAM assigns a monotonic `IncidentId` and
freezes its causal senders, recent `FlightRing` events, wait profile, stitched
stacktrace, and any `#[derive(Inspect)]` native state:

```erlang
{ok, IncidentMap} = dreamvm:incident_info(1).
```

For native Rust processes and resources, `dreamvm_native:info/0,1` and
`dreamvm_native:resource_info/0,1` report both VM-managed heap bytes and exact
per-actor Rust heap bytes (`rust_heap_bytes`) attributed across every poll,
callback, and finalizer.

## Live cluster and process triage (`dreamvm:top/0,1` and `dreamvm top`)

Sample schedulers, combined VM and Rust memory totals, and the busiest processes
from BEAM code or the command line:

```erlang
Top = dreamvm:top(#{sort => memory, limit => 25, native_only => false}).
```

From the shell, query a live distributed node, inspect a local VM, or read an
offline CBOR crashdump:

```console
$ dreamvm top --node api@127.0.0.1 --cookie local-dev --sort memory
$ dreamvm top --native --sort mailbox --json --dump erl_crash.dump.cbor
```

To prevent live trace subscribers from exhausting memory under load, bound
named trace sessions with a queue budget and read back dropped event counts:

```erlang
Session = trace:session_create(bounded_trace, TracerPid, #{budget => {max_queue, 1000}}),
{dropped, Dropped} = trace:info(Session, trace, dropped).
```

## Snapshots and crashdumps

Capture a live unified CBOR snapshot without stopping the node using
`dreamvm:snapshot/1`:

```erlang
ok = dreamvm:snapshot(#{path => <<"live.dump.cbor">>, tier => summary}).
```

DREAM also writes a diagnostic crashdump on an uncaught panic, or on `SIGUSR1`:

```console
kill -USR1 "$DREAM_PID"
```

Query CBOR snapshots by tier (`summary`, `section`, or `full`) from the CLI so
operators and agents inspect bounded sections before pulling raw process tables:

```console
dreamvm crashdump query --tier summary erl_crash.dump.cbor
dreamvm crashdump query --tier section --section incidents erl_crash.dump.cbor
dreamvm crashdump erl_crash.dump.cbor \
  | jq '.processes[] | select(.message_queue_len > 100)'
```

The [diagnostic runbook](../reference/operations/diagnostics.md) has more
investigation recipes.

## Health probes and resource counts

`dreamvm daemon --healthz-addr HOST:PORT` serves `/healthz` and `/readyz` for
orchestrators such as Kubernetes.

To watch for leaked Rust resources, `dreamvm:resource_info/0` reports live
allocation counts per registered resource type:

```erlang
#{socket_handle := LiveCount} = dreamvm:resource_info().
```

A count that only grows is a handle that BEAM code is retaining, or a resource
that is never being dropped.

Memory statistics are available from Rust:

```rust
# use dreamvm::prelude::*;
# async fn check(node: &Node) -> Result<(), Box<dyn std::error::Error>> {
let memory = node.memory_stats().await?;
println!("live bytes: {}", memory.total_bytes());
# Ok(())
# }
```

These are live and peak byte counts per allocation category (process memory,
off-heap binaries, code, and ETS) for the whole host process. They exclude
memory owned by Rust code.

DREAM does not currently expose a Prometheus `/metrics` endpoint. Use the
standard BEAM telemetry libraries for application metrics; they work here as
they do on OTP.

## What to read next

- [Operator observability reference](../reference/operations/observability.md):
  the full logging surface, recent-event buffer, `os_mon`, crashdump detail,
  external probes, and current limits.
- [Diagnostic runbook](../reference/operations/diagnostics.md): symptom-first
  triage for a live problem.
- [Deployment](deployment.md): configuration and health checking in context.
- [Performance and scheduling](performance.md): what the numbers above mean.
