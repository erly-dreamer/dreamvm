# Profiling on DREAM

To find which BEAM function a request spends time in, run an OTP profiler
on a repeatable workload. Erlang and Elixir callers share those profilers.
If the work crosses into Rust, Linux `perf` can sample native stacks in the
same OS process.

- [Choose a profiler](#choosing-a-profiler) and [check support](#current-support)
- [Count calls and measure time or allocations with tprof](#tprof)
- [Trace a call graph with fprof](#fprof) or [use a file trace](#file-traces)
- [Trace selected live processes](#dbg-recon_trace-and-redbug)
- [Sample native code with Linux perf](#native-os-profiling-on-linux-perf)

## Current support

| Tool | What you can measure |
| --- | --- |
| `tprof` | Call counts, execution time, and [process heap allocations](#allocation-totals-under-call_memory). |
| `cprof` | Function call counts across processes. |
| `eprof` | Call counts and time for selected processes. Its report covers modules visible to `code:all_loaded/0`. |
| `fprof` | Caller and callee relationships, own time, and accumulated time using a tracer process or a nonwrapping regular file. |
| `dbg` | Calls and messages matching a trace pattern, delivered to a tracer process. |
| `recon_trace` and `redbug` | Live tracing through the process-tracer interface. Install these community packages with your application. |

From an Elixir shell or Mix project you can call the OTP modules directly.
Mix also wraps them in tasks. For example, run the same expression under
each profiler to compare what its report shows.

```console
$ dreamvm mix profile.tprof -e 'MapSet.new(1..3)'
$ dreamvm mix profile.cprof -e 'MapSet.new(1..3)'
$ dreamvm mix profile.eprof -e 'MapSet.new(1..3)'
```

Look up options with `dreamvm mix help profile.tprof` (or the corresponding
task name). For a worked example using scheduler wait measurements to choose
what to profile, follow [Profiling and tuning](../../guides/observability-and-debugging/02-profiling-and-tuning.md).

## `tprof`

This Elixir expression profiles one function. In the pattern, `MapSet` is
the module, `:new` is the function name, and `1` is the number of arguments.

```elixir
:tprof.profile(
  fn -> Enum.each(1..5, fn _ -> MapSet.new(1..3) end) end,
  %{pattern: {MapSet, :new, 1}, type: :call_count}
)
```

Look for five calls to `MapSet.new/1` in the combined table. Moving the
construction outside the loop, but still inside the profiled function,
reduces the count to one.

The default report prints the table and returns `:ok`. Set `report: :return`
in the options map to receive `{result, profile}`, then render the profile
with `:tprof.format(:tprof.inspect(profile))`. The `:call_time` and
`:call_memory` types report microseconds and heap words, respectively, and
group their results by process by default.

### Allocation totals under `:call_memory`

`Words` counts allocations on the profiled process's heap by both BEAM
bytecode and native built-ins. For example,
`lists:duplicate(4, a)` builds a list on that heap, so the call records
allocation even when DREAM handles it in native code. Returning an existing
atom from `persistent_term:get/1` can record a call with zero words.

`tprof` omits zero-word entries from its memory report. If a function is
missing, use `:call_count` with the same pattern to see whether it ran.
Off-heap storage such as DREAM's process dictionary can grow without adding
to the process heap total. For a memory incident, compare the profile with
the node's [memory and mailbox measurements](diagnostics.md#memory-keeps-growing).

## `cprof`

`cprof` is useful when call counts are enough and low overhead matters:

```elixir
:cprof.start()
result = MapSet.new(1..3)
:cprof.pause()
IO.inspect(:cprof.analyse(MapSet))
:cprof.stop()
result
```

Pausing the counters before printing the report keeps the reporting work
out of the measurement. Look in the module breakdown for `new/1`.

## `eprof`

`eprof` profiles calls made by a set of processes and reports both counts and
elapsed time:

```elixir
:eprof.start()
:eprof.start_profiling([self()])
MapSet.new(1..3)
:eprof.stop_profiling()
:eprof.analyze()
:eprof.stop()
```

The report associates each function with calls and elapsed time. Here the
selected process is the shell process evaluating the expression. For work
performed by a separate server, include that server's pid in the profile.

## `fprof`

A tracer process collects call and return events inside the VM. In an Elixir
shell, pass the tracer to `:fprof.apply/3` so it brackets the work you want
in the call graph.

```elixir
{:ok, tracer} = :fprof.profile([:start])
:fprof.apply(fn -> MapSet.new(1..3) end, [], tracer: tracer)
:fprof.analyse()
```

The bundled Mix task uses a tracer process by default. This command runs
without a Mix project:

```console
$ dreamvm mix profile.fprof -e 'Enum.each(1..5, fn _ -> MapSet.new(1..3) end)' --callers
```

The report includes `MapSet.new/1` with `CNT` equal to 5. Omit `--callers` for
the flat report, or use `--sort acc` or `--sort own` to select the ordering.
Consult the OTP `fprof` documentation for process and destination options.

### `fprof` report accuracy

`fprof` reconstructs its call graph from call and return trace events.
Read `OWN` for time spent in the function itself and `ACC` for time including
its callees. If `ACC` is large and `OWN` is small, follow the expensive child
call. Times vary from run to run, even for the same input.

If a helper is missing or a call count looks wrong, profile the same workload
with `cprof` or `tprof` in `:call_count` mode. Include the input and both
reports when reporting a difference, especially if a call crosses into Rust.

### File traces

Pass `--trace-to-file` to have Mix collect the trace in a temporary regular
file before analysis. Mix removes that file after generating the report.

```console
$ dreamvm mix profile.fprof -e 'Enum.each(1..5, fn _ -> MapSet.new(1..3) end)' --callers --trace-to-file
```

Nonwrapping regular files support ordinary writes, flush, close, and readback.
Flush completes the writes; it does not promise `fsync` durability. Wrapping
trace files and special-file destinations are unsupported. Name-registration,
unregistration, and process-exit events support a Port on another scheduler
home. `trace_delivered` does not establish that unfinished Port trace encoding
has completed. The report-accuracy limits above also apply to file traces.

## `dbg`, `recon_trace`, and `redbug`

A trace session selects the processes, functions, and events you want to
observe. A tracer process receives matching events as messages.
With `running`, intermediate scheduling episodes appear as `out,in` pairs.
Normal return and uncaught exceptions leave a final `in` event without a
trailing `out`. The separate `exiting` flag selects exit-scheduling events.

Use session process selectors to configure processes across scheduler homes:

```erlang
Session = trace:session_create(my_trace, self(), #{budget => {max_queue, 2000}}),
Matched = trace:process(Session, existing, true, [call]),
trace:function(Session, {my_module, work, 1}, true, [local]).
```

Pass `#{budget => {max_queue, N}}` (or `[{budget, {max_queue, N}}]`) to
`trace:session_create/3` to drop a session's trace events while its tracer
process holds `N` messages. Each scheduler admits an event against the
tracer's mailbox length sampled in its current turn plus the events that
turn already produced for it, without reserving room from other
schedulers, so the tracer can receive up to `N` per scheduler running
traced processes before it reads. Call, return, send, receive, spawn, and
link events are budgeted; exit, scheduling, garbage-collection, port, and
sequential trace events, and tracer ports and tracer modules, are not. Query
`trace:info(Session, trace, dropped)` or `trace:session_info(Session)` to
inspect the dropped count and configured queue limit.

To sample scheduler queues, mailboxes, and tracked native heap usage, call
`dreamvm:top()` in the node's Erlang shell. From the daemon host, use
`dreamvm top --node NODE --cookie-file FILE --sort mailbox`. The
[live inspection walkthrough](../../guides/observability-and-debugging/01-metrics-logging-and-top.md)
shows how to compare two samples from the same worker.

Bulk selectors configure processes and ports across all scheduler homes:

- In `trace:process/4`, `existing` alters current processes and `all` also sets
  defaults for future processes (conflicting tracers are skipped; disabling
  `existing` leaves future defaults intact while disabling `all` clears them;
  an empty flag list affects no process).
- In `trace:port/4`, `existing` alters current ports and `all` sets defaults
  for future ports (validating against port-tracee flags such as `ports`,
  `send`, and `receive`).
- In legacy `erlang:trace/3`, `processes`, `existing_processes`, `ports`, and
  `existing_ports` configure the corresponding domain; `all` and `existing`
  configure both processes and ports, returning the combined count of affected
  entities.
- Future-only targets `new`, `new_processes`, and `new_ports` update defaults
  for subsequent process spawns or port creations.

Destroy a session when finished with `trace:session_destroy(Session)`. To
remove an exact Port's trace association without closing the Port, clear all of
its flags:

```erlang
1 = erlang:trace(Port, false, [all]),
{flags, []} = erlang:trace_info(Port, flags).
```

Use `trace:port(Session, Port, false, [all])` to clear a session association.

### Trace match specifications and sequential tracing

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
default session). A send pattern matches `[Destination, Message]` and a receive
pattern matches `[Node, Sender, Message]`:

```erlang
erlang:trace_pattern(send, [{['_', hit], [], [{message, tagged}]}], []).
```

Match-specification and sequential-tracing details:

- **`{caller}` tail-call collapse:** `{message, {caller}}` resolves to the
  nearest surviving return frame (collapsing tail calls as on OTP) and returns
  `undefined` when called directly from the process entry point.
- A trace match specification can include `{message, {process_dump}}` to
  attach the traced process's stack dump to the event. In a live shell,
  `process_info(Pid, backtrace)` retrieves a stack summary on demand.
- **Nesting bound:** Match specifications deeper than `4,096` levels raise
  `error:system_limit`, counting nested lists, tuples, and maps throughout the
  specification (including inside `{const, Value}`; sibling elements share one
  level).
- **Session tracer replacement:** Default-session send patterns support
  changing the tracer with `{trace, [], {const, [{tracer, OtherPid}]}}`. Named
  sessions reject in-action tracer replacement, and receive patterns reject
  trace-changing actions at installation.
- **Sequential tracing across distributed spawns:** Install a system tracer on
  each node (`seq_trace:set_system_tracer(Tracer)`), configure
  `seq_trace:set_token(label | send | 'receive', ...)`, and issue
  `spawn_request/5`. Accepted children inherit the token label (tuples, lists,
  binaries, floats, big integers, or references, surviving GC) and their
  replies continue the serial clock. Compare event order per node tracer rather
  than expecting one global cross-node order.

### Additional trace and inspection contracts

- **`trace:send/3` and `trace:recv/3`:** Both start unconditional
  (`trace:info(Session, send, match_spec)` returns `true`, and replacing a
  pattern returns `1`).
- **`trace:session_info/1`:** Lists active sessions oldest-first with the
  legacy session last (and local before global breakpoints when querying MFAs).
- **`erlang:trace_delivered/1`:** Accepts `all` or a local live or dead pid and
  delivers `{trace_delivered, Tracee, Ref}` once prior trace messages have been
  queued; invalid targets raise `badarg`.
- **`dbg:trace_client(ip, ...)`:** Uses DREAM's linked-in IP trace driver with
  OTP's `[operation][size][term]` framing and a bounded queue that emits
  coalesced drop reports under overload. When a client disconnects, the driver
  returns cleanly to its listening state.
- **`observer_backend` and `etop`:** Both non-GUI data collection backends
  auto-load and work without wx.
- **Unsupported timing/lock tools:** `cpu_timestamp` trace flags and `lcnt`
  lock-counting instrumentation are not supported (matching a non-lock-counting
  build).

One separate limitation remains in `recon_alloc`: DREAM does not expose OTP's
`alloc_util` carrier accounting because Rust's allocator does not have the same
internal model. This affects allocator reports, not `recon_trace` call tracing.
`erlang:system_info({allocator, A})` and `{allocator_sizes, A}` answer for a
single allocator name or a list of them, matching OTP's shape, but the
per-allocator instance carries only carrier totals with no per-block-type
`blocks` list. `erts_debug:alloc_blocks_size/1` therefore answers `undefined`
rather than a byte count, matching an OTP build with no allocator
instrumentation.

`erlang:system_info(procs)` returns a formatted table of resident processes
across all scheduler homes, sorted deterministically by PID and accounting for
the calling process's active heap live words.

`erlang:system_info(info)` returns a binary runtime diagnostic. Unknown memory
and allocated-area totals are omitted. Its `dream_runtime` section reports
current process, atom, port, and scheduler counts, sampled individually; these
are not byte totals. The allocator section describes the static Rust global
allocator capability.

## Choosing a profiler

- Start with `tprof` when you want counts, time, or allocation data from one
  tool.
- Use `cprof` for inexpensive function call counts.
- Use `eprof` when the set of processes being profiled is the useful boundary.
- Use `fprof` to follow an expensive call from a caller into its callees.
- Use `dbg`, `recon_trace`, or `redbug` for targeted live tracing rather than a
  whole-run profile.
- Use `:timer.tc/1,2,3` for a small, explicit wall-clock measurement.

For a before-and-after comparison, keep the input, concurrency, and node
settings fixed. Once you've found a costly call, repeat the workload without
profiling to measure the effect on the request itself.

## Native OS profiling on Linux (`perf`)

Build a binary with debug symbols and frame pointers so Linux `perf` can
identify Rust functions on the stack. Start that build, then set `APP_PID`
to its OS process ID and drive the workload during the ten-second sample.

```console
$ CARGO_PROFILE_RELEASE_DEBUG=1 RUSTFLAGS="-C force-frame-pointers=yes" dreamvm build
$ perf record -F 99 -e cycles:u --call-graph fp -p "$APP_PID" -- sleep 10
$ perf report --no-inline
```

Look for a function that appears repeatedly beneath the costly call.
`--no-inline` keeps the report focused on physical stack frames and avoids
expensive inline-symbol expansion on large Rust binaries.
