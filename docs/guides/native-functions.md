# Native functions and the selected runtime

`#[bif]` declares Rust functions with typed BEAM arguments, returns, resource
handles, and scheduler cost rules. The selected runtime retains those codec
and ownership contracts. Application registration of BEAM-callable Rust
entries awaits a selected resident binding, so the code below illustrates the
authoring surface rather than a current deployment example.

```rust
use dreamvm_native::bif::{bif, bif_module};

bif_module!("native_math");

#[bif(cost = "len(arg1) / 16 + 1")]
fn checksum(binary: &[u8]) -> u64 {
    binary.iter().fold(0_u64, |sum, byte| {
        sum.wrapping_mul(33).wrapping_add(u64::from(*byte))
    })
}
```

The module name, Rust function name, and parameter count establish the BEAM
MFA. Argument decoding happens before the body; a wrong term shape raises
`badarg`. Work that blocks or runs for long periods belongs on a dirty worker
rather than a BEAM scheduler thread. The
[native function reference](../reference/rust-sdk/native-functions.md) gives
the typed codec, resource, panic, cancellation, and Rustler shim contracts.

## What is checked now

Selected `dreamvm-nif` tests cover typed `Resource<T>` encoding and decoding.
A real BEAM resource echo fixture in `dreamvm-test` checks that the selected
codec recovers the same Rust allocation. The
[Rust boundary evidence](../reference/rust-sdk/acceptance.md#rust-boundary-evidence)
explains this test scope. The stock Rustler source under
[`examples/ported-nif`](../../examples/ported-nif/) remains an OTP oracle for
a future selected runtime port.

For currently runnable Rust services, use the native-only
[process homes](process-homes.md) and [supervision](supervision.md) examples.
