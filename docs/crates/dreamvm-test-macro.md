# dreamvm-test-macro

Layer: exempt because this is compile-time procedural-macro tooling. The
exemption is registered in `crates/xtask/src/check_layers.rs` alongside the other
procedural-macro crates.

## Purpose

`dreamvm-test-macro` implements the `#[dreamvm_test::test]` attribute
re-exported by `dreamvm-test`. It removes repeated VM setup and multi-seed
simulation loops from synchronous tests:

```rust
#[dreamvm_test::test]
fn factorial_runs(vm: &mut dreamvm_test::Vm) {
    vm.load_beam(BYTES).unwrap();
    let out = vm.call("factorial", "fact", &[OwnedTerm::from_i64(10)]).unwrap();
    assert_eq!(vm.decode::<i64>(&out).unwrap(), 3_628_800);
}

#[dreamvm_test::test(otp)]
fn otp_live_test(vm: &mut dreamvm_test::LiveVm) -> Result<(), dreamvm_test::TestVmError> {
    let sum = vm.eval_erl("lists:sum([20, 22]).", std::time::Duration::from_secs(2))?;
    assert_eq!(sum.decode::<i64>()?, 42);
    Ok(())
}

#[dreamvm_test::test(sim, schedulers = 4, seeds = 8)]
fn schedule_invariant(sim: &mut dreamvm_test::SimVm) -> i64 {
    sim.load_beam(BYTES).unwrap();
    sim.call::<i64, i64>("factorial", "fact", &[10], 500).unwrap()
}
```

The expansion is a regular `#[test]` that delegates VM construction to the
matching `boot_test*` helper on `dreamvm_test::Vm`, `dreamvm_test::LiveVm`, or
`dreamvm_test::SimVm`.

## Accepted attribute options and function shapes

The annotated function must:

- be synchronous and otherwise use an ordinary, non-generic Rust signature;
- take exactly one simple binding (`name` or `_`);
- type that binding as `&mut Vm`, `&mut LiveVm`, or `&mut SimVm` (unqualified
  or qualified, such as `&mut dreamvm_test::LiveVm`).

Supported attribute options:

- *(empty)*: minimal runtime (`Vm::boot_test`, `LiveVm::boot_test`, or
  `SimVm::boot_test*` with default 4 schedulers and 4 seeds).
- `otp`: discovered OTP code path (`Vm::boot_test_otp` or
  `LiveVm::boot_test_otp`).
- `elixir`: discovered OTP and Elixir code path (`Vm::boot_test_elixir` or
  `LiveVm::boot_test_elixir`).
- `embedded_otp` / `embedded_elixir`: hermetic embedded archive constructors
  when enabled by the consumer's `dreamvm-test` features.
- `sim`, `schedulers = N`, `seeds = K` (positive integers `>= 1`):
  deterministic multi-seed execution on `&mut SimVm`. Bodies returning `()`
  expand to `SimVm::boot_test`; bodies returning `Result<T, E>` expand to
  `SimVm::boot_test_result` (propagating `Err(e)` via `Result<(), E>` while
  asserting cross-seed equality on `Ok(val)`); bodies returning any other value
  `T: PartialEq + Debug` expand to `SimVm::boot_test_value` with an outer `()`
  test signature.

For `Vm` and `LiveVm`, the function's attributes, visibility, return type, and
body are preserved verbatim. Invalid option combinations, zero counts, or
unsupported signatures produce spanned compile errors instead of silent
rewrites.

## Boundaries

This crate owns only syntax parsing, validation, and expansion. VM behavior,
fixtures, OTP discovery, and test errors belong to `dreamvm-test`. Term
conversion derives belong to `dreamvm-nif-derive`.

The generated `::dreamvm_test` path is resolved in the consumer, so this crate
does not depend on a DREAM runtime crate. Its only dependencies are `syn`,
`quote`, and `proc-macro2`.

## Verification

Unit tests cover accepted qualified paths, all environment and simulation
options, return-type shapes, and rejected parameter and option combinations.
`crates/dreamvm-test/tests/embedded_vm.rs` and
`crates/dreamvm-test/tests/oracle_and_macros.rs` exercise the public attribute
end to end with real `.beam` fixtures and OTP-backed tests.
