# dreamvm-test-macro

This crate implements `#[dreamvm_test::test]`, the attribute that gives a
Rust test its own DREAM VM. Add the companion harness to your `Cargo.toml`
to get both the attribute and the VM types.

```toml
[dev-dependencies]
dreamvm-test = "0.1"
```

With Erlang/OTP 29.1.2 available through `erl` on `PATH` or
`DREAMVM_OTP_ROOT`, put this in `tests/sum.rs` and run `cargo test --test sum`.

```rust
use dreamvm_test::{TestVmError, Vm};

#[dreamvm_test::test(otp)]
fn sums_a_list(vm: &mut Vm) -> Result<(), TestVmError> {
    let sum = vm.eval_erl("lists:sum([2, 3, 5]).")?;
    assert_eq!(sum.decode::<i64>()?, 10);
    Ok(())
}
```

Cargo runs this as an ordinary synchronous test. The attribute supplies the
OTP code path so the Erlang call can find the `lists` module.

Use `&mut LiveVm` to keep processes alive between calls, or `&mut SimVm` to
repeat a scenario across scheduling seeds. The [test harness reference](https://docs.rs/dreamvm-test/0.1)
describes the VM types and the options each accepts.
