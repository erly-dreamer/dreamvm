# Profiling and tuning

A token request takes twice as long under load. Did the worker do twice as
much work, or did the request spend longer waiting for its turn? Keep one
input you can repeat, along with its latency and the worker's pid. That gives
you a way to test each explanation before you change the code.

## Find out where the worker waited

While the slowdown is happening, take a snapshot from an Erlang shell on the
affected node. The path is on that node's filesystem.

```erlang
dreamvm:snapshot(#{path => <<"slow.dump.cbor">>, tier => section}).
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

`Held` counts thread permits held by `ProcessSpec::thread` workers. If it
stays at a numeric `Limit` during the slowdown, check how long those workers
keep their permits before changing the thread ceiling. A thread blocked on
I/O still holds its permit. An `unknown` size means there's no host runtime
serving that pool.

## Count the work before timing it

Try a call count with OTP's `tprof`. This small workload runs from a terminal
with DREAM's Elixir tools. `MapSet.new/1` is the Elixir function that builds
a set from one argument. Rust readers can use the same BEAM profiler when a
request enters Elixir from a Rust service.

```sh
dreamvm elixir -e '
  :tprof.profile(
    fn -> Enum.each(1..5, fn _ -> MapSet.new(1..3) end) end,
    %{pattern: {MapSet, :new, 1}, type: :call_count}
  )'
```

Look for five calls to `'Elixir.MapSet':new/1`. All five sets contain the
same three values, so the count reveals an opportunity the final value alone
can't show. Try moving `MapSet.new(1..3)` outside the loop, keeping it
inside the profiled function, and check that the count drops to one.

For your own workload, narrow the pattern to its module and switch to
`:call_time` to measure microseconds. If you're investigating allocation,
`:call_memory` counts heap words allocated by bytecode. Allocations inside
built-ins can leave an empty report even when the workload allocated memory.

Once you know which function is busy, choose a profiler by what you still
need to learn about its callers.

- Use `cprof` for inexpensive call counts across functions. Bracket the work
  with `:cprof.start()` and `:cprof.pause()`, read `:cprof.analyse(MapSet)`,
  then call `:cprof.stop()`.
- Use `eprof` for counts and time in a specific set of processes. In Elixir,
  call `:eprof.start()` and `:eprof.start_profiling([self()])` around work
  performed by the calling process. After the work, use
  `:eprof.stop_profiling()`, `:eprof.analyze()`, and `:eprof.stop()`.
- Use `fprof` when you need the caller that led into a costly function.
  The Mix task can show the call graph for the same five set constructions.

```sh
dreamvm mix profile.fprof -e 'Enum.each(1..5, fn _ -> MapSet.new(1..3) end)' --callers
```

Find `MapSet.new/1` in the call graph. Its `OWN` time covers the function's
own execution, while `ACC` includes the functions it called. A large
difference sends you one level deeper into the graph. The
[profiling reference](../../reference/operations/profiling.md) walks through
reading and saving these traces.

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
