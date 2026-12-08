# dreamvm-test-toolchain

Give a Rust test an independent answer from Erlang/OTP. This crate finds
installed language tools and keeps Erlang workers warm, so a suite can check
many calls against the reference VM without starting an emulator for each
assertion. If you're already using `dreamvm-test`, the same helpers are
available under `dreamvm_test::toolchain`.

For a crate that just needs the tools, add this to `Cargo.toml`.

```toml
[dev-dependencies]
dreamvm-test-toolchain = "0.1"
```

## Ask OTP for a reference result

Install Erlang/OTP 29.1.2 on the test machine. Put this test in
`tests/reference.rs` and run `cargo test --test reference`.

```rust
use dreamvm_test_toolchain::OtpOraclePool;
use std::time::Duration;

#[test]
fn sum_matches_literal() -> Result<(), Box<dyn std::error::Error>> {
    let otp = OtpOraclePool::global()?;
    let timeout = Duration::from_secs(5);
    let sum = otp.eval_erl("lists:sum([2, 3, 5]).", timeout)?;
    let ten = otp.eval_erl("10.", timeout)?;
    assert_eq!(sum, ten);
    Ok(())
}
```

Both expressions ran on Erlang's own VM, and the assertion compared their
encoded return values. For a test with a checked-in module, `apply_etf` lets
you pass its compiled bytecode and arguments in Erlang's External Term Format.

## Find the tools

- `OtpInstallation::discover()` checks `DREAMVM_OTP_ROOT` and otherwise asks
  `erl` on `PATH` for its installation root. Discovery verifies the OTP version.
  Use `executable("erlc")` for its compiler or `app_ebin("stdlib")` for the
  directory of compiled standard library modules.
- `ElixirInstallation::discover()` uses `DREAMVM_ELIXIR_ROOT` or resolves
  `elixir` on `PATH`. Its `ebin_dirs()` method returns module directories you
  can add to a code path.
- `gleam_executable()` asks `mise which gleam` for the executable selected
  for the current project. Configure Gleam in mise before running that test.

The pool also checks that its worker is the reference Erlang emulator.
Use `OtpOraclePool::new(max_workers)` to give a suite its own worker limit.
You'll find the timeout and error types for each operation in the
[toolchain API reference](https://docs.rs/dreamvm-test-toolchain/0.1).
