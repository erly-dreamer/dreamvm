# Install DREAM

The `dreamvm` executable runs Erlang and Elixir code, starts Rust services,
and builds applications you can copy to another machine. Download a release
binary from [GitHub Releases](https://github.com/erly-dreamer/dreamvm/releases)
or build the CLI from source below. The CLI crate itself is not published to
crates.io, so `cargo install dreamvm-cli` is not used.

## Build from source

On the build machine you'll need Git, a C compiler and linker, and
[mise](https://mise.jdx.dev/) to install the checkout's pinned toolchains.
For this version they include Rust 1.100.0, Erlang/OTP 29.1.2, Elixir
1.20.5 built for OTP 29, Gleam 1.19.2, and rebar3 3.25.1.
The commands below use a Unix shell.

```sh
git clone https://github.com/erly-dreamer/dreamvm.git
cd dreamvm
mise trust
mise install
mise current
mise exec -- cargo install --locked --path crates/dreamvm-cli --root "$HOME/.local"
export PATH="$HOME/.local/bin:$PATH"
dreamvm --version
```

Cargo, Rust's build tool, has installed the executable in `$HOME/.local/bin`.
Keep that directory on your shell's `PATH` so you can use `dreamvm` outside
the checkout. If a compiler reports a version mismatch, compare `mise current`
with the pins above and follow the [troubleshooting guide](troubleshooting.md).
Repository development and test setup are in the [contributor guide](../../CONTRIBUTING.md).

## Try the installed runtime

```console
$ dreamvm elixir -e 'IO.puts(Enum.sum([1, 2, 3]))'
6
```

That sum used the Elixir standard library inside the executable. Erlang and
Elixir were needed to build it, but a compatible host can run that same
command with just the binary. To see the versions bundled in your copy, run
`dreamvm doctor --compat`. For a check of the installation and its host,
run `dreamvm doctor`.

If a script expects commands named `erl`, `iex`, or `mix`, you can give it
those names too. Preview the entries before installing them alongside
`dreamvm`.

```sh
dreamvm link --list "$HOME/.local/bin"
dreamvm link "$HOME/.local/bin"
```

With this directory first on `PATH`, typing `iex` now opens DREAM's Elixir
shell. The [launcher reference](../reference/cli/beam-launchers.md#compatibility-command-names-dreamvm-link)
lists the available names and explains how existing entries are handled.

## Use the Rust SDK crates

For standalone Rust applications, add `dreamvm` directly from crates.io in
`Cargo.toml` (for example `dreamvm = { version = "0.1", default-features = false, features = ["actors"] }`,
or `dreamvm = "0.1"` for the full BEAM and Rust runtime). Standalone format
crates such as `erly-beam` and `erly-etf` can also be added directly from
crates.io without linking the VM.

For mixed BEAM and Rust projects, use the SDK version that matches your
installed `dreamvm` CLI. A Rust library scaffolded by `dreamvm new --elixir`
declares `dreamvm = "=0.1.0"` in `Cargo.toml`, extracts the matching SDK into
`.dreamvm/source`, and writes a `.cargo/config.toml` patch so offline builds
and `rust-analyzer` resolve the exact bundled SDK without extra setup. In an
existing mixed project, run `dreamvm init` to generate `dreamvm.toml` and set
up those SDK patches automatically.

## Build your application

From a Mix, rebar3, Gleam, or Cargo project, run `dreamvm init` once to
create `dreamvm.toml`. Use `dreamvm test` while you work and `dreamvm build`
to create `build/<project.name>`. Keep the workstation CLI for future builds.
For a first application, try [a Rust service](getting-started.md) or
[package a Mix project and run it from an empty directory](assembly.md).

## Mix release trees and distributed nodes

If you already deploy a Mix release directory, start it with
`dreamvm daemon --release-root PATH`. The [Mix release reference](../reference/operations/mix-releases.md)
explains the release tree, boot scripts, and runtime configuration.

To connect named nodes, configure a name and a shared distribution cookie
on each host. Check the configuration with `dreamvm daemon --check` before
starting the service, then follow the [distributed cluster guide](distributed-clusters.md)
to connect and probe the nodes.
