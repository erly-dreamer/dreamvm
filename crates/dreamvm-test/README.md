# dreamvm-test

Exercise a Rust service and its BEAM callers in the same Cargo test. A test
can send an Erlang request, inspect the reply as a Rust value, and keep the
service running for the next assertion. If your tests already live in ExUnit
or Common Test, the [BEAM testing guide](https://github.com/erly-dreamer/dreamvm/blob/main/docs/guides/testing-and-sim/01-testing-rust-and-beam.md)
starts on that side of the mailbox.

## Run a test on a live VM

Add the harness to your crate's `Cargo.toml`. Cargo includes development
dependencies when you build tests.

```toml
[dev-dependencies]
dreamvm-test = "0.1"
```

For inline Erlang, install Erlang/OTP 29.1.2 and put `erl` on your `PATH`,
or set `DREAMVM_OTP_ROOT` to that installation. Put this test in
`tests/trail.rs` and run `cargo test --test trail`.

```rust
use dreamvm_test::{LiveVm, TestVmError};

#[dreamvm_test::test(otp)]
fn trail_name_survives_a_call(vm: &mut LiveVm) -> Result<(), TestVmError> {
    vm.eval_erl("persistent_term:put(trail_name, <<\"ridge\">>).")?;
    let name = vm.eval_erl("persistent_term:get(trail_name).")?;
    assert_eq!(name.decode::<String>()?, "ridge");
    Ok(())
}
```

The two calls share one VM. Erlang stored the name in a VM-wide table during
the first call, and Rust read the binary back as a string during the second.
The attribute gives the next test its own VM.

## Match the harness to the question

| What does the test need to observe? | Harness |
| --- | --- |
| The result of one exported function | Load compiled `.beam` bytes into `Vm` and use `call_typed`. Each call runs in a fresh runtime. |
| A worker's state across messages | Keep a `LiveVm` for the test. Registered names and mailboxes survive between calls. |
| OTP's answer for the same input | Use `OtpOracle` to compile fixtures or call the reference Erlang VM. |
| A timer or a race between runnable processes | Drive a `SimVm` with a seed and advance its virtual clock. |
| Two nodes losing contact | Partition a `SimCluster`, run the scenario, and heal the link on the same simulated clock. |
| A node leaving a live network | Start a `TestCluster` on loopback TCP, stop a member, and restart it under the same name. |

For a self-contained compiled fixture, `#[dreamvm_test::test]` and `&mut Vm`
are enough. That test can run on a machine without an Erlang installation.
Use `#[dreamvm_test::test(elixir)]` with a local Elixir and OTP installation
when the test needs Elixir modules.

## Compare results or replay a schedule

Use `Vm::compare_with_otp` to inspect both outcomes of a call, including an
exception's class and reason. A live oracle uses the pinned Erlang runtime,
so the expected answer comes from an independent implementation.

If a failure depends on which process runs first, replay the same seed with
`SimVm`. To try several schedules, use
`#[dreamvm_test::test(sim, schedulers = 2, seeds = 4)]` on a test taking
`&mut SimVm`. You can advance timers to a particular millisecond inside the
test instead of waiting for wall-clock time.

Follow the [Rust testing guide](https://github.com/erly-dreamer/dreamvm/blob/main/docs/guides/testing-and-sim/01-testing-rust-and-beam.md)
to exercise a service through its mailbox, or look up a harness in the
[API reference](https://docs.rs/dreamvm-test/0.1).
