# Installing DREAM

Building DREAM from source produces a single `dreamvm` executable that runs
Erlang, Elixir, Gleam, and Rust applications, builds standalone binaries from
`dreamvm.toml`, and provides drop-in `erl`, `elixir`, `iex`, `mix`, and OTP
utility entry points. DREAM is currently pre-1.0 (`0.1.0-dev`) and built from
source; prebuilt binaries and crates.io packages are not published yet.

## Build requirements

A source checkout requires:

- the DREAM repository checkout (which contains both the standalone `erly-*`
  crates and the `dreamvm-*` runtime crates under `crates/`);
- [`mise`](https://mise.jdx.dev) to install the toolchains pinned in `mise.toml`
  and `rust-toolchain.toml` (Rust `1.100.0`, Erlang/OTP `29.1.2`, Elixir
  `1.20.5-otp-29`, Gleam `1.19.2`, `rebar3`, `just`, and `cargo-nextest`);
- a C compiler toolchain and standard native build utilities used by Cargo.

The default `dreamvm-cli` build compiles and embeds the Erlang and Elixir
standard libraries into the executable. Erlang/OTP and Elixir are used at build
time; the resulting `dreamvm` binary runs on its own.

## Build from source

Clone the repository, trust `mise.toml`, and install the pinned toolchains:

```console
git clone https://github.com/erly-dreamer/dreamvm.git
cd dreamvm
mise trust
mise install
mise current
```

`mise current` prints the active toolchain versions and is the first check to
run if a build reports a compiler mismatch.

To verify a Rust-only actor service right away, run the rate-limiter example:

```console
mise exec -- cargo run --manifest-path examples/01-rust-rate-limiter/Cargo.toml
```

To build the full `dreamvm` executable with embedded OTP and Elixir standard
libraries:

```console
mise exec -- cargo build --release -p dreamvm-cli
TARGET_DIR="$(mise exec -- bash scripts/cargo-target-dir.sh)"
"$TARGET_DIR/release/dreamvm" --version
"$TARGET_DIR/release/dreamvm" doctor
```

`scripts/cargo-target-dir.sh` prints the Cargo target directory, which is not
`target/` when you build from a linked worktree or set a custom target.

`dreamvm doctor` validates the embedded runtime and host prerequisites.
Contributors working inside the repository can also verify the pinned external
OTP installation against `mise.toml`:

```console
"$TARGET_DIR/release/dreamvm" doctor --mise-toml mise.toml
```

If a build fails on a toolchain mismatch (such as `RUSTUP_TOOLCHAIN` overriding
`rust-toolchain.toml`), see [Troubleshooting](troubleshooting.md).

## Put the binary on PATH

Install `dreamvm` into a directory on your `PATH`:

```console
TARGET_DIR="$(mise exec -- bash scripts/cargo-target-dir.sh)"
install -Dm755 "$TARGET_DIR/release/dreamvm" "$HOME/.local/bin/dreamvm"
export PATH="$HOME/.local/bin:$PATH"
dreamvm --version
```

Run `dreamvm link` to install the BEAM-tool compatibility launchers beside
`dreamvm`:

```console
dreamvm link "$HOME/.local/bin"
```

`dreamvm link` creates entries for `erl`, `erlc`, `escript`, `ct_run`,
`dialyzer`, `typer`, `elixir`, `elixirc`, `iex`, `mix`, and `heart`, plus
`run_erl` and `to_erl` on Unix and `erl_call` in builds with the
`distribution` feature (relative symlinks on Unix, hard links or copies with
`.exe` suffixes on Windows). Dispatch inspects the executable basename, so shell
wrapper scripts are not equivalent. The command is idempotent: on Unix it
refuses to overwrite regular files or directories even with `--force`, while
`--force` replaces existing symlinks pointing to another target (on Windows,
`--force` replaces only entries matching its DREAM ownership record).

Verify the launchers:

```console
dreamvm --version
erl -version
iex --version
```

On Unix, you can also install the checkout through the
[local mise plugin](../../mise-dream/README.md).

## Build a binary with native crates

A default `dreamvm` build carries the DREAM and `erly-*` Cargo sources required
by `dreamvm build`, outputting assembled executables to `build/<project.name>`
by default. Ejecting an assembly project writes a self-contained Cargo workspace
referring to `.dreamvm/source`, so it can be built in another directory with
Rust alone:

```console
dreamvm build --eject build/ejected-app
cargo check --manifest-path build/ejected-app/Cargo.toml
```

A native crate can instead depend on the SDK by path into the DREAM checkout
that built `dreamvm`, as the repository's examples do
(`dreamvm = { path = "../../../../crates/dreamvm" }`). The generated workspace
then builds against that checkout rather than `.dreamvm/source`, so an ejected
copy needs the checkout at the same path and is not self-contained. Depend on
`dreamvm = "=0.1.0-dev"` for an eject that builds anywhere.

Assembled application binaries (`build/<name>`) carry only the configured runtime
and application bundles; keep the workstation `dreamvm` binary on `PATH` for
subsequent `dreamvm build` runs.

## Mix release trees and distributed nodes

- **Running `mix release` artifacts:** pass `dreamvm daemon --release-root <path>`
  for existing releases, or run `mise exec -- cargo xtask install` (writes under
  `$HOME/.local/share/dream/<version>/` by default) when testing OTP-shaped
  `bin/` and `erts-*/bin/` layouts with `include_erts: false`. See
  [Mix releases](../reference/operations/mix-releases.md) for the complete
  release contract. `--vsn <label>` replaces the default (the workspace
  version) and must be a single token without `/`, `\`, or whitespace, because
  it names the install directory and the release field in `start_erl.data`. The
  command checks the release binary, the `epmd` shim, and the pinned versions
  before writing anything. A failure after that reports the step that failed
  and that the tree may be partially populated; fix the cause and rerun it.
  It leaves a regular `bin/erl` it did not install alone, and `dreamvm link`
  then reports it.
- **Running `epmd`:** the installed `bin/epmd` forwards to an external daemon.
  It uses `$ERL_EPMD_PATH` when set, then the first `epmd` on `PATH`, then the
  newest Erlang that mise has installed. It never selects itself.
- **Starting distributed nodes:** pass `--name` and `--cookie` (or configure
  `[node]` in `dreamvm.toml` and validate with
  `dreamvm daemon --config dreamvm.toml --check`). Without an explicit cookie,
  DREAM follows its cookie policy using `$HOME/.erlang.cookie`. See
  [Distributed clusters](distributed-clusters.md) and
  [Operations deployment](../reference/operations/deployment.md).

## Add application code

To package your own Mix, `rebar3`, Gleam, or Rust project, place a
`dreamvm.toml` manifest at the project root (or generate one with
`dreamvm init`) and run `dreamvm run`, `dreamvm dev`, `dreamvm test`, or
`dreamvm build`. See [Application assembly](assembly.md) and the
[configuration reference](../reference/configuration.md).

For loose `.beam` directories outside a `dreamvm.toml` project, pass `-pa <dir>`,
`-pz <dir>`, or `ERL_LIBS`. When embedding `Vm` directly in Rust, use
`VmConfig::from_project()`, `VmConfig::with_otp()`, `VmConfig::with_elixir()`,
`VmConfig::library_dir(...)`, or a `RuntimeBundle`; see
[Embedding DREAM](embedding.md).

## What to do next

- Run your first example with zero flags:
  `cd examples/01-rust-rate-limiter && dreamvm run && dreamvm test`
- Scaffold a new project: `dreamvm new --native my_service` for pure Rust, or
  `dreamvm new --elixir my_app` for mixed Elixir and Rust.
- Follow [Your first DREAM service](getting-started.md),
  [Coming from Rust](coming-from-rust.md), or
  [Coming from Erlang, Elixir, or Gleam](coming-from-beam.md).
- Browse all 14 runnable projects in [`examples/`](../../examples/README.md).

## Current pre-release limits

- `cargo install dreamvm-cli` and `cargo add dreamvm` are unavailable until the
  crates are published to crates.io; use a local `path` or `git` dependency in
  `Cargo.toml`.
- See [known limitations](../reference/known-limitations.md) before planning a
  production deployment.
