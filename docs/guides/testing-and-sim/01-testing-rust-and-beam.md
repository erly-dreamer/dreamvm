# Test from Rust and BEAM

Use `dreamvm test` to catch a change on either side of a Rust/BEAM call
with your project's existing suites. You'll also write a Rust test that
receives a message from an Erlang or Elixir process and one that checks a
ticket price against stock Erlang/OTP.

Try the job lease project from the DREAM checkout with DREAM, Erlang/OTP,
rebar3 (Erlang's build tool), and Cargo (Rust's build tool) on your path.

```sh
cd examples/12-deterministic-sim-and-chaos
dreamvm test
```

EUnit, Erlang's unit test framework, checks what happens to the lease when
renewals stop. Cargo then runs tests that call those same Erlang functions.
A change to the lease reaches both suites in one run. For an Elixir
example, run the same command from `examples/06-rust-and-elixir-services`,
where Mix (Elixir's build tool) runs ExUnit (its test framework) to check
that placing an order reserves stock in Rust.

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

In a Rust application that uses DREAM, open `Cargo.toml`, the package
manifest. Add the test harness under `[dev-dependencies]`, the table for
packages used during development and testing. If you're starting with an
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
expression. Use `#[dreamvm_test::test(elixir)]` when you load modules that
call Elixir's standard library. In Erlang, `!` sends a message and
`dreamvm_test_sink` names the mailbox the harness registers for assertions.
The tag `receipt` is an atom (a named constant), written `:receipt` in Elixir.

```rust,test_harness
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

To send the same receipt from Elixir, save this as `receipt.ex` in the
crate root. Elixir's `send/2` delivers the tuple to the same named mailbox.
The `/2` gives the function's arity, the number of arguments it takes.

```elixir
defmodule Receipt do
  def deliver do
    spawn(fn -> send(:dreamvm_test_sink, {:receipt, 42}) end)
  end
end
```

Compile the module with `elixirc receipt.ex`. The Elixir compiler adds
the `Elixir.` prefix to the BEAM module name, so Rust loads and calls
`Elixir.Receipt`. Replace the `vm.eval_erl` line in the Rust test with
the two calls below and rerun `cargo test --test receipt`.

```rust
# use dreamvm_test::{LiveVm, TestVmError};
# fn deliver(vm: &mut LiveVm) -> Result<(), TestVmError> {
vm.load("Elixir.Receipt.beam")?;
vm.call("Elixir.Receipt", "deliver", &[])?;
# Ok(())
# }
```

The same Rust assertion reads the tag and number from either sender.

A `LiveVm` keeps processes, names, and mailboxes alive across calls and
uses wall-clock time. Its `node()` handle lets you exercise a Rust
`TypedGenServer` (a server with typed requests and replies) or a
`GrainSpec` (a virtual actor addressed by key) alongside live BEAM
processes. For a service called through Erlang's `gen_server:call/2`
or Elixir's `GenServer.call/2`, follow the
[Rust and Elixir services example](../../../examples/06-rust-and-elixir-services/README.md#run-and-test).

## Check a result against Erlang/OTP

For a pure function, `Vm` keeps the loaded modules and starts a fresh
runtime for each call. You can compare the result with an independent
implementation using `OtpOracle`, which runs stock Erlang/OTP workers.
Install the [pinned OTP release](../../../otp-matrix.toml) and put its
`erl` (the Erlang VM launcher) on your path, or point `DREAMVM_OTP_ROOT`
at that installation.

Choose either implementation and compile it in the Rust crate root. In
Erlang, save `price.erl` and run the Erlang compiler with `erlc price.erl`.
The export `total/2` means callers can invoke `total` with two arguments.

```erlang
-module(price).
-export([total/2]).

total(Count, Each) -> Count * Each.
```

In Elixir, save `math_check.ex` and run `elixirc math_check.ex`.

```elixir
defmodule MathCheck do
  def total(count, each), do: count * each
end
```

Save this as `tests/price.rs`. Use `price.beam` for Erlang or
`Elixir.MathCheck.beam` for Elixir. The harness reads the module name
from the file and gives both runtimes the same bytecode. For `MathCheck`,
the name it reads is the Elixir atom `:"Elixir.MathCheck"`.

```rust,test_harness,no_run
use dreamvm_test::{OwnedTerm, TestVmError, Vm};

#[dreamvm_test::test]
fn three_tickets_cost_42(vm: &mut Vm) -> Result<(), TestVmError> {
    let module = vm.load("Elixir.MathCheck.beam")?;
    let args = [OwnedTerm::from_i64(3), OwnedTerm::from_i64(14)];
    let total = vm.assert_matches_otp(module.as_str(), "total", &args)?;
    assert_eq!(total.decode::<i64>()?, 42);
    Ok(())
}
```

Run `cargo test --test price`. A pass tells you both that the runtimes agree
and that three tickets cost what you expected. To test a rejected input,
`vm.compare_with_otp` gives you both outcomes, including the exception
class and reason, so you can assert on the error your caller sees.
If you keep a small Erlang fixture as a string in the test,
`OtpOracle::compile_erl_fixture` can compile it for `vm.load_beam`.

You can keep that price check in your BEAM suite too. In a rebar3
application with `src/price.erl`, save the assertion below as
`test/price_tests.erl` and run `rebar3 eunit`.

```erlang
-module(price_tests).
-include_lib("eunit/include/eunit.hrl").

three_tickets_test() -> ?assertEqual(42, price:total(3, 14)).
```

In a Mix project with `lib/math_check.ex`, save the ExUnit test below as
`test/math_check_test.exs` and run `mix test test/math_check_test.exs`.

```elixir
defmodule MathCheckTest do
  use ExUnit.Case, async: true

  test "three tickets cost 42" do
    assert MathCheck.total(3, 14) == 42
  end
end
```

Both suites check the price a caller gets. The Rust test also tells you
whether DREAM and stock OTP agree on that result.

## Check what a live peer observes

From the Erlang shell (`erl`) or Elixir's IEx (`iex`), you can
[watch a live peer disconnect](../distribution/02-tls-quic-and-topologies.md#see-a-connection-go-down).
In an async Rust test, `TestCluster` connects two nodes over loopback TCP
in one process. Read the peer list from node A's point of view before
stopping B.

```rust
# #[tokio::main]
# async fn main() -> Result<(), Box<dyn std::error::Error>> {
use dreamvm_test::TestCluster;

let mut cluster = TestCluster::start(["a", "b"]).await?;
let peers = cluster.on("a", |a| async move { a.peers() }).await?;
assert_eq!(peers[0].as_str(), "b@127.0.0.1");
cluster.kill("b").await?;
# Ok(())
# }
```

Allow a bounded wall-clock wait for A to observe B leaving. Then use
`cluster.restart("b").await?` to bring the same name back.

If the test spends most of its time waiting for a lease to expire, take
that deadline into [deterministic simulation](02-deterministic-simulation.md).
You can keep the application's timer and let the test clock do the waiting.
