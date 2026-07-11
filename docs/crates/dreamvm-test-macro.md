# dreamvm-test-macro

Status: ready
Milestone: v0.8 (B5 -- the `dreamvm-test` facade's one attribute)
Layer: exempt -- proc-macro (compile-time tooling), same stance as
`dreamvm-nif-derive` / `dreamvm-bif-macro` (ADR 0001). Registered in the
`layer_excluded_crates` set in `crates/xtask/src/main.rs`.

## What this crate is

The single procedural macro of the `dreamvm-test` facade: the
`#[dreamvm_test::test]` attribute. It expands a test function that takes a
VM binding into a plain `#[test]` wrapping `Vm::boot_test`, so a native-crate
author writes

```rust
#[dreamvm_test::test]
fn my_test(vm: &mut Vm) {
    vm.load_beam(BYTES).unwrap();
    assert_eq!(vm.call("m", "f", &[]).unwrap(), Term::from(42i64));
}
```

instead of the hand-rolled

```rust
#[test]
fn my_test() {
    let mut vm = Vm::headless();
    vm.load_beam(BYTES).unwrap();
    assert_eq!(vm.call("m", "f", &[]).unwrap(), Term::from(42i64));
}
```

It is a `tokio::test`-feel convenience (07-assembly.md, "walk-adopted"): a
low-risk, proven-shape token rewrite, nothing more. It owns no runtime, no
VM state, and no execution path -- the expansion delegates entirely to
`dreamvm_test::Vm::boot_test`.

## Scope

- **`#[proc_macro_attribute] pub fn test`** -- the one export. Rewrites an
  `ItemFn` `fn NAME(BIND: &mut Vm) OUTPUT BLOCK` into:

  ```rust
  #[test]
  fn NAME() OUTPUT {
      ::dreamvm_test::Vm::boot_test(|BIND| BLOCK)
  }
  ```

  The original attributes and visibility are preserved verbatim; the
  parameter *type* is dropped (the closure infers `&mut Vm` from
  `boot_test`), so only the binding pattern carries through.

- **Diagnostics.** A clear `compile_error!` for the three misuse shapes:
  attribute arguments (there are none), `async fn` (the headless VM owns its
  own runtime and drives synchronously), and a signature that is not exactly
  one simple VM binding.

## Out of scope

### Out of domain

- **Any VM behaviour.** The macro is a pure syntactic rewrite; it never
  names a runtime type beyond the path `::dreamvm_test::Vm`. The facade
  (`dreamvm-test`) owns `boot_test` and everything it drives.
- **The `#[derive(FromTerm, IntoTerm)]` container macros.** Those live in
  `dreamvm-nif-derive` (the NIF-2 conversion surface). This crate is the
  test-attribute home only; the two never share code.

### Deferred (with engineering reason)

- **A `trybuild` ui-test suite for the three diagnostics.** *Engineering
  reason:* the happy path is dogfooded end to end through a real VM
  (`dreamvm-test`'s `embedded_vm.rs`), and the diagnostics are
  straightforward `compile_error!` arms. A ui-test net is worth adding when
  the attribute grows options (e.g. an OTP-boot variant); at one no-argument
  form it would be net cost over the inline assertions.

## Naming reconciliation

07-assembly.md sketches the attribute as `#[dreamvm::test]` and the body as
`fn t(vm: &Vm)`. Two honest reconciliations, both recorded at the call site:

- The attribute is spelled **`#[dreamvm_test::test]`** (re-exported as
  `dreamvm_test::test`), not `dreamvm::test`: a proc-macro must live in a
  `proc-macro = true` crate, and the facade a consumer depends on is
  `dreamvm-test`. The `dreamvm::` prose in the doc is shorthand for "the
  DreamVM test surface", which `dreamvm_test` is.
- The binding is **`&mut Vm`**, not `&Vm`: loading a `.beam` needs `&mut`.
  Pre-1.0, the facade's honest signature wins over the doc sketch.

## Dependencies

- `syn` (workspace, `full`) -- parse the annotated `ItemFn`.
- `quote` (workspace) -- emit the expansion.
- `proc-macro2` (workspace) -- span handling for the diagnostics.

No workspace-crate dependency (it emits a `::dreamvm_test::` path resolved in
the consumer's crate, not a link edge), so it introduces no layer edge.

## Definition of done (v1)

- `#[proc_macro_attribute] test` implemented with the three diagnostics.
- Registered in the workspace members and `layer_excluded_crates`;
  `cargo xtask check-layers` and the coverage test pass.
- The happy path is exercised by `dreamvm-test`'s `embedded_vm.rs`
  (`headless_calls_a_real_beam_fixture`, `decode_reads_a_call_result_as_a_rust_type`).
- Scope doc (this file) lands in the same commit as the crate.
