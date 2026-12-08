# DREAM

Embed DREAM in a Rust program to run supervised workers and call Erlang,
Elixir, or Gleam code in the same process. From any of those BEAM languages,
you can call a Rust function by module name, put a Rust service under your
application's supervisor, and package the application as one executable.

## Call BEAM from Rust

Create a binary with `cargo new beam-call`. In its `Cargo.toml`, add the SDK
under the existing dependencies heading.

```toml
dreamvm = "0.1"
```

Put this in `src/main.rs` to call Erlang's built-in absolute value function.
Your Rust program owns the virtual machine and sets the deadline for the reply.

```rust
use dreamvm::prelude::*;
use std::time::Duration;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let vm = Vm::start_blocking(VmConfig::new())?;
    let value: i64 = vm.node().eval_blocking(
        "erlang", "abs", [-7_i64], Duration::from_secs(2),
    )?;
    println!("{value}");
    assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
    Ok(())
}
```

Run `cargo run` inside `beam-call`. The printed `7` is the integer a BEAM
process returned to Rust. The call uses a built-in function, so there's no
Erlang application to install for this example.

## Call Rust from a BEAM project

Get the `dreamvm` CLI from [GitHub Releases](https://github.com/erly-dreamer/dreamvm/releases)
or build it from a source checkout using the [installation guide](docs/guides/start/01-install.md).
With Cargo (Rust's build tool) and your language's build tools installed, try
the Elixir starter on Unix. Use `--erlang` for rebar3 (Erlang's build tool) or
`--gleam` for Gleam in the first command.

```sh
dreamvm new --elixir parcel
cd parcel
dreamvm test
dreamvm dev
```

The generated test calls the project's Rust addition function and checks its
reply. In the Elixir development shell, try `:dreamvm_math.add(-3, 10)`.
The Erlang and Gleam starters open an Erlang shell, where you can enter
`dreamvm_math:add(-3, 10).` The `7` comes from the Rust code in
`native/service/src/lib.rs`.

## Choose your starting point

| I want to... | Start here |
| --- | --- |
| Give a Rust worker its own mailbox and restart policy | [Start from Rust](docs/guides/start/02-start-from-rust.md) |
| Use Rust in a Mix, rebar3, or Gleam application | [Start from BEAM](docs/guides/start/03-start-from-beam.md) |
| Design messages and supervise processes | [Actors](docs/guides/actors/README.md) |
| Call across languages or link a Rustler extension | [Combine Rust and BEAM](docs/guides/polyglot/README.md) |
| Recover an account's state by key after its worker stops | [Durable grains](docs/guides/grains/README.md) |
| Limit the time and memory a tenant's rule can use | [Sandboxing](docs/guides/sandboxing.md) |
| Inspect compiled modules or serialized terms from Rust | [Standalone erly crates](docs/guides/standalone-erly-crates.md) |
| Render a Phoenix LiveView in Rust | [Rust LiveView SDK](https://github.com/erly-dreamer/dreamvm-liveview) |
| Find a walkthrough or a project to run | [Guides](docs/guides/README.md) and [examples](examples/README.md) |
| Check support for my workload | [Features](docs/features.md) and [documentation index](docs/README.md) |

## Compatibility

DREAM (Daniel's Rusty Erlang Abstract Machine) uses safe Rust by default and
checks observable BEAM behavior against Erlang/OTP 29.1.2. The SDK and CLI
are pre-1.0. Before moving an application, check its dependencies against the
[BEAM compatibility matrix](docs/reference/beam-compat-matrix.md) and the
[known limitations](docs/reference/known-limitations.md), including support
for native extensions.

## Contributing and license

The [contributor guide](CONTRIBUTING.md) covers workspace setup, tests, and
contribution terms. DREAM is distributed under the [Apache 2.0 license](LICENSE)
with accompanying [notices](NOTICE).
