# Embed a BEAM application in a Rust binary

**Why this matters.** You can ship an Erlang module inside a standalone Rust
binary with no Erlang installation needed at runtime. Cargo compiles the Erlang
code at build time and packages it into the executable. This is useful for
embedding business rules, configuration logic, or validation in a language
that's easy to change without recompiling Rust.

This example keeps a small Erlang rules application beside its Rust host. Cargo
compiles the Erlang module, packages its `ebin` directory with the same
deterministic packer used by `dreamvm build`, and includes the archive in the
Rust executable. At runtime, Rust calls `order_rules:quote/2` through a typed
import. The Erlang function calls a registered typed Rust service and returns a
`Quote` value.

The executable uses DREAM's `minimal` runtime profile because this application
needs only modules and BIFs implemented by the VM. It does not carry OTP's
library applications. An application that calls `gen_server`, `application`, or
another OTP module should supply an OTP runtime archive with
`RuntimeBundle::otp`, or use `dreamvm build` to assemble the runtime and
application together.

There are two DREAM dependencies, each with one job:

- `dreamvm-native` is the runtime SDK used by the application.
- `dreamvm-build` is a build dependency that packages an already-compiled OTP
  application directory. It does not enter the runtime dependency graph.

`build.rs` invokes `erlc` while Cargo builds the project. Set `DREAM_ERLC` to
an explicit compiler path when `erlc` is not on `PATH`. The compiler is a build
prerequisite, not a runtime dependency.

## Run it

Install the Rust and OTP versions pinned by DREAM, then run the example from
the repository root:

```console
mise install
mise exec -- cargo run --manifest-path examples/embedded-rules/Cargo.toml
```

Expected output:

```text
quote: net=100 service_fee=10 total=110
```

The smoke test copies only the built executable to a clean directory, clears
its environment, and checks the exact output. No Erlang installation or loose
application file is available to that process:

```console
mise exec -- cargo test --frozen \
  --manifest-path examples/embedded-rules/Cargo.toml
```

Read [`build.rs`](build.rs) for the build-time path, then
[`src/main.rs`](src/main.rs) and [`beam/order_rules.erl`](beam/order_rules.erl)
for the runtime call in each direction. The BEAM rule bounds its wait for the
registered Rust service and raises `discount_rules_timeout` before the host
call deadline if no reply arrives.

## What to read next

- [Embedded Elixir](../embedded-elixir/) for the Elixir version with hot reload
- [Calling BEAM](../calling-beam/) for more ways to call Erlang from Rust
