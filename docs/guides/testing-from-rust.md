# Test across the boundary from Rust

You can write ordinary Rust `#[test]` functions that run real BEAM code and
real Rust services in one VM, assert on the messages that cross between them,
replay scheduling by seed, and stand up a multi-node cluster, all in-process,
with no external `erl`, no `epmd` you manage, and no mocks.

Everything here comes from `dreamvm-test`, which belongs in
`[dev-dependencies]`:

```toml
[dev-dependencies]
dreamvm-test = { path = "..." }
```

It uses the production VM, scheduler, mailbox, registration, and codec paths.
There is no mock VM and no second protocol format, so a passing test exercises
the code that ships. The companion guide for BEAM-side test suites is
[Test across the boundary from Erlang, Elixir, or Gleam](testing-from-beam.md).

## The smallest test

Load a compiled module and call one exported function:

```rust,no_run
use dreamvm_test::{OwnedTerm, Vm};

# fn main() -> Result<(), Box<dyn std::error::Error>> {
let mut vm = Vm::new();
let beam = std::fs::read("tests/fixtures/math.beam")?;
vm.load_beam(&beam)?;
let result = vm.call("math", "double", &[OwnedTerm::portable_small(21).unwrap()])?;
assert_eq!(vm.decode::<i64>(&result)?, 42);
# Ok(())
# }
```

`Vm::new()` has no code path, which is all a self-contained fixture needs. When
the module under test calls into the standard library, use `Vm::with_otp()` (or
`with_elixir()`), which adds an installed OTP tree to the code path. Discovery
reads `DREAM_OTP_ROOT`, then asks the `erl` on `PATH`.

For concise test declarations, `#[dreamvm_test::test]` injects `&mut Vm`,
`&mut LiveVm`, or `&mut SimVm` directly and accepts `otp`, `elixir`, or
deterministic simulation options:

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

#[dreamvm_test::test(sim, schedulers = 4, seeds = 4)]
fn simulated_call_is_schedule_invariant(sim: &mut SimVm) -> i64 {
    let beam = std::fs::read("tests/fixtures/factorial.beam").unwrap();
    sim.load_beam(&beam).unwrap();
    sim.call::<i64, i64>("factorial", "fact", &[10], 500).unwrap()
}
```

Because each DREAM VM is an ordinary Rust value, you can also build several
isolated instances in one test with `Vm::boot_many(count, |idx| ...)` without
spawning separate OS processes.

## Choose `Vm` or `LiveVm`

The two facades differ in whether anything survives between operations:

| | `Vm` | `LiveVm` |
| --- | --- | --- |
| Scope | one exported call at a time | a persistent runtime |
| Processes | gone when the call returns | survive across operations |
| Registered names | not retained | retained |
| Use it for | pure functions, fixture replay | services, protocols, mailboxes |

Each `Vm::call` gets a fresh runtime; modules stay loaded but processes do
not. Reach for `LiveVm` as soon as your test involves a registered service, a
mailbox, or more than one interaction.

## Test a Rust service against real BEAM code

This is the shape most interop tests take: start the Rust service, load a small
BEAM module that calls it, and check the result of the real protocol.

```rust,no_run
# use std::time::Duration;
# use dreamvm_host_runtime::{NoMessage, ServiceSpec, TypedGenServer, atom};
# use dreamvm_test::LiveVm;
# struct RiskEngine;
# impl TypedGenServer for RiskEngine {
#     type Calls = NoMessage;
#     type Cast = NoMessage;
#     type Info = NoMessage;
# }
# const CHECKOUT_GUARD: &str = "-module(checkout_guard).";
# fn main() -> Result<(), Box<dyn std::error::Error>> {
let vm = LiveVm::with_otp()?;
vm.node().spawn_service_blocking(
    ServiceSpec::typed(|| RiskEngine).registered(atom("risk_engine")),
)?;

vm.load_erl(CHECKOUT_GUARD, Duration::from_secs(10))?;

let approved = vm.eval_erl("checkout_guard:decision(100, 0).", Duration::from_secs(2))?;
assert_eq!(approved.as_portable_atom(), Some(&atom("approve")));
# Ok(())
# }
```

The Erlang module makes an ordinary `gen_server:call/2`; the process answering
it happens to be Rust. Nothing in the test knows about a bridge, because there
isn't one.

`load_erl` compiles Erlang source *inside* DREAM: it calls `erl_scan`,
`erl_parse`, and `compile:forms/2` in the VM rather than shelling out to
`erlc`. `eval_erl` and `eval_ex` evaluate short expressions the same way. The
[interop testing example](../../examples/interop-testing/) is this test,
runnable.

## Know when to use inline source and when to use a fixture

Inline source is for short protocol modules whose behavior should be visible in
the test. Committed `.beam` fixtures are for everything else, and there is a
hard rule behind that:

**Never use bytecode DREAM produced as the reference in a test of DREAM.** A
compatibility test's fixture bytes and expected results must come from the
pinned OTP toolchain, not from the VM under test. Otherwise the test asserts
that DREAM agrees with itself.

That is what oracle replay is for. A TOML file records arguments and expected
values captured from real OTP; the test replays them:

```rust,no_run
# use dreamvm_test::{Vm, replay};
# const FACTORIAL_BEAM: &[u8] = &[];
# fn main() -> Result<(), Box<dyn std::error::Error>> {
# let oracle_path = "tests/oracles/factorial_fact.oracle";
let mut vm = Vm::new();
vm.load_beam(FACTORIAL_BEAM)?;
replay(&vm, "factorial", "fact", oracle_path)?;
# Ok(())
# }
```

When the pinned OTP toolchain is available locally or in CI, you can also run a
live differential check against a persistent canonical C-BEAM oracle pool and
compile independent reference fixtures with `OtpOracle::compile_erl_fixture`:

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

`LiveVm` runs a sink process you can send to, plus assertion helpers:

- `stub_server::<R>(...)` starts a typed closure under a registered name and
  returns a `ProcessHandle`, so you can stand in for a collaborator without
  writing a service.
- `assert_received` waits a second and prints the typed failure; use
  `assert_received_within` for an explicit deadline.
- `receive`, `try_receive` return `TestVmError` variants when you want to
  inspect a failure rather than assert.
- `assert_no_message` waits a quiet window and fails if anything arrives.
  Choose a window long enough for any in-flight delivery it must rule out.

## Make scheduling deterministic

A concurrency test that passes only on lucky interleavings is worse than no
test. `SimVm` runs modules on simulated schedulers whose interleavings, pid
assignment, and timer wakeups are fixed by a seed, so the same seed replays the
same run. `assert_deterministic_across_seeds` runs a scenario twice per seed
and fails when any two runs disagree:

```rust,no_run
# use dreamvm_test::{SimVm, assert_deterministic_across_seeds};
# const FACTORIAL_BEAM: &[u8] = &[];
let outcome = assert_deterministic_across_seeds(&[1, 2, 3], 4, |sim: &mut SimVm| {
    sim.load_beam(FACTORIAL_BEAM).expect("load factorial");
    sim.call::<i64, i64>("factorial", "fact", &[12], 500)
        .expect("simulated fact(12)")
});
assert_eq!(outcome, 479_001_600);
```

`SimVm` time is virtual: `advance_timers_to` moves it without sleeping.
`Vm` and `LiveVm` read the real clock and have no freeze or advance control,
so a `receive ... after` in a live test waits its real timeout.

## Stand up a cluster

Testing distributed behavior is normally the expensive part of a BEAM test
suite: spawning peer nodes, managing `epmd`, waiting for connections, and
cleaning up. `TestCluster` makes it a line of test setup:

```rust
# use dreamvm_test::TestCluster;
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn survivors_keep_serving_when_a_node_dies() -> Result<(), Box<dyn std::error::Error>> {
    let mut cluster = TestCluster::start(["a", "b", "c"]).await?;
#   cluster.stop().await;
#   Ok(())
# }
# fn main() {}
```

That boots three independent DREAM VMs in this process as a **startup-verified
full mesh**: every member has observed every other member before `start`
returns, so there is no convergence sleep. A bare name resolves to
`a@127.0.0.1`. Each cluster owns its own VMs and a private EPMD lease on an
OS-assigned loopback port, so parallel tests never collide on a port and never
share a node namespace.

The cluster verbs are async and most take `&mut`, so the test needs a
multi-thread Tokio runtime; the `flavor` above is what the dogfood suite uses.

Run work on a specific member through its distribution node handle:

```rust
# use dreamvm_test::TestCluster;
# async fn demo(cluster: &TestCluster) -> Result<(), Box<dyn std::error::Error>> {
let name = cluster.on("a", |node| async move { node.local_name() }).await?;
# let _ = name;
# Ok(())
# }
# fn main() {}
```

Then break things on purpose. The verbs are deterministic (they are not timing
races), so the tests do not flake:

| Verb | What it models |
| --- | --- |
| `kill(node).await` / `restart(node).await` | Node failure and recovery. Peers see an ordinary `nodedown`; the restart comes back under the same node name and the mesh reconverges. |
| `sever(a, b).await` | One link drops while both nodes stay alive. A third member bridging them stays connected to both. |
| `partition(&[...], &[...]).await` / `heal().await` | A full split-brain and its repair. |
| `drop_messages(from, to, n).await` | The next `n` application messages vanish; the link stays healthy. |
| `reorder_messages(from, to, window).await` | Each window of messages is released reversed. |
| `duplicate_messages(from, to, n).await` | The next `n` messages arrive twice. |
| `clear_link_fault(from, to).await` | Removes a frame-level fault without healing links. |

The frame-level faults perturb application messages only; distribution control
frames pass through, so the cluster stays coherent while your protocol gets the
hostile conditions. `is_running`, `members`, and `severed_links` inspect state,
and teardown happens on drop (`stop().await` is the bounded, explicit form).

The fault surface is capability-gated at construction. A cluster built with
`TestClusterConfig::new().test_capability(false)` refuses every hook with
`TestClusterError::CapabilityRequired`, which models a production VM
composition that never opted into the test surface.

Not yet covered here: TLS members, a time-based message `delay`, byte-level
corruption, and a TCP-free in-memory transport. Real-daemon and raw-node
cluster coverage lives in DREAM's own acceptance suite rather than in this
wrapper.

## Where to go next

- [Interop testing example](../../examples/interop-testing/): the live protocol
  test, the committed-fixture path, and typed setup failures.
- [Testing from BEAM](testing-from-beam.md): the same boundary from a
  BEAM-side ExUnit, EUnit, Common Test, or Gleam suite.
- [Deterministic simulation](deterministic-simulation.md): single-thread
  multi-node fault injection and counterexample shrinking.
- [Acceptance and compatibility testing](../reference/rust-sdk/acceptance.md): how
  DREAM tests itself against C BEAM, and the oracle workflow.
