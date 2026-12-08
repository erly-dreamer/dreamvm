# Test from Rust and BEAM

From a project with a `dreamvm.toml`, you can run the tests on both sides of
a call with one command. For instance, try the job lease project from the
DREAM checkout with DREAM, rebar3, Erlang/OTP, and Cargo on your path.

```sh
cd examples/12-deterministic-sim-and-chaos
dreamvm test
```

EUnit checks what happens to the lease when renewals stop. Cargo, the Rust
build and test tool, then runs tests that call those same Erlang functions.
A change to the lease reaches both suites in one run.

## Run the suite you already have

DREAM uses the project's BEAM build tool and prepares linked Rust code for
the BEAM suite. In a mixed project you can focus on one side with
`dreamvm test --beam` or `dreamvm test --rust`.

| If your tests live in | What runs |
| --- | --- |
| An Elixir Mix project | `mix test` runs ExUnit. To focus on one file, pass its path to `dreamvm test --beam`. |
| An Erlang rebar3 application | `rebar3 eunit` runs EUnit, followed on success by `rebar3 ct` for Common Test if `test/` contains a `*_SUITE.erl` file. |
| A Gleam project | `gleam test` runs the project's test entry, which calls Gleeunit in a Gleeunit project. |
| A configured Rust crate | `cargo test` runs its unit and integration tests after the BEAM suites pass. |

For a BEAM-only suite, you can work entirely in your usual test language.
The Rust harness is handy when the thing you want to observe is on the other
side of the call, such as a message from an Erlang process arriving in Rust.

## Receive a message from a live process

In a Rust application that uses DREAM, add the test harness to the
development dependencies in your `Cargo.toml`. If you're starting with an
empty directory, run `cargo init --lib` there and add the entries below to
the corresponding tables.

```toml
[dependencies]
dreamvm = "0.1"

[dev-dependencies]
dreamvm-test = "0.1"
```

Create `tests/receipt.rs`. The test attribute supplies a fresh `LiveVm`,
and `otp` makes the Erlang library modules available for evaluating the
expression. In Erlang, `!` sends a message and a lowercase name such as
`receipt` is an atom, a named constant.

```rust
use dreamvm_test::{Atom, LiveVm, TestVmError};

#[dreamvm_test::test(otp)]
fn receipt_crosses_the_mailbox(vm: &mut LiveVm) -> Result<(), TestVmError> {
    vm.eval_erl("spawn(fun() -> dreamvm_test_sink ! {receipt, 42} end).")?;
    let (tag, number): (Atom, i64) = vm.assert_received();
    assert_eq!((tag.as_str(), number), ("receipt", 42));
    Ok(())
}
```

Run `cargo test --test receipt` from the crate root. The expression returns
the spawned process's ID, but the assertion reads the tuple that process
sent to the harness's registered mailbox. Both processes are on the same
live node, so a message sent before Rust starts waiting is still there.

A `LiveVm` keeps processes, names, and mailboxes alive across calls and
uses wall-clock time. Its `node()` handle lets you exercise a Rust
`TypedGenServer` (a server with typed requests and replies) or a
`GrainSpec` (a virtual actor addressed by key) alongside live BEAM
processes. For a service called through Erlang's ordinary `gen_server:call`,
follow the [Rust service example](../testing-from-rust.md#test-a-rust-service-against-real-beam-code).

## Check a result against Erlang/OTP

For a pure function, `Vm` keeps the loaded modules and starts a fresh
runtime for each call. You can compare the result with an independent
implementation using `OtpOracle`, which runs stock Erlang/OTP workers.
Install the [pinned OTP release](../../../otp-matrix.toml) and put its
`erl` on your path, or point `DREAMVM_OTP_ROOT` at that installation.

Save this as `tests/price.rs`. The oracle compiles the little Erlang module
once, so both runtimes get the same bytecode. The export `total/2` means
that callers can invoke `total` with two arguments.

```rust
use dreamvm_test::{OtpOracle, OwnedTerm, TestVmError, Vm};

#[dreamvm_test::test]
fn three_tickets_cost_42(vm: &mut Vm) -> Result<(), TestVmError> {
    let price = OtpOracle::compile_erl_fixture(
        "-module(price).\n-export([total/2]).\ntotal(Count, Each) -> Count * Each.\n",
    )?;
    vm.load_beam(&price.bytes)?;
    let args = [OwnedTerm::from_i64(3), OwnedTerm::from_i64(14)];
    let total = vm.assert_matches_otp("price", "total", &args)?;
    assert_eq!(total.decode::<i64>()?, 42);
    Ok(())
}
```

Run `cargo test --test price`. A pass tells you both that the runtimes agree
and that three tickets cost what you expected. To test a rejected input,
`vm.compare_with_otp` gives you both outcomes, including the exception
class and reason, so you can assert on the error your caller sees.

## Check what a live peer observes

When your question is about real connections, `TestCluster` starts
distribution endpoints in one Rust process using loopback TCP. In an async
Rust test, `TestCluster::start(["a", "b"]).await` brings up a connected
pair. Kill `b` with `cluster.kill("b").await`, observe the surviving peer's
membership through `cluster.on`, then use `cluster.restart("b").await` to
bring the same name back. Allow a bounded wall-clock wait for the survivor
to observe the change.

If the test spends most of its time waiting for a lease to expire, take
that deadline into [deterministic simulation](02-deterministic-simulation.md).
You can keep the application's timer and let the test clock do the waiting.
