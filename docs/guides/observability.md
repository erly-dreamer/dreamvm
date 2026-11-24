# Observability

DREAM exposes BEAM process inspection, crashdumps, logging, and health probes.
Rust-only process homes have their own pid, mailbox, and lifecycle inspection.
Support for `sys` requests depends on the service protocol, not merely on having
a Rust process PID.
Ordinary `process_info/2` queries on these Rust services read their current
resident status, monitors, links, mailbox, and heap state. Native services have
no BEAM interpreter frames.

This guide covers logging, inspecting processes from both sides, exposing
service state, reading crashdumps, and health probes.

## Read reductions

Use `process_info(Pid, reductions)` to observe a process's accounted BEAM
work. Successful sends also consume a virtual scheduling debit that is
excluded from public process and statistics counters. Enabling `save_calls`
changes the entry path, so reduction totals need not remain identical when
recording is enabled. Garbage collection and ordinary body work retain their
own charges. Direct `erlang:apply/2,3` calls to canonical BIFs use the
exported target's call-entry accounting. Calling an apply export through an
external fun also accounts for its loaded Erlang wrapper. `os:timestamp/0`
adds no fixed body surcharge; its call entry and allocation work retain
their own charges. One-argument binary-to-atom conversions execute their
loaded Erlang wrappers; those wrappers retain their own entry, nested-call
and return work, including the saved-call entry distinction.
Moving a module literal into a register adds no reduction surcharge for
literal lookup or admission. Its enclosing calls and returns keep their
ordinary charges.

A receive adds four reductions when it fetches newly arrived messages, even
when that attempt finds none. Scanning already visible private messages adds
no fetch charge; skipping an unmatched message adds one reduction. A foreign
`process_info` query executes the ordinary reply receive, so its caller pays
that receive's actual fetch and scan work. A self query snapshots the running
caller directly and reports its currently visible private messages. Signals
still awaiting handling do not expose messages queued behind them. Target-side
information collection retains its own accounting
and does not become a caller item charge.

Equality comparisons (`==`, `/=`, `=:=`, and `=/=`) complete without a
comparison yield or per-element reduction charge. Their guards also add no
traversal charge.
Ordinary function and BIF call entry accounting still applies. A comparison
of a large value can therefore take longer without increasing its accounted
reductions, as on Erlang/OTP.

Allocation profiles using `call_memory` include committed tuple, list, map,
binary, float, fun, record, identity and large-integer construction. A boxed
integer contributes its header and normalized magnitude words; a Small integer
contributes no box. Reused terms and garbage-collection relocation are not new
allocations.

### Observe a remote collection

Enable GC tracing before asking another BEAM process to collect:

```erlang
erlang:trace(Pid, true, [garbage_collection]),
erlang:garbage_collect(Pid, [{type, major}]).
```

If an ordinary running or parked BEAM GC exceeds `max_heap_size` before
copying, tracing
reports collection start and `gc_max_heap_size`, without a collection-end
event. The refused attempt adds no completed collection or reclaimed words to
`erlang:statistics(garbage_collection)`. Its request can still return `true`
while the target is killed; that reply alone does not prove collection
completion. A Minor attempt checks its own limit before falling back to a
Full collection.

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
max_no_bytes = 104857600
max_no_files = 5
```

To debug one component without raising the level everywhere, `DREAM_LOG` takes
per-target filters:

```console
DREAM_LOG='dreamvm_sched=debug,my_app=trace' dreamvm daemon
```

`DREAM_LOG` takes precedence over `RUST_LOG` and affects host events only. Your
own embedded Rust application keeps control of its own `tracing` subscriber
rather than having DREAM reconfigure it underneath you.

### Follow a distributed spawn

Sequential tracing follows a distributed spawn request through its reply and
child messages. Configure a system tracer and enable the send and receive
flags before starting the request. The system tracer is node-local; install
one on each node whose events you need:

```erlang
seq_trace:set_system_tracer(Tracer),
seq_trace:set_token(label, {request, RequestId}),
seq_trace:set_token(send, true),
seq_trace:set_token('receive', true),
Ref = spawn_request(Peer, worker, run, [Input], []).
```

The request header and arguments produce separate trace events. An accepted
child inherits the label, and its reply and first send continue the serial
sequence. A refused request attributes its reply to the target node. Labels
can contain tuples, lists, binaries, floats, large integers and references.
Labels retain their values through garbage collection and changes to
`message_queue_data`, including when they originate in module literals or
`persistent_term`.
Receiving an older reply preserves the parent's higher trace clock.
Compare event order separately for each node's tracer; delivery from different
nodes does not establish a single total order.

### Trace match specifications

Call `erlang:match_spec_test(Against, Spec, trace)` to check a call trace
specification against one argument list. It returns `{ok, Result, Flags,
Diagnostics}` when compilation succeeds, or `{error, Diagnostics}` when it
fails. Use `table` for an ETS match specification and one object as `Against`.
Diagnostics preserve OTP's `{error, Message}` format. Diagnostics from map
expressions can follow the runtime's map traversal order. The test runs special
trace actions using the caller's process and the VM's default trace session.
As in OTP, `set_tcw` and `set_seq_token` read their test results without
changing the trace control word or sequential trace token.

Ordinary fun application also works for reusable checks:

```erlang
Spec = [{{'$1', '$2', '$3'}, [], ['$$']}],
Check = fun erlang:match_spec_test/3,
{ok, false, [], []} = apply(Check, [abc, Spec, table]),
{ok, [a,b,c], [], []} = apply(Check, [{a,b,c}, Spec, table]).
```

Call tracing accepts match specifications through `erlang:trace_pattern/3`.
Public `erlang:trace/3` and `erlang:trace_pattern/3` run their OTP wrappers,
including tracer-module checks. Tracing `lists:keyfind/3` can therefore report
calls made by tracing setup itself. Use `{message, {caller}}` to distinguish
those calls from the work you want to observe.

Message tracing accepts per-session patterns through `trace:send/3` and
`trace:recv/3`. The default-session equivalent uses
`erlang:trace_pattern(send | 'receive', Spec, [])`. A send pattern matches
`[Destination, Message]`; a receive pattern matches `[Node, Sender, Message]`.
For example, report only sends of `hit`, with an extra result field:

```erlang
erlang:trace_pattern(send,
    [{['_', hit], [], [{message, tagged}]}], []).
```

Send bodies also support `silent`, `process_dump`, and trace-flag actions.
A default-session `{trace, [], {const, [{tracer, OtherPid}]}}` action changes
the tracer for the triggering event as well as later events. The built-in
`{tracer, erl_tracer, OtherPid}` form behaves the same way. Named sessions
reject these tracer replacements through the match-spec action's `'EXIT'`
result. Receive patterns reject trace-changing actions at installation.
These supported forms do not qualify actions that remove the originating
trace association during its own event evaluation.

A clause head describes argument positions with a list or tuple, or uses
`'_'` or a sole variable such as `'$1'` to match the whole argument set.
Argument lists must end in `[]` or the wildcard tail `'_'`. Other root heads
and improper argument tails raise `badarg`; patterns inside argument positions
can still describe arbitrary nested values.

A guard or body expression can contain at most 4096 nested expression
descents; deeper expressions raise `error:system_limit`. Independent sibling
expressions and data wrapped in `{const, Value}` do not consume that nesting
budget. OTP also bounds compilation by available scheduler stack, so its
resource boundary depends on scheduler configuration.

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

`peek_xreg/3` reads one of the registers the process holds live, and
`peek_stack_frame_slot/4` reads one saved slot of a frame. Their final
argument limits the returned value's size in words, counted as
`erts_debug:flat_size/1` counts it: a larger value returns
`{too_large, Words}`, and a register or slot outside its extent returns
`undefined`. A frame's `code` is an opaque positive integer for comparison,
not a machine address.

The answer describes the process where it stopped, as OTP does. A process
waiting in a receive holds no live registers; one stopped at a function's
entry holds its arguments, one stopped after a return holds the result, and
one stopped before the body of a BIF it calls holds that BIF's arguments and
reports the BIF as its `current_function`. A process in `erlang:hibernate/3`
holds the module, function, and argument list it wakes with. Frames run from
the current code back to `'<terminate process normally>'`, and a slot that
holds an active `catch` or `try` reads as `{catch, FunInfo}`, naming its
handler.

A running or absent target returns `running`.

Native processes answer `process_info/2` like any other:

```erlang
process_info(NativePid, [status, message_queue_len, memory]).
```

Use `priority_messages` to inspect whether the process currently accepts
priority messages through a live priority alias, link or monitor:

```erlang
Alias = alias([priority]),
{priority_messages, true} = process_info(self(), priority_messages),
true = unalias(Alias).
```

The flag follows live owners. It can return `false` while an earlier priority
message remains unread in the same mailbox.

`link(Port, [priority])` makes that Port's trapped EXIT a priority message in
this caller. The Port's ordinary link graph is unchanged by the option. A
later `link(Port)`, `link(Port, [])` or `unlink(Port)` clears this priority
reception option. A linked exit clears this option even while its message
remains unread.

`memory` covers VM-managed storage such as the mailbox. A native process
holding a large `Vec` looks small here, so instrument the Rust side for
Rust-side allocation.

Minor collection promotes objects retained from an earlier collection.
Newer live allocations remain young. Full collection and hibernation return
retained objects to the young generation; growing storage preserves their age.
These generations describe process-owned data, separately from the shared
binary backing and requested allocation blocks reported by VM-wide memory.

The ordinary DREAM CLI supports VM-wide allocation categories through
`erlang:memory/0` and `erlang:memory/1`:

```erlang
erlang:memory([total, processes, atom, binary, code, ets, system]).
```

These values count live requested allocation blocks attributed to the VM and
the category that first allocated them. Shared backing is charged once to its
original producer; importing or cloning it does not charge the receiving VM
again. `total` is `processes + system`, and `system` includes atom, binary, code,
ETS and other system allocations once. The values do not include allocator
usable-size estimates or host allocations made before VM admission.

`processes_used` equals `processes`, and `atom_used` equals `atom`. DREAM has no
separately reserved fixed process pool or atom text arena from which to derive
free-space deductions. Vacant heap words and table capacity therefore do not
reduce these live-block totals.

An embedded runtime returns `error:notsup` unless its adapter proves the actual
global allocation provider is installed and certifies complete allocation
contexts for its original VM account. Process inspection or native logical
statistics alone cannot establish that capability. OTP tools that catch
`notsup`, including the `etop` memory-info collector, can report unavailable
memory data in that embedding configuration.

`erts_debug:same/2` observes object identity, while `=:=` compares values.
Integers from `-2^59` through `2^59-1` are immediate Small values. Larger
integers are boxed, so separately rebuilt equal integers can have different
object identities. For example, two runtime `binary_to_integer/1` calls on
`<<"576460752303423488">>` produce equal values and distinct boxed objects.

`erts_debug:flat_size/1` reports the logical BEAM words needed to copy a
value, including literals and repeated child edges:

```erlang
Shared = [a, b, c],
15 = erts_debug:flat_size({Shared, Shared}).
```

Binary carrier provenance and map routing contribute to the count. Equal
large maps can have different counts in different VM histories because OTP's
internal routing hash is representation-local. This copied-word quantity is
separate from live allocation bytes and unique-object sizing.

## Inspecting processes from Rust

Host control logic and tests can query without dropping into Erlang:

```rust
use dreamvm_native::prelude::*;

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
`dreamvm_native:resource_info/0,1` report both VM `RegionOwner` heap bytes and
exact per-actor `OriginAlloc` `rust_heap_bytes` attributed via
`AccountingContext` scopes on every poll, callback, and finalizer.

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

The [diagnostic runbook](../reference/operations/diagnostics.md) has more investigation
recipes.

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
# use dreamvm_native::prelude::*;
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

- [Operator observability reference](../reference/operations/observability.md) — the full
  logging surface, the recent-event buffer, crashdump detail, external probes,
  and current limits.
- [Diagnostic runbook](../reference/operations/diagnostics.md) — symptom-first triage for a
  live problem.
- [Deployment](deployment.md) — configuration and health checking in context.
- [Performance and scheduling](performance.md) — what the numbers above mean.
