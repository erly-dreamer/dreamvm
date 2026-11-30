# Profiling on DREAM

DREAM runs the profiling modules included with its pinned OTP release. Most of
the common profilers work through their ordinary Erlang or Elixir APIs.
`fprof` supports both tracer processes and nonwrapping regular-file traces.

For logging, crash reports, runtime statistics, and tracing outside a profiler,
see [Operator observability](observability.md) and the
[observability guide](../../guides/observability.md).

## Current support

| Tool | Status | Notes |
| --- | --- | --- |
| `tprof` | Supported | Call counts and time match OTP. `:call_memory` counts every call but only totals words allocated by bytecode; see [Allocation totals](#allocation-totals-under-call_memory). |
| `cprof` | Supported | Call-count reports are covered by an OTP differential test. |
| `eprof` | Supported | Per-process call counts and time are covered by an OTP differential test. |
| `fprof` with a tracer process | Supported for covered workflows | Profile expressions or scripts, expand callers, and sort by accumulated or own time; see [Report accuracy](#fprof-report-accuracy). |
| `fprof:apply/3` and file traces | Supported for nonwrapping regular files | Use `--trace-to-file` in Mix; see [File traces](#file-traces). |
| `dbg` with a process tracer | Supported | Session setup, patterns, and trace delivery are covered end to end. |
| `recon_trace` and `redbug` | Runtime support available | Their process-tracer path works; the community packages are not bundled with DREAM. |

Whole-VM profilers (`eprof`, `cprof`, `tprof`) walk every loaded module,
including DREAM's runtime support modules, which answer `module_info/0,1` like
any compiled module.

The corresponding Mix tasks use these OTP modules. Invoke them through the
DREAM executable unless you installed the optional tool links:

```console
$ dreamvm mix profile.tprof -e 'MyModule.work()'
$ dreamvm mix profile.cprof -e 'MyModule.work()'
$ dreamvm mix profile.eprof -e 'MyModule.work()'
```

Use `dreamvm mix help TASK` for the options provided by the Elixir version
bundled into the active runtime profile.

## `tprof`

`tprof` is the best general-purpose starting point. It can collect call counts,
time, or memory from one interface:

```elixir
:tprof.profile(
  fn -> MyModule.work() end,
  %{pattern: {MyModule, :_, :_}, type: :call_count}
)
```

For `:call_count` this prints one combined table, with counts summed across
processes, and returns
`:ok`. Pass `report: :return` to get `{result, profile}` back instead, then
render it with `:tprof.format(:tprof.inspect(profile))` or inspect it with
`:tprof.inspect/3`.

The `:call_time` and `:call_memory` types use the same API. Counts and report
shape are deterministic; elapsed time and allocated words naturally vary with
the host and workload.

Each row is one profiled function with its call count (`:call_count`),
microseconds (`:call_time`), or words (`:call_memory`). A successful run
produces one row per profiled function (with the default per-process report,
each process gets its own table). Confirm
that the row count and function names match the intended `pattern` before
reading any timing or allocation total.

DREAM verifies the real OTP `tprof.beam` module against the pinned reference VM
by an OTP differential test.

### Allocation totals under `:call_memory`

The `Calls` column of a `:call_memory` profile is exact. The `Words` column
counts only heap words allocated by Erlang or Elixir bytecode. Functions that
build their result inside a built-in function (such as `integer_to_binary/1`,
`binary:copy/2`, and most of `lists`, `maps`, and `sets`) report zero words on
DREAM where OTP reports the real total.

Zero-word entries are dropped from the report, so a profile whose
allocation happens entirely inside built-ins comes back as an empty table
rather than a table of zeroes. `Enum.each(1..5, &Integer.to_string/1)` is such
a workload.

Use `:call_count` or `:call_time` when you need a complete function list, and
read `:call_memory` totals as a lower bound that covers your own code rather
than the whole call graph.

## `cprof`

`cprof` is useful when call counts are enough and low overhead matters:

```elixir
:cprof.start()
result = MyModule.work()
:cprof.pause()
IO.inspect(:cprof.analyse(MyModule))
:cprof.stop()
result
```

The differential coverage is an OTP differential test.

## `eprof`

`eprof` profiles calls made by a set of processes and reports both counts and
elapsed time:

```elixir
:eprof.start()
:eprof.start_profiling([self()])
MyModule.work()
:eprof.stop_profiling()
:eprof.analyze()
:eprof.stop()
```

DREAM implements the per-MFA `call_time` accounting and process-tracer behavior
used by the OTP module. An OTP differential test runs the real module and
compares its deterministic counts with OTP.

## `fprof`

`fprof` can send trace events to a process or a file.

The tracer-process path works. It keeps the trace stream inside the VM and can
produce the usual call-graph analysis:

```elixir
{:ok, tracer} = :fprof.profile([:start])
:ok = :fprof.trace([:start, {:tracer, tracer}, {:procs, [self()]}])
MyModule.work()
:ok = :fprof.trace([:stop])
:ok = :fprof.analyse()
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
For the example above, `CNT` is 5 and the `ACC` and `OWN` values are
nonnegative. `ACC` includes time in callees; `OWN` covers the function's own
execution. These values are measurements of the current run, not expected
matches for OTP's elapsed times. Complete trace-stream and callgraph parity
remain unqualified for arbitrary workloads.

Missing helper calls, incorrect counts, or mismatched returns are compatibility
issues, including when native code implements the operation. A shorter report
is not inherently valid. Use an independent call-count profile from `cprof`,
`eprof`, or `tprof` with `:call_count` when investigating an unexpected report,
and include the workload when reporting a difference.

### File traces

Add `--trace-to-file` to save the trace through OTP's `trace_file_drv`
interface before analysis:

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

DREAM supports trace sessions, match specifications, and delivery to a tracer
process. This is the VM behavior used by `dbg`, `recon_trace`, and `redbug`.
The `dbg` path is checked by a dedicated tracer probe and the scheduler's trace
differential tests.

With `running`, intermediate scheduling episodes appear as `out,in` pairs.
Normal return and uncaught exceptions leave a final `in` event without a
trailing `out`. The separate `exiting` flag selects exit-scheduling events.

Use session process selectors to configure processes across scheduler homes:

```erlang
Session = trace:session_create(my_trace, self(), #{budget => {max_queue, 2000}}),
Matched = trace:process(Session, existing, true, [call, running_ports]),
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

For combined BEAM scheduler, process mailbox, and tracked native heap
sampling without configuring trace sessions, run `dreamvm:top/0,1` inside
the VM or `dreamvm top [--native] [--sort executing|memory|mailbox]` from the
CLI.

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
- **`{process_dump}` and `backtrace`:** DREAM accepts `{process_dump}` as a
  standalone action in call and send trace patterns and discards it. Using it
  as a value (such as `{message, {process_dump}}`) is unsupported: the event is
  still traced as a plain match with no message. Use
  `process_info(Pid, backtrace)` for a readable stack summary.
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

`recon` and `redbug` are community packages rather than OTP applications. Add
them to the Mix or rebar3 project in the usual way. DREAM's standard test suite
does not fetch packages from Hex, so it verifies the underlying process-tracer
protocol rather than those package front ends.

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
- Use `cprof` for inexpensive call-count sampling.
- Use `eprof` when the set of processes being profiled is the useful boundary.
- Use the tracer-process form of `fprof` when you need its call graph, keeping
  the covered-workflow and complete-stream limits above in mind.
- Use `dbg`, `recon_trace`, or `redbug` for targeted live tracing rather than a
  whole-run profile.
- Use `:timer.tc/1,2,3` for a small, explicit wall-clock measurement.

Profiler timing is workload evidence, not a compatibility oracle. Compare
stable report structure and counts in tests; treat wall time and memory totals
as measurements from the machine that produced them.

## Native OS profiling on Linux (`perf`)

When profiling mixed Rust and BEAM workloads (native processes, `#[bif]`
functions, or Rustler NIFs alongside BEAM execution) on Linux, use hardware
sampling with `perf` and frame pointers:

```console
$ CARGO_PROFILE_RELEASE_DEBUG=1 RUSTFLAGS="-C force-frame-pointers=yes" \
    dreamvm build
$ perf record -F 4000 -e instructions:u --call-graph fp -- ./build/my_app ...
$ perf report --no-inline
```

- Pass `--no-inline` to `perf report` on large Rust binaries with DWARF debug
  info; inline unwinding can otherwise stall report generation or inflate
  symbol attribution.
- Prefer `perf` over Valgrind tools (`callgrind`, `dhat`) on Linux, because
  Valgrind can fault on raw vDSO clock calls used by the runtime.
