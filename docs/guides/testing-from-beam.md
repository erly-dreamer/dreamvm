# Test across the boundary from Erlang, Elixir, or Gleam

Your existing test suite keeps working. ExUnit, EUnit, and Common Test run on
DREAM the way they run on standard Erlang/OTP, and a Rust service under test
appears as an ordinary process: you monitor it, crash it, let a supervisor
restart it, and assert on what you observe. There is no test-only bridge to
learn.

This guide covers writing those tests from the BEAM side. For Rust `#[test]`
functions that drive BEAM code, clusters, and virtual time, read
[Test across the boundary from Rust](testing-from-rust.md).

## Assemble, then test

A BEAM-side test needs the Rust to be present, and Rust reaches the VM by being
compiled into the executable. So the shape is: assemble the application-specific
executable, then run your suite.

```console
dreamvm build --manifest dream.build.toml --output build/bin/dreamvm
mise exec -- mix test --no-start
```

For an Erlang project the second step is `rebar3 eunit` or `rebar3 ct`; for a
Mix project it is `mix test`. The assembled executable is also your project's
development tool, so you can drive the suite through it directly:

```console
./build/bin/dreamvm mix test
./build/bin/dreamvm elixir -e 'IO.inspect(MyApp.status())'
./build/bin/dreamvm erl -noshell -eval 'io:format("~p~n", [my_app:run()]), halt(0).'
```

Mix compiles current source into its ordinary `_build` directory, and those
paths take precedence over the bundled copy, so an edit-and-rerun loop works
normally while the linked Rust and the embedded runtime stay available.

## Assert on a Rust service like any other process

Nothing about a Rust-backed process is special to a test. It has a pid, it can
be monitored, it exits with a reason, and its supervisor replaces it:

```elixir
first_pid = SupervisedCounter.pid()
{:count, 41} = SupervisedCounter.increment(41)

monitor = Process.monitor(first_pid)

try do
  SupervisedCounter.crash()
  raise "the crash call unexpectedly returned"
catch
  :exit, _reason -> :ok
end

receive do
  {:DOWN, ^monitor, :process, ^first_pid, _reason} -> :ok
after
  1_000 -> raise "the Rust counter did not exit"
end
```

`Process.monitor/1` on a Rust process delivers a real `:DOWN`. A crash inside
the Rust service exits that process and nothing else; the caller's
`GenServer.call/2` raises the ordinary exit, and the supervisor that owns it
starts a replacement with fresh state.

Supervision is declared the way you already declare it. A Rust child is a child
spec:

```elixir
children = [
  # spawn_native/3 has the same start-link shape as an Elixir GenServer
  # child. The supervisor owns its restart policy and receives its exits.
  %{
    id: :counter,
    start: {:dreamvm, :spawn_native, [:supervised_counter, [], :counter]},
    restart: :permanent
  }
]
```

The [supervised counter example](../../examples/supervised-counter/) is exactly
this: an ExUnit case that increments a Rust counter, crashes it, waits for a
new pid, and checks that state reset. The
[Erlang](../../examples/erlang-interop/) and
[Gleam](../../examples/gleam-interop/) examples show the same service reached
from those languages.

## Test against a clean environment

A test that runs in your source tree can pass because of something in your
source tree. The examples' suites copy only the assembled executable to an
empty directory and run there, so a missing embedded module or an accidental
dependency on a loose `ebin` fails the test instead of hiding:

```elixir
clean = Path.join(System.tmp_dir!(), "my-app-#{System.unique_integer([:positive])}")
File.mkdir_p!(clean)
on_exit(fn -> File.rm_rf!(clean) end)
binary = Path.join(clean, "dreamvm")
File.cp!(assembled, binary)

{output, status} = System.cmd(binary, ["elixir", "-e", eval], cd: clean, stderr_to_stdout: true)
assert status == 0, output
```

That child process has no Erlang installation, no application source, and no
system Elixir runtime available to it.

## Compare DREAM against standard Erlang/OTP

If what you actually want to know is "does this behave the same on both
runtimes", keep one suite and run it against both, then compare observable
results rather than trusting either in isolation.

The [ported-NIF example](../../examples/ported-nif/) does this for a native
function: one unchanged Elixir wrapper and one corpus run three ways — on stock
BEAM with a Rustler `.so`, as a hand-written DREAM `#[bif]` port, and as the
same Rustler crate through DREAM's compatibility shim — asserting that all
three produce byte-identical ETF. The stock BEAM leg is the reference; DREAM
must match it.

That pattern generalizes. Record results from the runtime you trust, then
assert the other reproduces them.

## Reach DREAM's test verbs from BEAM code

DREAM has a small BEAM-visible test module, `dreamvm_test`, with an Elixir
companion `DreamVM.Test`. Two families are available today:

```erlang
dreamvm_test:freeze(),
dreamvm_test:advance(30000),   %% milliseconds
dreamvm_test:unfreeze().
```

```elixir
DreamVM.Test.Clock.freeze()
DreamVM.Test.Clock.advance(30_000)
DreamVM.Test.rust(:adder, [20, 22])
```

The clock verbs let BEAM code test a 30-second `receive … after` in
microseconds. `rust/2` calls a Rust function registered as a named double,
which is how you substitute a Rust implementation for a test without changing
the code under test.

Two limits matter before you plan around this:

**The module is capability-gated and absent by default.** On a production VM
`erlang:function_exported(dreamvm_test, freeze, 0)` is `false`,
`code:ensure_loaded/1` reports `{error, nofile}`, and calling a verb raises
`undef`. That absence is the point — a shipped VM has no test surface.

**The capability is granted when the VM is constructed, from Rust.** There is
no CLI flag or config file that turns it on, so a `mix test` run against an
assembled executable cannot enable it. These verbs are for BEAM code executing
inside a VM that a Rust test harness built with the capability — for example
Erlang or Elixir source you load with `LiveVm::start_with_virtual_clock` and
drive with `eval_erl` / `eval_ex`.

The cluster and fault-injection verbs described in
[Test across the boundary from Rust](testing-from-rust.md#stand-up-a-cluster)
have no BEAM-facing counterpart yet; they are Rust-side APIs today.

## Where to go next

- [Supervised counter example](../../examples/supervised-counter/) — the
  ExUnit crash-and-restart suite.
- [Ported NIF example](../../examples/ported-nif/) — one suite, three runtimes,
  byte-identical results.
- [Test across the boundary from Rust](testing-from-rust.md) — clusters, fault
  injection, and virtual time.
- [Known limitations](../known-limitations.md) — what DREAM does not yet do.
