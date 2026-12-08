# Profiling and tuning

When a request slows down under load, compare two snapshots to see whether
its worker spent the extra time waiting or executing. If execution grew,
profile one repeatable input to find the BEAM function or Rust code worth
changing. Keep the input, its latency, and the worker's process identifier
(pid) so you can test the same request after the change.

## Find out where the worker waited

While the slowdown is happening, take a snapshot on the affected DREAM node.
From the Erlang shell, give the file a path on that node's filesystem.

```erlang
dreamvm:snapshot(#{'path' => <<"slow.dump.cbor">>, tier => section}).
```

In IEx, pass the path and the level of detail as keyword options.

```elixir
DreamVM.snapshot(path: "slow.dump.cbor", tier: :section)
```

Open the file with the CLI and find the worker's pid in the wait profiles.
The same file holds an excerpt of the events around the slow request.

```sh
dreamvm inspect crashdump query --tier section --section wait_profiles slow.dump.cbor
dreamvm debug rings slow.dump.cbor --json
```

DREAM keeps a lightweight, always-on event ring called the `FlightRing` on
each scheduler. It records when a process runs, sends or receives a message,
or crosses into or out of Rust. Older events roll off as new ones arrive, so
a snapshot taken during a stall can show events you'd miss by starting a
trace after the queue clears. Check `truncations` if a row you expect is
missing.

Take a second snapshot under another filename and compare wait profiles for
the **same pid**. Look for the counter that grew while the request was slow.

| Where time grew | What to check next |
| --- | --- |
| `run_queue_wait_ns` | The worker was runnable. Compare scheduler queue depths in `top` to see who else was ready to run. |
| `receive_wait_ns` | The worker was waiting for a message. Follow the producer or reply it needed. An idle server normally spends time here too. |
| `trap_offload_wait_ns` | The worker was waiting for an operation to resume. Check which I/O or offloaded call the request made. |
| `executing_ns` | The worker occupied a scheduler. Profile a repeatable request to find which calls account for that time. |

If the request needs a Rust worker with its own OS thread, the live node can
tell you how many of those threads are already spoken for.

```erlang
#{in_flight := Held, pool_size := Limit} = dreamvm:blocking_pool_info().
```

```elixir
%{in_flight: held, pool_size: limit} = DreamVM.blocking_pool_info()
```

The first count measures thread permits held by `ProcessSpec::thread`
workers. If it stays at the pool's numeric limit, check how long those workers
keep their permits before changing the thread ceiling. A thread blocked on
I/O still holds its permit. A size of `unknown` (`:unknown` in Elixir) means there's no host runtime
serving that pool.

## Count the work before timing it

Use OTP's `tprof` to count how often a request builds the same set. Start
`dreamvm erl` or `dreamvm iex` in a new terminal and keep that shell for the
profilers below. Each pattern names a module, a function, and its number of
arguments. A Rust service that calls BEAM code can profile that function
the same way.

```erlang
{module, sets} = code:ensure_loaded(sets).
Work = fun() -> [sets:from_list([1, 2, 3]) || _ <- lists:seq(1, 5)] end.
tprof:profile(Work, #{pattern => {sets, from_list, 1}, type => call_count}).
```

```elixir
Code.ensure_loaded!(MapSet)
work = fn -> for _ <- 1..5, do: MapSet.new(1..3) end
:tprof.profile(work, %{pattern: {MapSet, :new, 1}, type: :call_count})
```

Look for five calls to `sets:from_list/1` or `MapSet.new/1`. All five sets
contain the same three values. Move the construction outside the loop but
keep it inside the profiled function, then check that the count drops to one.

For your own workload, narrow the pattern to its module and set the type to
`call_time` in Erlang or `:call_time` in Elixir to measure microseconds. For
words allocated on the profiled process's heap, use `call_memory` or
`:call_memory`. A native built-in that builds a list on that heap counts
too. Off-heap allocations add no words, and `tprof` omits zero-word rows.
If a function is missing, repeat the profile with the same pattern and
`call_count` to check whether it ran.

Use `cprof` for inexpensive call counts across functions. In the same shell,
run the steps in your language's column.

| Step | Erlang | IEx |
| --- | --- | --- |
| Start counting | `cprof:start().` | `:cprof.start()` |
| Run the request | `Work().` | `work.()` |
| Pause the counters | `cprof:pause().` | `:cprof.pause()` |
| Read the module's counts | `cprof:analyse(sets).` | `:cprof.analyse(MapSet)` |
| Stop profiling | `cprof:stop().` | `:cprof.stop()` |

Use `eprof` when you need time as well as counts for a particular process.
Here `self()` selects the process running the workload.

| Step | Erlang | IEx |
| --- | --- | --- |
| Start the profiler | `eprof:start().` | `:eprof.start()` |
| Select the process | `eprof:start_profiling([self()]).` | `:eprof.start_profiling([self()])` |
| Run the request | `Work().` | `work.()` |
| Finish the sample | `eprof:stop_profiling().` | `:eprof.stop_profiling()` |
| Read the report | `eprof:analyze().` | `:eprof.analyze()` |
| Stop the profiler | `eprof:stop().` | `:eprof.stop()` |

For a call graph, give `fprof` a tracer process to record the calls made
while the workload runs.

```erlang
{ok, Tracer} = fprof:profile([start]).
fprof:apply(Work, [], [{tracer, Tracer}]).
fprof:analyse([{callers, true}]).
```

```elixir
{:ok, tracer} = :fprof.profile([:start])
:fprof.apply(work, [], tracer: tracer)
:fprof.analyse(callers: true)
```

Find the set constructor in the call graph. Its `OWN` time covers the function's
own execution, while `ACC` includes the functions it called. A large
difference sends you one level deeper into the graph. If you prefer a Mix
task, run this command from the Mix project directory containing `mix.exs`.

```sh
dreamvm mix profile.fprof -e 'Enum.each(1..5, fn _ -> MapSet.new(1..3) end)' --callers
```

In the Mix report, find the row for the constructor and read its callers
to see which function requested those five sets. The
[profiling reference](../../reference/operations/profiling.md) explains how
to save the trace for another session.

If you need the arguments as well as a count, trace one call in your
practice shell with OTP's `dbg`. These commands start a tracer, select calls
from the current process, and stop tracing after the sample.

```erlang
dbg:tracer(), dbg:p(self(), [call]), dbg:tp(sets, from_list, 1, []).
sets:from_list([1, 2, 3]).
dbg:stop().
```

```elixir
:dbg.tracer()
:dbg.p(self(), [:call])
:dbg.tp(MapSet, :new, 1, [])
MapSet.new([1, 2, 3])
:dbg.stop()
```

The call line shows which values the constructor received. On a slow
request, that lets you check whether the repeated calls used the same input.

## Follow CPU time into Rust

If the costly BEAM call does its work in native code, sample the executable
with Linux `perf`. Build a release with debug symbols and frame pointers so
the sampled stacks have names.

```sh
CARGO_PROFILE_RELEASE_DEBUG=1 RUSTFLAGS='-C force-frame-pointers=yes' dreamvm build
```

Start the built executable and set `APP_PID` to its **OS process ID**.
The node's BEAM pids all live inside that process, so one recording can show
work across threads. Drive the same requests during the ten-second sample.

```sh
perf record -F 99 -e cycles:u --call-graph fp -p "$APP_PID" -- sleep 10
perf report --no-inline
```

Look for a Rust function that appears repeatedly beneath the expensive call.
If it accounts for many samples, you have a place to try one change. Repeat
the original request at the same concurrency with profiling off, then compare
its latency and mailbox growth. That's how you can tell whether saving work
in that function helped the caller.
