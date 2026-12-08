# Install DREAM

Install the `dreamvm` CLI to run and package applications, or add the published
`dreamvm = "0.1"` crate to embed a VM in Rust. Pure-Rust actors and standalone
`erly-*` crates need only Rust tooling, while compiling Erlang, Elixir, or
Gleam sources requires the corresponding language tools on the build machine.

## Install the command-line tools

DREAM distributes the `dreamvm` executable through
[GitHub Releases](https://github.com/erly-dreamer/dreamvm/releases) or a
source checkout rather than crates.io (`dreamvm-cli` is not published on
crates.io). Download the archive for your platform, place `dreamvm` on your
shell's `PATH`, and check the installation.

```sh
dreamvm --version
dreamvm doctor --compat
```

The version identifies the executable on your shell's search path, while the
compatibility report identifies its language versions.

### Build the CLI from a source checkout

With Git, a C compiler and linker, and [mise](https://mise.jdx.dev/) installed,
run these commands in a Unix shell. The checkout's `mise.toml` pins Rust
1.100.0, Erlang/OTP 29.1.2, Elixir 1.20.5 built for OTP 29, Gleam 1.19.2, and
rebar3 3.25.1. OTP supplies Erlang's runtime and standard libraries. You'll use
Gleam when building a Gleam project.

```sh
git clone https://github.com/erly-dreamer/dreamvm.git
cd dreamvm
mise trust
mise install
mise current
mise exec -- cargo install --locked --path crates/dreamvm-cli
```

If the shell can't find `dreamvm` after `cargo install`, add Cargo's binary
directory (usually `$HOME/.cargo/bin`) to `PATH`.

### Run a calculation

Try either command with the installed CLI.

```console
$ dreamvm erl -noshell -eval 'io:format("~p~n", [lists:sum([1, 2, 3])]), halt().'
6
$ dreamvm elixir -e 'IO.puts(Enum.sum([1, 2, 3]))'
6
```

Both commands sum the same list using the standard libraries bundled in the
executable. You can run that binary on a compatible target host without
installing Erlang or Elixir there.

## Choose features for a Rust application

Add `dreamvm = "0.1"` under `[dependencies]` in `Cargo.toml` to use the
default `full` feature. For local actors, use this entry instead.

```toml
[dependencies]
dreamvm = { version = "0.1", default-features = false, features = ["actors"] }
```

| Feature | Choose it when you need |
| --- | --- |
| `actors` | Local Rust workers with Tokio, mailboxes, and supervision. |
| `beam-core` | An embedded interpreter to execute compiled `.beam` modules you supply. |
| `beam-std` | `beam-core` plus standard facilities such as ETS tables, files, networking, and crypto. Supply library code through a bundle or code path. |
| `grains` | Workers addressed by key, with state you can persist across activations. Combine with `actors` in a native Rust app. |
| `cluster` | Communication between named nodes. Add it to `actors` for distributed Rust processes. |
| `full` (default) | Actors, BEAM execution with JIT compilation, grains, and clustering with TLS. |

If all you need is to read a compiled module or decode an external term, add
[a standalone format crate](../standalone-erly-crates.md) directly. You can
use it without starting a VM.

## Start a project

For a Cargo-only project, [start from Rust](02-start-from-rust.md). If you'd
like the CLI to generate the Rust project and its `dreamvm.toml` together,
run `dreamvm new --native parcel_counter`. Use `--erlang`, `--elixir`, or
`--gleam` in place of `--native` for a project in that language with a typed
Rust service. To keep an existing project, follow [Start from BEAM](../coming-from-beam.md).
