# dreamvm-test-macro

Layer: exempt because this is compile-time procedural-macro tooling. The
exemption is registered in `crates/xtask/src/main.rs` alongside the other
procedural-macro crates.

## Purpose

`dreamvm-test-macro` implements the `#[dreamvm_test::test]` attribute re-exported
by `dreamvm-test`. It removes repeated setup from synchronous tests that need a
fresh minimal VM:

```rust
#[dreamvm_test::test]
fn factorial_runs(vm: &mut dreamvm_test::Vm) {
    vm.load_beam(BYTES).unwrap();
    assert_eq!(vm.call("factorial", "fact", &[10.into()]).unwrap(), 3_628_800.into());
}
```

The expansion is a regular Rust test that delegates VM construction to
`dreamvm_test::Vm::boot_test`:

```rust
#[test]
fn factorial_runs() {
    dreamvm_test::Vm::boot_test(|vm| {
        // original body
    })
}
```

`Vm::boot_test` uses `Vm::new()`. The resulting VM is minimal and has no OTP or
Elixir code path. Tests that need another runtime profile should use an ordinary
`#[test]` and construct the appropriate `Vm` explicitly.

## Accepted function shape

The attribute takes no arguments. The annotated function must:

- be synchronous and otherwise use an ordinary, non-generic Rust signature;
- take exactly one simple binding (`name` or `_`);
- type that binding as mutable `Vm`, either `&mut Vm` or a qualified path such
  as `&mut dreamvm_test::Vm`.

The function's attributes, visibility, return type, and body are retained.
Invalid signatures produce an error at the attribute or offending parameter
instead of being silently rewritten.

## Boundaries

This crate owns only syntax parsing, validation, and expansion. VM behavior,
fixtures, OTP discovery, and test errors belong to `dreamvm-test`. Term
conversion derives belong to `dreamvm-nif-derive`.

The generated `::dreamvm_test` path is resolved in the consumer, so this crate
does not depend on a DREAM runtime crate. Its only dependencies are `syn`,
`quote`, and `proc-macro2`.

## Verification

Unit tests cover accepted qualified paths and rejected parameter and signature
shapes. `crates/dreamvm-test/tests/embedded_vm.rs` uses the public attribute
with real `.beam` fixtures, which proves the generated path and VM setup in the
facade that developers depend on.
