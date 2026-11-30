# Test across the boundary from Rust

Write ordinary Rust `#[test]` functions that run real BEAM code and Rust
services inside one process, assert on messages crossing the boundary, replay
scheduling by seed, and exercise multi-node clusters directly from `cargo test`
or `dreamvm test`.

Everything here comes from `dreamvm-test`, which belongs in `[dev-dependencies]`
on `full`, OTP, or simulation test suites:

```toml
[dev-dependencies]
dreamvm-test = { path = "../dreamvm/crates/dreamvm-test" }
```

`dreamvm-test` executes DREAM's real scheduler, mailbox, registration, and
codec paths so passing tests exercise production behavior. For BEAM-side test
suites (ExUnit, EUnit, Common Test, and Gleam), read
[Test from Erlang, Elixir, or Gleam](testing-from-beam.md).

## The smallest test

Load a compiled `.beam` module and call one exported function:

```rust,no_run
use dreamvm_test::Vm;

# fn main() -> Result<(), Box<dyn std::error::Error>> {
let mut vm = Vm::new();
let beam = std::fs::read("tests/fixtures/math.beam")?;
vm.load_beam(&beam)?;
let doubled: i64 = vm.call_typed("math", "double", (21_i64,))?;
assert_eq!(doubled, 42);
# Ok(())
# }
```

`Vm::new()` starts with an empty code path for self-contained fixtures. When
the module under test calls OTP or Elixir standard libraries, use
`Vm::with_otp()` or `Vm::with_elixir()`, which resolve the bundled runtime or
installed toolchain automatically (honoring `DREAMVM_OTP_ROOT` and
`DREAMVM_ELIXIR_ROOT` if you set an explicit override).

For concise test declarations, `#[dreamvm_test::test]` injects `&mut Vm`,
`&mut LiveVm`, or `&mut SimVm` directly and accepts `otp`, `elixir`, or
deterministic `sim` options:

```rust,no_run
use std::time::Duration;
use dreamvm_test::{Atom, LiveVm, OwnedTerm, SimVm, TestVmError, Vm};

#[dreamvm_test::test(otp)]
fn inline_module_runs_on_otp_vm(vm: &mut Vm) -> Result<(), TestVmError> {
    vm.load_erl("-module(calc).\n-export([add/2]).\nadd(A, B) -> A + B.\n")?;
    let sum = vm.call("calc", "add", &[OwnedTerm::from_i64(20), OwnedTerm::from_i64(22)])?;
    assert_eq!(vm.decode::<i64>(&sum)?, 42);
    Ok(())
}

#[dreamvm_test::test(otp)]
fn live_vm_receives_message(vm: &mut LiveVm) -> Result<(), TestVmError> {
    vm.eval_erl("dreamvm_test_sink ! {hello, 42}.", Duration::from_secs(2))?;
    let (tag, n): (Atom, i64) = vm.assert_received();
    assert_eq!((tag.as_str(), n), ("hello", 42));
    Ok(())
}

#[dreamvm_test::test(sim, value, schedulers = 4, seeds = 4)]
fn simulated_call_is_schedule_invariant(sim: &mut SimVm) -> i64 {
    let beam = std::fs::read("tests/fixtures/factorial.beam").unwrap();
    sim.load_beam(&beam).unwrap();
    sim.call::<i64, i64>("factorial", "fact", &[10], 500).unwrap()
}
```

A `&mut SimVm` test returns `()` for assertions only, a `Result<T, E>` (an
`Err` fails the test; the `Ok` values must match across seeds), or, with the
`value` option, any `T: PartialEq + Debug` compared across seeds.
`schedulers` accepts 1 to 1024. `#[should_panic]` is accepted only on a plain
`&mut Vm` test: VM setup and seed replay run outside the body, so a panic there
would satisfy it. Assert the failure inside the body instead.

Because each DREAM VM is an ordinary Rust value, you can boot several isolated
instances in one test with `Vm::boot_many(count, |idx| ...)` in the same
process.

## Choose the right test harness

`dreamvm-test` separates stateless calls, persistent single-node runtimes,
virtual-time simulation, and live multi-node meshes into distinct types:

| Type | Execution model | State across calls | Use it for |
| --- | --- | --- | --- |
| `Vm` | Stateless per-call VM (fresh runtime per call) | Modules stay loaded; processes do not survive | Pure functions, committed fixture replay, `OtpOracle` checks |
| `LiveVm` | Persistent single-node runtime | Processes, registered names, and mailboxes persist | Rust services, BEAM protocols, `stub_server`, message assertions |
| `SimVm` | Single-node seed-deterministic virtual time | Controlled per seed (`advance_timers_to`) | Schedule-invariance checks, timer tests without sleeps |
| `SimCluster` | Multi-node single-thread deterministic cluster | Seed-controlled virtual time and fault fabric | Deterministic multi-node partitions, leases, and chaos tests |
| `TestCluster` | In-process Tokio loopback TCP mesh | Real live distributed VMs (`TestNode`, `NodeVisibility`) | Multi-node kill/restart, link severing, and frame-level faults |

## Test a Rust service against real BEAM code

Start a Rust service on `LiveVm`, load a small BEAM module that calls it, and
assert on the protocol result:

```rust,ignore
use std::time::Duration;
use dreamvm::prelude::*;
use dreamvm_test::LiveVm;

#[derive(Encode, Decode, Request)]
#[reply(Atom)]
struct CheckOrder {
    amount: i64,
    prior_disputes: i64,
}

struct RiskEngine;

impl TypedGenServer for RiskEngine {
    type Calls = CheckOrder;
    type Cast = NoMessage;
    type Info = NoMessage;
}

impl HandleCall<CheckOrder> for RiskEngine {
    fn handle_call(
        &mut self,
        req: CheckOrder,
        _ctx: &mut ServiceContext<'_>,
    ) -> TypedCallReply<Atom, Self> {
        let decision = if req.amount <= 500 && req.prior_disputes == 0 {
            atom("approve")
        } else {
            atom("review")
        };
        TypedCallReply::Reply(decision)
    }
}

const CHECKOUT_GUARD: &str = "\
-module(checkout_guard).
-export([decision/2]).
decision(Amount, Disputes) ->
    gen_server:call(risk_engine, #{amount => Amount, prior_disputes => Disputes}).
";

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let vm = LiveVm::with_otp()?;
    vm.node().spawn_service_blocking(
        ServiceSpec::typed(|| RiskEngine).registered(atom("risk_engine")),
    )?;

    vm.load_erl(CHECKOUT_GUARD, Duration::from_secs(10))?;

    let approved = vm.eval_erl("checkout_guard:decision(100, 0).", Duration::from_secs(2))?;
    assert_eq!(approved.as_portable_atom(), Some(&atom("approve")));
    Ok(())
}
```

The Erlang module makes an ordinary `gen_server:call/2` answered by the Rust
service. `load_erl` compiles short Erlang source inside DREAM using OTP's own
compiler modules; `eval_erl` and `eval_ex` evaluate expressions the same way.
See [Rust and Elixir services](../../examples/06-rust-and-elixir-services/README.md)
for a complete `dreamvm.toml` project tested with `dreamvm test`.

## Inline source versus committed OTP fixtures

Use inline source for short protocol glue whose behavior should be readable in
the test. Use committed `.beam` fixtures compiled by the pinned OTP toolchain
whenever you are checking BEAM compatibility, so DREAM is always verified
against an independent reference rather than its own compiler output.

Replay a committed TOML oracle captured from stock OTP with `replay`. Compile
your module with the pinned `erlc` and commit the `.beam` next to an oracle
file. The committed
[`factorial.beam`](../../crates/dreamvm-test-support/fixtures/factorial.beam)
and
[`factorial_oracle.toml`](../../crates/dreamvm-test/tests/oracles/factorial_oracle.toml)
show the layout, including the required `[provenance]` table and the `args` and
`expected_value` of each entry:

```rust,no_run
use dreamvm_test::{Vm, replay};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut vm = Vm::new();
    vm.load_beam(&std::fs::read("tests/fixtures/factorial.beam")?)?;
    replay(&vm, "factorial", "fact", "tests/oracles/factorial_oracle.toml")?;
    Ok(())
}
```

When the pinned OTP toolchain is installed locally or in CI, run a live
differential comparison against a persistent C-BEAM worker pool with
`OtpOracle`:

```rust,no_run
# use dreamvm_test::{OtpOracle, OwnedTerm, TestVmError, Vm};
# fn main() -> Result<(), TestVmError> {
let fixture = OtpOracle::compile_erl_fixture(
    "-module(win).\n-export([sum3/1]).\n\
     sum3([A, B, C | Rest]) -> [A + B + C | sum3([B, C | Rest])];\n\
     sum3(_) -> [].\n",
)?;
let mut vm = Vm::with_otp()?;
vm.load_beam(&fixture.bytes)?;
let input = OwnedTerm::encode(&vec![1_i64, 2, 3, 4, 5])?;
let out = vm.assert_matches_otp("win", "sum3", &[input])?;
assert_eq!(vm.decode::<Vec<i64>>(&out)?, vec![6, 9, 12]);
# Ok(())
# }
```

## Assert on messages

`LiveVm` runs a sink process (`dreamvm_test_sink`) and provides helper methods:

- `stub_server::<R>(...)`: registers a typed closure under a name and returns
  a `ProcessHandle` to stand in for a collaborator.
- `assert_received` / `assert_received_within`: wait for a typed message and
  report decode or timeout details on failure.
- `receive` / `try_receive`: return `Result<_, TestVmError>` for explicit error
  inspection.
- `assert_no_message`: waits a quiet window and fails if any message arrives.

## Make scheduling deterministic (`SimVm` and `SimCluster`)

`SimVm` runs modules on seed-controlled simulated schedulers where
interleavings, pid assignment, and virtual timer wakeups repeat identically for
a given seed. `assert_deterministic_across_seeds` runs each seed twice and
fails if runs disagree:

```rust,no_run
use dreamvm_test::{SimVm, assert_deterministic_across_seeds};

let factorial_beam = std::fs::read("tests/fixtures/factorial.beam").expect("read fixture");
let outcome = assert_deterministic_across_seeds(&[1, 2, 3], 4, |sim: &mut SimVm| {
    sim.load_beam(&factorial_beam).expect("load factorial");
    sim.call::<i64, i64>("factorial", "fact", &[12], 500)
        .expect("simulated fact(12)")
});
assert_eq!(outcome, 479_001_600);
```

`SimVm` uses virtual time (`advance_timers_to` jumps clocks without sleeping),
whereas `Vm` and `LiveVm` use real wall-clock timers. For multi-node
deterministic simulations in Rust, use `SimCluster` (and see
[Deterministic simulation](deterministic-simulation.md) and
[`examples/12-deterministic-sim-and-chaos/`](../../examples/12-deterministic-sim-and-chaos/README.md)
for CLI-driven `[[test.sim]]` chaos suites).

## Stand up an in-process cluster (`TestCluster`)

`TestCluster` boots an isolated in-process mesh of real DREAM nodes with a
private loopback EPMD lease so parallel tests stay isolated:

```rust,no_run
use dreamvm_test::TestCluster;

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn survivors_keep_serving_when_a_node_stops() -> Result<(), Box<dyn std::error::Error>> {
    let mut cluster = TestCluster::start(["a", "b", "c"]).await?;
    cluster.kill("c").await?;
    let name = cluster.on("a", |node| async move { node.local_name() }).await?;
    assert!(name.as_str().starts_with("a@"));
    assert!(!cluster.is_running("c"));
    cluster.stop().await;
    Ok(())
}
```

`TestCluster::start` verifies full mesh visibility before returning (using
`TestNode` handles and `NodeVisibility` checks). Use its deterministic fault
hooks to exercise distributed failure paths:

| Verb | What it models |
| --- | --- |
| `kill(node).await` / `restart(node).await` | Stops the member node cleanly (emitting `nodedown` to peers rather than sending `SIGKILL`) and restarts it under the same node name |
| `sever(a, b).await` | Drops one link while both nodes stay alive |
| `partition(&[...], &[...]).await` / `heal().await` | Full split-brain and repair |
| `drop_messages(from, to, n).await` | Drops the next `n` application messages on a live link |
| `reorder_messages(from, to, window).await` | Reverses each window of application messages |
| `duplicate_messages(from, to, n).await` | Delivers the next `n` messages twice |
| `clear_link_fault(from, to).await` | Clears frame-level faults without healing severed links |

Frame-level faults perturb application messages while leaving distribution
control frames intact. Fault injection is capability-gated: configuring
`TestClusterConfig::new().test_capability(false)` rejects fault verbs with
`TestClusterError::CapabilityRequired`.

## Full-stack OS-process acceptance tests

When you need to test the assembled binary over real OS processes, HTTP,
WebSockets, TLS, `SIGKILL` recovery, or rolling reloads from outside the VM,
build a locked executable (`dreamvm build --locked`) and drive it externally as
described in [Full-stack acceptance testing](testing-from-beam.md#full-stack-acceptance-testing)
and [`acceptance/README.md`](../../acceptance/README.md).

## Where to go next

- [Deterministic simulation example](../../examples/12-deterministic-sim-and-chaos/README.md):
  `SimVm`, `SimCluster`, `OtpOracle`, and `[[test.sim]]` chaos tests.
- [Test from Erlang, Elixir, or Gleam](testing-from-beam.md): ExUnit, EUnit,
  Common Test, Gleam, OTP differential checks, and acceptance harnesses.
- [Deterministic simulation](deterministic-simulation.md): single-thread
  multi-node fault injection and `.sim.cbor` counterexample shrinking.
