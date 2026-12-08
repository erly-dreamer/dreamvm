# Run on virtual time

A worker that closes a report after 30 days should be able to use its real
timeout in a test. Give the worker a simulated clock and it can take the same
timeout branch while you wait only for the code to run. You can try it from
Erlang with the CLI, then call the same compiled functions from Rust.

## Let a timer expire

Save this as `report_clock.erl` in an empty directory, or in your Rust
crate's root if you'll run the Cargo tests below. Erlang's `receive after`
parks the process for a duration in milliseconds. The separate `total/0`
function collects two amounts sent by independent workers.

```erlang
-module(report_clock).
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
program DREAM loads. The CLI starts the exported `close_month/0` function
(the `/0` means it takes no arguments).

```sh
erlc report_clock.erl
dreamvm test --sim --nodes 1 --pa report_clock.beam \
  --module report_clock --function close_month
```

By the time the command reports success, the worker has waited 65 seconds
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

## Try the same property from Cargo

Use `dreamvm-test = "0.1"` in your crate's `[dev-dependencies]` and keep
`report_clock.beam` in its root. In `tests/report_clock.rs`, the
`#[dreamvm_test::test(sim)]` attribute supplies a fresh single-node
`SimVm` for each run. Here's a test that chooses its scheduler and seed
counts and a second one that names particular seeds.

```rust
use dreamvm_test::{Atom, SimVm, TestVmError, assert_deterministic_across_seeds};

#[dreamvm_test::test(sim, schedulers = 2, seeds = 4)]
fn either_worker_can_reply_first(sim: &mut SimVm) -> Result<i64, TestVmError> {
    sim.load("report_clock.beam")?;
    let total: i64 = sim.call("report_clock", "total", (), 2_000)?;
    assert_eq!(total, 42);
    Ok(total)
}

#[test]
fn deadline_expires_for_these_seeds() {
    let outcome = assert_deterministic_across_seeds(&[7, 42], 2, |sim| {
        sim.load("report_clock.beam").expect("load report_clock");
        sim.call::<_, Atom>("report_clock", "wait", (65_000_i64,), 2_000)
            .expect("timer expires")
    });
    assert_eq!(outcome.as_str(), "elapsed");
}
```

Run `cargo test --test report_clock`. In the first test, both workers can
reach the mailbox and their amounts add up under each seed tried. In the
second, `(65_000_i64,)` passes one argument to Erlang, and `2_000` budgets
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
and read the elapsed virtual time back from Rust.

```rust
use dreamvm_test::{Atom, SimCluster, TestVmError};

#[test]
fn closing_on_b_advances_cluster_time() -> Result<(), TestVmError> {
    let mut cluster = SimCluster::new(&["a", "b"], 2, 42);
    cluster.load("report_clock.beam")?;
    let start = cluster.virtual_ms();
    let reply: Atom = cluster.call_on("b", "report_clock", "close_month", (), 2_000)?;
    assert_eq!(reply.as_str(), "ok");
    assert!(cluster.virtual_ms() - start >= 65_000 + 30 * 24 * 60 * 60 * 1_000_u64);
    Ok(())
}
```

Run `cargo test --test report_cluster`. Both nodes have the module, but only
`b@sim` runs the worker. Its deadlines advance the shared clock far enough
for a whole month to pass. Rust drives the test while the simulated nodes
execute compiled BEAM code. Use a [live test](01-testing-rust-and-beam.md)
when the process under test runs native Rust.

Sometimes the test itself knows when time should move. In the lease scenario,
a worker has already acquired its lease when the coordinating process runs
these Erlang expressions inside the simulation.

```erlang
ok = dreamvm_sim:advance_time(65000),
receive after 1 -> ok end.
```

The first call requests a relative jump. Waiting in the second expression
gives the scheduler a turn boundary at which to apply it and wake due timers.
From Rust, `advance_timers_to` takes an **absolute** virtual millisecond.
A relative timeout starts when the process arms it, so moving the clock
before starting that process simply gives it a later starting time.

The CLI loads `dreamvm_sim` for Erlang scenarios. From Elixir you can call
`:dreamvm_sim` directly, or use `DreamVM.Sim.active?()`,
`DreamVM.Sim.node_names()`, and `DreamVM.Sim.advance_time(65_000)` when
the compiled `Elixir.DreamVM.Sim.beam` wrapper is on your simulation code
path. Supply any additional compiled modules your entry calls with `--pa`.

Now give the two workers something they can't both have. In
[Chaos and shrinking](03-chaos-and-shrinking.md), only the holder of the
current lease should be able to commit the report.
