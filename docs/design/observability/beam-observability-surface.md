# BEAM observability

Status: Current.

DREAM exposes the observability interfaces that BEAM applications and tools
already know: tracing, profiling, system monitors, sequential tracing,
process introspection, and runtime statistics. Trace messages and BIF return
values are ordinary BEAM terms, so their shapes and timing are compatibility
contracts rather than implementation details.

This page describes the runtime design and its current boundaries. For using
the profilers, see the [profiler guide](../../reference/operations/profiling.md). For logs,
crashdumps, and host metrics, see [operator
observability](../../reference/operations/observability.md).

## Compatibility contract

For supported inputs, DREAM aims to produce the same observable terms as the
OTP version pinned in `mise.toml`. That includes:

- trace and profile message tuple shapes;
- tracer selection and replacement;
- mailbox ordering at the points tools depend on;
- `process_info` and `statistics` result shapes; and
- errors for malformed or unsupported inputs.

Instrumentation must not change the behavior seen by uninstrumented BEAM
code. DREAM-specific observability is additive and lives outside the OTP
surface. The [BEAM compatibility policy](../../stewardship/beam-compatibility.md)
and [ADR 0016](../../decisions/0016-beam-observability-surface.md) govern this
contract.

Every mutable registry and counter described here belongs to one `Vm`.
Creating a second VM creates a separate tracing and statistics domain. The
only process-global trace value is a monotonic “module tracer has ever been
used” fast-path bit; it holds no tracer identity or per-VM state.

## BEAM surfaces

| Area | Public surface | Runtime behavior |
| --- | --- | --- |
| Process tracing | `erlang:trace/3,4`, `erlang:trace_pattern/2,3,4`, `erlang:trace_info/2,3`, trace sessions | Per-session patterns and tracer destinations; call, send, receive, process, GC, scheduling, return, exception, and timestamp events |
| Profiling breakpoints | `call_count`, `call_time`, `call_memory` | Per-MFA counters used by `tprof`, `cprof`, `eprof`, and `fprof` |
| Sequential tracing | `seq_trace`, `erlang:seq_trace_info/1`, system sequential tracer | Tokens follow local and distributed messages; send, receive, and print events go to the registered tracer |
| System monitoring | `erlang:system_monitor/0,1,2` | Long GC, long schedule, large heap, long message queue, busy port, and busy distribution-port events |
| System profiling | `erlang:system_profile/0,2` | Runnable-process and scheduler activity events |
| Process introspection | `erlang:process_info/1,2`, process enumeration | Owner-routed snapshots of live execution state, including blocked processes on fixed scheduler owners |
| Runtime statistics | `erlang:statistics/1`, related system flags | Per-VM scheduler, reduction, GC, I/O, run-queue, wall-time, and microstate accounting |
| VM metadata | `erlang:system_info/1` | Runtime capabilities and scheduler topology consumed by OTP tools |
| OTP system messages | `sys` module | The ordinary OTP module runs on DREAM and observes real process state |

### Process tracing

`dreamvm-trace` owns the container-independent trace model: flags, sessions,
patterns, profile counters, timestamps, and message builders. The BIF layer
stores one session registry per VM, while each process control block carries
the union of flags needed by its active sessions. The interpreter evaluates
trace match specifications at the call site through the shared
`dreamvm-ets` trace dialect. Scheduler boundaries emit scheduling, GC,
monitor, and profile events.

The `call` flag is a gate, not a request to trace every function. A call event
is emitted only when an installed pattern selects its MFA. Empty match-spec
lists have OTP's shorthand meaning of an unconditional match. Supported
match-spec actions include messages, return and exception tracing, caller and
process information, `silent`, and trace-flag enable or disable actions.

The `send` and `'receive'` flags are gated the same way, but by a single
per-session pattern rather than a per-MFA table. `trace:send/3` and
`trace:recv/3` (and the legacy `erlang:trace_pattern(send | 'receive', ...)`)
replace that one pattern and answer `1`, because a session has exactly one slot
per event class and setting it always matches exactly that one. Both slots
start on and unconditional, so a session that never sets a pattern reports
every message the process flag admits, and `trace:info(S, send, match_spec)`
answers `true` rather than `false` on a session that has never been narrowed.
Turning a class off suppresses it for that session while the process flag stays
set.

`trace:session_destroy/1` clears the session from every process and port at
once, so no event reaches its tracer afterwards, as OTP's inert tracer refs
send none. It then queues the session for the preloaded `erts_trace_cleaner`
system process, which boot starts as `erl_init.c` does, and wakes it with
`notify`. The cleaner runs OTP's own loop: `erts_trace_cleaner:check/0`
releases the finished round and starts the next, and
`send_trace_clean_signal/1` signals each process, which drops any entry left
and answers with its pid, or cleans a port at once. Only the cleaner may send
that signal; any other caller gets `notsup`.

`trace:session_info/1` lists the sessions that trace a process, a port or a
function, or that have an event class on (`send`, `'receive'`,
`new_processes`, `new_ports`, `on_load`, or `all` of them), oldest session
first and the legacy one last, as `trace_info` answers without a session. A
function's list gives its local breakpoints' sessions, then its `global`
one's. Another process answers for itself, as it does for `trace_info/2`.

`erlang:trace_delivered/1` returns a fresh reference, then posts a barrier to
every scheduler, as OTP's `trace_delivered_1` does. Each scheduler
acknowledges between turns, after the trace messages of every turn it already
ran were routed. The last one sends `{trace_delivered, Tracee, Ref}`. `all`
and local pids, live or dead, are valid targets. Other atoms and non-pids raise
`badarg`.

Trace destinations can be:

- a process, which receives ordinary trace messages in its mailbox;
- the linked-in IP trace driver, using the framing expected by
  `dbg:trace_client(ip, ...)`; or
- a bytecode module through DREAM's additive module-tracer extension.

OTP module tracers are NIF-backed. DREAM additionally permits a BEAM module
with `enabled/3` and `trace/5` callbacks. `enabled/3` returns `trace`,
`discard`, or `remove`; callback exceptions and unknown verdicts drop the
event. This extension does not change the standard process- or port-tracer
paths.

The IP trace driver sends external-term binaries as `[operation][size][term]`
frames. Its bounded queue coalesces dropped-event reports, and a disconnected
client returns the driver to listening state instead of changing the active
trace registration.

### Sequential tracing

Sequential trace tokens are detached values carried on the message envelope.
Local sends preserve the token through mailbox insertion. Distributed sends
use the `_TT` distribution opcodes, and receivers restore the token before the
message becomes visible. This ordering matters: normal receive tracing and
sequential receive tracing both describe the same visibility point.

Send, receive, and explicit print events are delivered to the VM's system
sequential tracer. Token state remains per process; the registered tracer is
per VM.

### System monitors and profiles

The monitor registry accepts and reads back the standard options:
`long_gc`, `long_schedule`, `large_heap`, `long_message_queue`, `busy_port`,
and `busy_dist_port`. Queue thresholds are edge-triggered. Local port pressure
and distribution queue pressure both feed live events; distribution pressure
also parks and resumes affected senders.

`system_profile/2` emits `runnable_procs` and `scheduler` activity. Delivery
is routed asynchronously to the profiler's current scheduler and does not run
the profiler in the emitting process's slot. The profiler does not report its
own runnable transitions.

`runnable_ports` reports each signal a process runs in line on an open port
(command, control, call, info, connect, close, exit, a new link, unlink,
monitor, demonitor) as the port going `active` and then `inactive`. With
`exclusive` and `runnable_procs`, the caller goes `inactive` before the pair
and `active` after it (`try_imm_drv_call`, io.c). `PortCallProfile` in
`trace_ops` reports these at each call site. A relaxed flag on the directory
keeps a site from reading the profile settings while no profile wants port
calls. Port work the host runs on its own, such as output from a spawned
program or a queued write, has no run-queue transition, and DREAM does not
synthesize an event for it.

### Process introspection

Process metadata that is stable outside execution lives in the Store-owned
`Process`. Live interpreter state lives beside it in the resident's `Task`.
A cross-process `process_info` request therefore suspends the caller, routes a
typed request to the target's fixed owner, and resumes after a typed reply.
Blocked receives, async BIF traps, target exit, caller cancellation, and
code-purge epochs are part of that protocol. A future consuming owner-granted
transfer must preserve the same one-reply and cancellation law across its
handoff.

The complete ownership and failure model lives in [process introspection and
scheduler ownership](observability-o4-introspection.md).

### Runtime statistics

`RuntimeMetrics` is created with the VM and shared by its schedulers. It
accounts for wall clock, reductions, context switches, garbage collection,
I/O, run queues, active tasks, scheduler wall time, and microstate accounting.
Scheduler-facing values are based on the configured VM topology rather than
host-global state.

Some counters differ because DREAM's runtime model differs:

- `runtime` currently measures elapsed runtime rather than scheduler CPU time;
- `context_switches` is based on the resident population rather than an
  exact dispatch counter;
- reclaimed GC words do not yet include every boxed payload word; and
- I/O counts console, port, and native inet traffic, while file and
  `prim_socket` traffic remain outside the counter.

Microstate accounting reports the scheduler states DREAM actually has:
`aux`, `emulator`, `gc`, `sleep`, and `other`. It does not invent OTP
`check_io` or port-thread states for host tasks that do not run on a BEAM
scheduler.

`system_info/1` supplies the topology and runtime metadata used by OTP tools.
Scheduler-facing values describe the configured VM rather than the host as a
whole.

### `sys` and runtime tools

`sys` is ordinary OTP code rather than a DREAM-specific BIF surface. Its
requests traverse the real mailbox and process-state paths. Differential
coverage exercises `get_status`, `get_state`, state replacement, and standard
OTP behaviors.

The current attachment story is:

| Tool | Attachment path |
| --- | --- |
| `dbg` | Process tracers and the IP trace driver work end to end; the file trace driver is not implemented |
| `tprof`, `cprof`, `eprof` | Count, time, and memory breakpoint data use the shared trace registry |
| `fprof` | Process-tracer analysis works; file-backed convenience entry points need the file trace driver |
| `recon_trace`, `redbug` | Their underlying trace and introspection surfaces are present; the community packages are not bundled |
| `observer_backend`, `etop` | Their non-GUI data paths run against DREAM and have differential coverage |
| Observer GUI | The wx frontend is not bundled; a remote frontend can use the standard backend surface |

## Ownership and delivery

| State | Owner |
| --- | --- |
| System monitor and profile settings, trace sessions, system sequential tracer | Per-VM `TraceRegistry` and `PidSlotDirectory` in `dreamvm-core-actor` |
| Trace flags, process tracer, sequential token | Process control block |
| Call/return and exception trace state | Live `ProcessImpl` on the owning scheduler |
| Pattern evaluation and semantic call events | Interpreter |
| Scheduling, GC, monitor, profile, and routed tracer delivery | Scheduler |
| IP trace-driver queue and listener | `dreamvm-port` |
| Distributed sequential tokens and busy-distribution events | `dreamvm-node` and distribution codecs |
| Statistics counters | Per-VM `RuntimeMetrics` and scheduler-local accumulators |

Emit sites first use cheap flags to avoid constructing terms when no observer
can receive them. Any cross-scheduler delivery uses the same directory-aware
routing as ordinary process messages and reaches the target's fixed owner.
Tracing never waits for a tracer process to run.

## Failure and lifecycle behavior

- A dead process tracer causes the event to be dropped; it does not fail the
  traced process.
- IP trace output is bounded. Queue overflow is reported through coalesced
  drop records rather than unbounded memory growth.
- Replacing or clearing a system monitor, profiler, or sequential tracer is a
  per-VM registry operation and returns the standard previous-registration
  shape.
- Module-tracer callback failures are contained to the trace event.
- Cross-process introspection completes on success, target exit, caller
  cancellation, or purge invalidation. It does not leave the caller parked
  indefinitely. A future owner-granted transfer must preserve that terminal
  completion law.
- Trace and profile terms are detached before they cross process or scheduler
  ownership boundaries.

Malformed trace-pattern option lists return `badarg` before changing the
session. This includes unknown entries, improper tails, malformed meta-tracer
tuples, and conflicting global and breakpoint scopes.

## Known compatibility limits

The durable work items are kept in the [project
backlog](../../process/backlog.md). The limits that affect this design are:

- Send and receive match specs filter admitted events through the shared TRACE
  evaluator. Send trace-changing actions retain the originating session and
  program selection, then use its post-program flags and tracer. The accepted
  process and built-in `erl_tracer` tuple replacements target the triggering
  event too. Removal of the originating association during evaluation remains
  unqualified and is an explicit refusal instead of stale-destination delivery.
- A traced port reports its `ports`, `send`, and `'receive'` events, and
  `new_ports` defaults reach every port opened afterwards. A process traced
  with `running` or `running_procs` reports `in` and `out` with the function it
  is in at each turn, and with `exiting` it reports `out_exited` last. A process
  that is killed while it waits is scheduled in first. A yielding BIF does not
  yet name itself in these events. With `scheduler_id`, every trace message
  carries the scheduler that made it, after any match-spec result and before
  the timestamp, and a tracer module receives it as `scheduler_id` in its
  options map. A process's scheduler is its home; a port's is that of the
  scheduler thread running the port signal, or for work a host thread does,
  that of the process the event names. The `running_ports` flag is stored and
  read back without its event behavior.
- Custom meta tracer modules use the mandatory `enabled/3` and `trace/5`
  callbacks. The optional meta callback ABI has no accepted compatibility
  proof yet.
- A few match-spec edge semantics remain: enable/disable actions that reshape
  the current event take effect on the next event, three-argument trace actions
  resolve only PID targets, and uncaught exception tracing does not cover every
  `exit/1` or synchronous apply boundary.
- Per-process flag unioning means a session's `silent` or timestamp choice can
  affect another session firing for the same process.
- `cpu_timestamp` is deliberately rejected; DREAM does not claim a compatible
  CPU timestamp source.
- `lcnt` has no meaningful target because DREAM does not have OTP-shaped lock
  classes to count.

These are compatibility boundaries, not permission to approximate silently.
New work should either match the pinned OTP behavior or reject the unsupported
case clearly.

## Verification

The committed trace oracle is generated by the pinned OTP and replayed through
DREAM. Verify its provenance without changing it:

```bash
cargo xtask gen-trace-oracle
cargo xtask check-trace-oracle
cargo nextest run -p dreamvm-sched --test trace_oracle
```

Use `cargo xtask gen-trace-oracle --write` only when deliberately updating the
pinned oracle. Review the generated term shapes before committing them.

Focused suites cover the other ownership boundaries:

```bash
cargo nextest run -p dreamvm-sched \
  --test process_info_cross_oracle \
  --test statistics_profile_oracle

cargo nextest run -p dreamvm \
  --test dbg_tracer_probe \
  --test tprof_differential_probe \
  --test cprof_differential_probe \
  --test eprof_differential_probe \
  --test fprof_differential_probe
```

The scheduler, node, port, and CLI test suites carry the live busy-port,
sequential-trace, IP-tracer, `observer_backend`, and `etop` cases. Follow the
[working loop](../../process/loop.md) for branch-checkpoint,
integrated-candidate, and release validation.

When compatibility is unclear, use the pinned OTP source as the authority:

- `erts/emulator/beam/erl_bif_trace.c` for BIF parsing and registration;
- `erts/emulator/beam/erl_trace.c` for trace and profile delivery;
- `erts/emulator/beam/erl_port_task.c` for port scheduling semantics;
- `erts/preloaded/src/erlang.erl` and `erts/preloaded/src/erts_internal.erl`
  for public wrappers; and
- `lib/stdlib/src/dbg.erl`, `sys.erl`, and the profiler modules for tool
  behavior.
