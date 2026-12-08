# Run on virtual time

Test a 30-day deadline without waiting a month for the result. DREAM's
simulator runs compiled Erlang, Elixir, and Gleam bytecode on a virtual
clock. For native Rust processes such as a `TypedGenServer` or `GrainSpec`, use a
[live test](01-testing-rust-and-beam.md#receive-a-message-from-a-live-process).

## Let a timer expire

Pick either timer below and work in an empty directory, or in your Rust crate
root if you'll run the Cargo tests. In Erlang, save `nap_timer.erl`.
Its `receive after` parks the process for a duration in milliseconds, while
`total/0` collects two amounts sent by independent workers.

```erlang
-module(nap_timer).
-export([wait/1, close_month/0, total/0]).

wait(Ms) ->
    receive after Ms -> elapsed end.

close_month() ->
    elapsed = wait(65000),
    elapsed = wait(30 * 24 * 60 * 60 * 1000),
    ok.

total() ->
    Inbox = self(),
    spawn(fun() -> Inbox ! {amount, 12} end),
    spawn(fun() -> Inbox ! {amount, 30} end),
    A = receive {amount, First} -> First end,
    B = receive {amount, Second} -> Second end,
    A + B.
```

Compile it with Erlang/OTP's `erlc`. The resulting `.beam` file is the
program DREAM loads. Pass a compiled file or directory with `--pa` to
load its bytecode on each simulated node. The CLI starts the exported
`close_month/0` function (the `/0` means it takes no arguments).

```sh
erlc nap_timer.erl
dreamvm test --sim --nodes 1 --pa nap_timer.beam \
  --module nap_timer --function close_month
```

In a rebar3 project, put `nap_timer.erl` in the application's `src/`
directory and run `rebar3 as test compile`. In the simulation command above,
replace `--pa nap_timer.beam` with `--pa _build/test/lib/<app>/ebin`,
substituting your OTP application's name for `<app>`.

In Elixir, save `nap_timer.ex`. Use `Process.sleep/1` for the deadline and
capture the parent's address before spawning the two senders.

```elixir
defmodule NapTimer do
  def wait(ms) do
    Process.sleep(ms)
    :elapsed
  end

  def close_month do
    :elapsed = wait(65_000)
    :elapsed = wait(30 * 24 * 60 * 60 * 1_000)
    :ok
  end

  def total do
    inbox = self()
    spawn(fn -> send(inbox, {:amount, 12}) end)
    spawn(fn -> send(inbox, {:amount, 30}) end)
    take_amount() + take_amount()
  end

  defp take_amount do
    receive do
      {:amount, n} -> n
    end
  end
end
```

Compile the worker and copy the `Process` module from your Elixir
installation. The compiler prefixes Elixir module names with `Elixir.`,
so the CLI knows `NapTimer` as `Elixir.NapTimer`.

```sh
elixirc nap_timer.ex
cp "$(elixir -e 'IO.write(:code.which(Process))')" .
dreamvm test --sim --nodes 1 --pa Elixir.NapTimer.beam --pa Elixir.Process.beam \
  --module Elixir.NapTimer --function close_month
```

In a Mix project, run `MIX_ENV=test mix compile` and pass
`--pa _build/test/lib/<app>/ebin` with your app's name, adding
`--pa "$(elixir -e 'IO.write(:code.lib_dir(:elixir, :ebin))')"` for
standard library modules such as `Process`. Use stock `elixirc` for
ordinary Elixir code or `dreamvm elixirc` when compilation needs DREAM's
bundled modules.

By the time either command reports success, the worker has waited 65 seconds
and then another 30 days on its own clock. Each time it parked, the node
had nothing else to run, so virtual time jumped straight to the deadline.

## What the seed controls

A simulation drives 1 to 16 nodes on a single OS thread. Its 64-bit master
seed guides choices among ready scheduler queues and, when enabled, the
generation of faults. Each queue supplies its next runnable process. A
**turn** gives a process a bounded amount of work before the driver chooses
again.

```mermaid
flowchart LR
    Seed["64-bit master seed"] --> Driver["Single-threaded scheduler"]
    Driver --> Ready{"Runnable work?"}
    Ready -->|Yes| Turn["Run a process from a ready queue"]
    Turn --> Driver
    Ready -->|Idle with a deadline| Clock["Jump virtual clock to next timer or delivery"]
    Clock --> Driver
    Ready -->|Idle with no future work| Done["Stop"]
```

With the same bytecode, starting state, configuration, seed, and controlled
inputs, you can repeat a schedule. Changing the seed lets you ask a different
question. If either worker can send the first amount, does the total still
come out to 42?

## Advance virtual time from inside a scenario

From Erlang or Elixir, run the scenario with `dreamvm test --sim` and skip
the Cargo examples below. Once a worker holds a lease, its coordinator can
move the clock forward by 65 seconds with `dreamvm_sim:advance_time/1` in
Erlang or `DreamVM.Sim.advance_time/1` in Elixir.

```erlang
ok = dreamvm_sim:advance_time(65000),
receive after 1 -> ok end.
```

```elixir
:ok = DreamVM.Sim.advance_time(65_000)
Process.sleep(1)
```

The first call requests a relative jump. Waiting in the second expression
gives the scheduler a turn boundary at which to apply it and wake due timers.
A relative timeout starts when the worker arms it, so let it set its timer
before requesting the jump.

The CLI loads `dreamvm_sim` for you. To use the Elixir wrapper, copy it
from DREAM's Elixir runtime and add `--pa Elixir.DreamVM.Sim.beam` to the
command that runs your scenario.

```sh
dreamvm elixir -e '
  {DreamVM.Sim, beam, _} = :code.get_object_code(DreamVM.Sim)
  File.write!("Elixir.DreamVM.Sim.beam", beam)
'
```

## Try the same property from Cargo

Use `dreamvm-test = "0.1"` in your crate's `[dev-dependencies]` and keep
your compiled modules in its root. In `tests/nap_timer.rs`, the
`#[dreamvm_test::test(sim)]` attribute supplies a fresh single-node
`SimVm` for each run. The first test tries four seeds and the second names
two seeds explicitly.

The Rust tests use the module name returned by `load`. For the Elixir
version, load `Elixir.NapTimer.beam` wherever you see `nap_timer.beam`.
Also load `Elixir.Process.beam` with the same method before calling
`wait` or `close_month`.

```rust,test_harness,no_run
use dreamvm_test::{Atom, SimVm, TestVmError, assert_deterministic_across_seeds};

#[dreamvm_test::test(sim, schedulers = 2, seeds = 4)]
fn either_worker_can_reply_first(sim: &mut SimVm) -> Result<i64, TestVmError> {
    let timer = sim.load("nap_timer.beam")?;
    let total: i64 = sim.call(timer.as_str(), "total", (), 2_000)?;
    assert_eq!(total, 42);
    Ok(total)
}

#[test]
fn deadline_expires_for_these_seeds() {
    let outcome = assert_deterministic_across_seeds(&[7, 42], 2, |sim| {
        let timer = sim.load("nap_timer.beam").expect("load the timer");
        sim.call::<_, Atom>(timer.as_str(), "wait", (65_000_i64,), 2_000)
            .expect("timer expires")
    });
    assert_eq!(outcome.as_str(), "elapsed");
}
```

Run `cargo test --test nap_timer`. In the first test, both workers can
reach the mailbox and their amounts add up under each seed tried. In the
second, `(65_000_i64,)` passes one argument to the worker, and `2_000` budgets
scheduler turns. Those turns can span the whole 65-second timeout.

The macro runs successful cases twice per seed and compares the returned
values within and across seeds. An `Err` fails the test immediately. Use
`value` in the attribute to compare a plain return value, or return `()`
and make assertions inside the test. The explicit-seed helper compares the
entire value returned by its closure. Two runs can return the same total
even when the messages took different paths.

## Move a deadline on a cluster

With `SimCluster`, the clock belongs to the whole cluster. In a separate
file, `tests/report_cluster.rs`, run the month-end worker on the second node
and read the elapsed virtual time back from Rust. In the constructor,
`2` sets the number of schedulers per node, `42` is the seed, and the bare
name `"b"` becomes the node name `b@sim`.

```rust,test_harness,no_run
use dreamvm_test::{Atom, SimCluster, TestVmError};

#[test]
fn closing_on_b_advances_cluster_time() -> Result<(), TestVmError> {
    let mut cluster = SimCluster::new(&["a", "b"], 2, 42);
    let timer = cluster.load("nap_timer.beam")?;
    let start = cluster.virtual_ms();
    let reply: Atom = cluster.call_on("b", timer.as_str(), "close_month", (), 2_000)?;
    assert_eq!(reply.as_str(), "ok");
    assert!(cluster.virtual_ms() - start >= 65_000 + 30 * 24 * 60 * 60 * 1_000_u64);
    Ok(())
}
```

Run `cargo test --test report_cluster`. Both nodes have the module, but only
`b@sim` runs the worker. Its deadlines advance the shared clock far enough
for a whole month to pass. To move the clock from Rust yourself,
`advance_timers_to` takes an **absolute** virtual millisecond.

Now give the two workers something they can't both have. In
[Chaos and shrinking](03-chaos-and-shrinking.md), only the holder of the
current lease should be able to commit the report.
