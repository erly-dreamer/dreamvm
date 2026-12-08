# Install DREAM

Install the `dreamvm` command-line tool to run and package applications. To
embed a VM in Rust, add the `dreamvm = "0.1"` crate (Rust package) from
crates.io, Rust's package registry, like Hex.pm. Pure-Rust actors and
`erly-*`, DREAM's standalone Erlang/BEAM format libraries, need only Rust
tooling. To compile Erlang, Elixir, or Gleam sources, install that language's
tools on the build machine.

## Install the command-line tools

Download the archive for your platform from
[GitHub Releases](https://github.com/erly-dreamer/dreamvm/releases), or build
from source below. Place the executable on your shell's `PATH` and check
the installation.

```sh
dreamvm --version
dreamvm doctor --compat
```

The version identifies the executable on your shell's search path, while the
compatibility report identifies its language versions.

To use DREAM's Erlang and Elixir launchers in a mise project, see the
[mise plugin guide](../../../mise-dream/README.md).

### Build the CLI from a source checkout

With Git, a C compiler and linker, and [mise](https://mise.jdx.dev/) installed,
run these commands in a Unix shell. The checkout pins Rust 1.100.0,
Erlang/OTP 29.1.2, Elixir 1.20.5 for OTP 29, Gleam 1.19.2, and rebar3
3.25.1 (Erlang's build tool). OTP supplies Erlang's runtime and standard
libraries. Use `mise current` to see which versions your shell will run.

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

Cargo's features are optional compile-time flags. Set them in `Cargo.toml`,
Rust's project manifest (like `mix.exs` or `rebar.config`). Add
`dreamvm = "0.1"` under `[dependencies]` for the default `full` feature,
or select just the features your program uses.

```toml
[dependencies]
dreamvm = { version = "0.1", default-features = false, features = ["actors"] }
```

| Feature | Choose it when you need |
| --- | --- |
| `actors` | Local Rust workers with mailboxes, supervision, and Tokio (Rust's async runtime). |
| `fiber` | Add to `actors` for workers that can pause their stack while waiting for a message or reply. |
| `beam-core` | An embedded interpreter to execute compiled `.beam` modules you supply. |
| `beam-std` | `beam-core` plus standard facilities such as ETS (in-memory key-value tables), files, networking, and crypto. Supply library code through a bundle or code path. |
| `grains` | Workers addressed by key, with state you can persist across activations. Combine with `actors` in a native Rust app. |
| `cluster` | Communication between named nodes. Add it to `actors` for distributed Rust processes. |
| `full` (default) | Actors, BEAM execution with JIT compilation, grains, and clustering with TLS. |

To read a compiled module or decode an external term (a serialized BEAM
value), add [a standalone format crate](../standalone-erly-crates.md)
directly. You can use it without starting a VM.

## Start a project

For a Cargo-only project, [start from Rust](02-start-from-rust.md). If you'd
like the CLI to generate the Rust project and its `dreamvm.toml` together,
run `dreamvm new --native parcel_counter`. Use `--erlang`, `--elixir`, or
`--gleam` in place of `--native` for a project in that language with a typed
Rust service. To keep an existing project, follow [Start from BEAM](03-start-from-beam.md).

Mixed-language starters use Cargo patches to build against the SDK bundled
with the CLI. For an existing mixed project, [`dreamvm init`](../../reference/cli/project-and-dev.md#initialize-and-inspect-configuration-dreamvm-init-dreamvm-config)
sets up those patches.
