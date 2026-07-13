# Embed Erlang rules in a Rust application

This example starts an OTP-capable DREAM VM inside a Rust program. Rust calls
`order_rules:quote/2` through a generated typed import. The Erlang function
makes an ordinary `gen_server:call/2` back to a typed Rust service, then
returns a tuple that Rust decodes as `Quote`.

The manifest has one dependency, `dreamvm-native`. Its default `beam` feature
is the smallest SDK capability that can execute OTP bytecode.

The `#[beam_module]` declaration records the MFA and its Rust argument and
return types. Its generated blocking wrapper is appropriate here because the
example runs on its main OS thread; async applications use the generated
`quote_async` wrapper with a timeout.

The Erlang source is included in the executable and compiled by OTP modules
running inside DREAM through `compile_and_load_blocking`. Compilation does not
invoke `erlc` or start another VM.
This development setup reads the OTP modules from an installed code path. When
`DREAM_OTP_ROOT` is unset, the example asks `erl` once for that path. Use a
`RuntimeBundle::otp` archive or `dreamvm build` when the result must carry OTP
without filesystem dependencies.

## Prerequisites

- the Rust toolchain pinned by `rust-toolchain.toml`;
- the OTP version pinned by `mise.toml`.

From the DREAM repository root:

```console
mise install
mise exec -- cargo run --manifest-path examples/embedded-rules/Cargo.toml
```

Expected output:

```text
quote: net=100 service_fee=10 total=110
```

Run the exact-output smoke test with:

```console
mise exec -- cargo test --frozen \
  --manifest-path examples/embedded-rules/Cargo.toml
```

Set `DREAM_OTP_ROOT` to an OTP installation root to use a tree that is not the
one found through `erl` on `PATH`.

Start with [`src/main.rs`](src/main.rs), then read
[`beam/order_rules.erl`](beam/order_rules.erl) to see the return call into Rust.
