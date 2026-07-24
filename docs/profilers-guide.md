# Profiling on DREAM

DREAM runs the profiling modules included with its pinned OTP release. Most of
the common profilers now work through their ordinary Erlang or Elixir APIs. The
main exception is `fprof`'s file-backed trace mode.

For logging, crash reports, runtime statistics, and tracing outside a profiler,
see [Operator observability](operator-observability.md).

## Current support

| Tool | Status | Notes |
| --- | --- | --- |
| `tprof` | Supported | Call counts, time, and memory are covered by an OTP differential test. |
| `cprof` | Supported | Call-count reports are covered by an OTP differential test. |
| `eprof` | Supported | Per-process call counts and time are covered by an OTP differential test. |
| `fprof` with a tracer process | Supported | The in-memory profile, trace, and analysis pipeline is covered by an OTP differential test. |
| `fprof:apply/3` and file traces | Not yet supported | These require the `trace_file_drv` linked-in driver. |
| `dbg` with a process tracer | Supported | Session setup, patterns, and trace delivery are covered end to end. |
| `recon_trace` and `redbug` | Runtime support available | Their process-tracer path works; the community packages are not bundled with DREAM. |

The corresponding Mix tasks use these OTP modules. Invoke them through the
DREAM executable unless you installed the optional tool links:

```console
dreamvm mix profile.tprof -e 'MyModule.work()'
dreamvm mix profile.cprof -e 'MyModule.work()'
dreamvm mix profile.eprof -e 'MyModule.work()'
```

Use `dreamvm mix help TASK` for the options provided by the Elixir version
bundled into the selected runtime profile.

## `tprof`

`tprof` is the best general-purpose starting point. It can collect call counts,
time, or memory from one interface:

```elixir
profile =
  :tprof.profile(
    fn -> MyModule.work() end,
    pattern: {MyModule, :_, :_},
    type: :call_count
  )

:tprof.format(:tprof.analyze(profile))
```

The `:call_time` and `:call_memory` types use the same API. Counts and report
shape are deterministic; elapsed time and allocated words naturally vary with
the host and workload.

`:tprof.analyze/1` returns the per-MFA measurement, one entry per profiled
function (`{Module, Function, Arity}` keyed to a call count for `:call_count`,
to microseconds for `:call_time`, to words for `:call_memory`).
`:tprof.format/1` renders those entries as a per-process table of function and
measurement, so a successful run produces one table row per profiled MFA rather
than a single aggregate. Confirm that row count and the function names match the
intended `pattern` before reading any timing or allocation total.

DREAM verifies the real OTP `tprof.beam` module against the pinned reference VM
by an OTP differential test.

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

`eprof` profiles calls made by a selected set of processes and reports both
counts and elapsed time:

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

`fprof` has two trace sinks. Their status differs.

The tracer-process path works. It keeps the trace stream inside the VM and can
produce the usual call-graph analysis:

```elixir
{:ok, tracer} = :fprof.profile([:start])
:ok = :fprof.trace([:start, {:tracer, tracer}, {:procs, [self()]}])
MyModule.work()
:ok = :fprof.trace([:stop])
:ok = :fprof.analyse()
```

Consult the OTP `fprof` documentation for the exact process and destination
options for your workload. An OTP differential test verifies this path,
including call events, `return_to` events, tracer delivery, and report analysis.

The file-backed path does not work yet. `fprof:apply/3` forces a file trace
through `dbg:trace_port(file, ...)`, which opens OTP's `trace_file_drv`
linked-in driver. DREAM does not currently implement that driver. The standard
`mix profile.fprof` flow depends on this path, so use `tprof`, `eprof`, or the
explicit tracer-process form for now.

## `dbg`, `recon_trace`, and `redbug`

DREAM supports trace sessions, match specifications, and delivery to a tracer
process. This is the VM behavior used by `dbg`, `recon_trace`, and `redbug`.
The `dbg` path is checked by a dedicated tracer probe and the scheduler's trace
differential tests.

`recon` and `redbug` are community packages rather than OTP applications. Add
them to the Mix or rebar3 project in the usual way. DREAM's standard test suite
does not fetch packages from Hex, so it verifies the underlying process-tracer
protocol rather than those package front ends. The VM-side process-tracer
blocker described in older DREAM documentation has been fixed; maintained
package-level acceptance coverage is still needed.

One separate limitation remains in `recon_alloc`: DREAM does not expose OTP's
`alloc_util` carrier accounting because Rust's allocator does not have the same
internal model. This affects allocator reports, not `recon_trace` call tracing.

## Choosing a profiler

- Start with `tprof` when you want counts, time, or allocation data from one
  tool.
- Use `cprof` for inexpensive call-count sampling.
- Use `eprof` when the set of processes being profiled is the useful boundary.
- Use the tracer-process form of `fprof` when you need its call graph.
- Use `dbg`, `recon_trace`, or `redbug` for targeted live tracing rather than a
  whole-run profile.
- Use `:timer.tc/1,2,3` for a small, explicit wall-clock measurement.

Profiler timing is workload evidence, not a compatibility oracle. Compare
stable report structure and counts in tests; treat wall time and memory totals
as measurements from the machine that produced them.
