# Installing DREAM

DREAM is currently distributed as source. The crates are not published to
crates.io and there are no supported prebuilt release archives yet.

## Build requirements

A source checkout needs:

- the Rust toolchain pinned in `mise.toml` and `rust-toolchain.toml` (currently
  Rust 1.94);
- the DREAM repository and its sibling erly checkout at `../erly/`;
- `mise` for the Erlang and Elixir versions pinned in `mise.toml`;
- a C toolchain and the normal native build dependencies used by Cargo crates.

The pinned Gleam toolchain is needed for Gleam examples and Gleam application
producers, not for the default DREAM binary.

The default CLI build packages the pinned OTP and Elixir module trees into the
binary. OTP and Elixir are therefore build-time requirements. The resulting
binary does not need a system OTP or Elixir installation to run the embedded
modules.

## Build from source

From the DREAM repository root:

```console
mise install
cargo build --release -p dreamvm-cli
./target/release/dreamvm --version
```

Run `dreamvm doctor` to inspect the runtime embedded in the executable and the
local node prerequisites:

```console
./target/release/dreamvm doctor
```

The normal check is self-contained. It does not look for the source checkout,
`mise.toml`, or an external `erl` when the selected runtime is already embedded
and validated. Contributors can opt into the pinned external OTP check:

```console
./target/release/dreamvm doctor --mise-toml mise.toml
```

## Put the binary on PATH

Install the multi-call binary into a directory on your path:

```console
install -Dm755 target/release/dreamvm "$HOME/.local/bin/dreamvm"
export PATH="$HOME/.local/bin:$PATH"
dreamvm --version
```

`dreamvm link` adds the supported BEAM-tool names beside that binary:

```console
dreamvm link "$HOME/.local/bin"
```

It creates entries for `erl`, `erlc`, `escript`, `ct_run`, `dialyzer`, `typer`,
`elixir`, `elixirc`, `iex`, and `mix`. Unix uses relative symbolic links.
Other platforms create suffixed executable entries such as `erl.exe`, using
hard links when possible and copies otherwise. Dispatch depends on the
executable basename, so handwritten wrapper scripts are not equivalent.

The command is idempotent. `--force` replaces a stale entry only when its DREAM
ownership record still matches its contents. It never replaces an unrelated
file. An exact copy of the current executable can be adopted safely if it has no
ownership record. If a concurrent change prevents rollback, DREAM leaves the
original files in a reported recovery directory instead of overwriting the new
arrival.

Verify a few entry points:

```console
dreamvm --version
erl --version
iex --version
```

## Build a binary with native crates

A default distribution build carries the unpublished DREAM and erly Cargo
sources needed by `dreamvm build`. The generated project refers to those
sources through `.dreamvm/source`, so `--eject` output can be copied or checked
into another repository and built there without the original DREAM checkout.
Local native crate paths remain relative to the application layout, so copy the
application tree when it contains path-based native crates.

```console
dreamvm build --manifest dream.build.toml --eject build/dreamvm
cp -a . /another/workspace/my-app
cargo check --manifest-path /another/workspace/my-app/build/dreamvm/Cargo.toml
```

Assembly runs Cargo against the source and runtime archives carried by the
distribution executable. An ordinary application build, or a rebuild of an
ejected project, therefore needs the Rust and native build toolchains but not a
separate OTP or Elixir installation. When a rebar3 or Gleam producer omits its
`tool` setting, DREAM imports a matching host executable or downloads the
checked pinned release and keeps it in the producer-tool cache. Project tasks
still need any other programs they invoke, such as Git or a native compiler.
Building the DREAM distribution itself still uses the language versions pinned
in `mise.toml`.

The assembled application is runtime-only and does not carry another copy of
the source bundle; use the installed distribution binary for subsequent
assembly.

These compatibility names do not constitute every file in a conventional OTP
installation. Keep the pinned toolchain available when a build system needs an
unlisted OTP utility.

## OTP-style release tree

Maintainers testing `mix release` layouts can build the versioned installation
tree:

```console
cargo build --release -p dreamvm-cli
cargo xtask install
```

The command writes under `~/.local/share/dream/<version>/` by default and
prints the exact root. It creates the `bin/`, `erts-*/bin/`, and `releases/`
paths expected by OTP release scripts. Use `--prefix <dir>` or `--vsn <value>`
to override the defaults.

This installer is for release-layout testing. It installs `bin/dreamvm` and
uses `dreamvm link` for every compatibility command DREAM implements, so
`erlc`, `escript`, `dialyzer`, and the Elixir tools run on DREAM rather than a
system BEAM. `run_erl`, `to_erl`, and `erl_call` are not installed because
DREAM does not implement those standalone helpers yet. The `epmd` entry is an
external-daemon compatibility shim; DREAM nodes can use their embedded EPMD
without it.

## Add application code

Default builds contain OTP and Elixir, but not your application or third-party
dependencies. For a distributable application, use `dreamvm build` with a
`[[beam_projects]]` Mix entry or explicit `[[applications]]` trees. The output
contains the selected runtime, application modules, dependency modules, and
`priv` resources; see the [assembly guide](rust-interop/07-assembly.md).

For development and existing loose release trees, add `ebin` directories with
the ordinary code-path mechanisms:

- `-pa <dir>` or `-pz <dir>`;
- `ERL_LIBS` for OTP-style library directories;
- `[code].paths` in `dream.toml`.

The embedded Rust API is different: `DreamConfig::new()` starts with an
empty code path. Use `DreamConfig::library_dir(...)` or `library_dirs(...)`
when an embedded host needs BEAM modules. See
[the embedding guide](rust-interop/14-embedding.md).

## Distribution setup

A distributed node needs a node name and a matching cookie on its peers:

```console
dreamvm daemon --name n1@127.0.0.1 --cookie mycluster
```

The cookie is used by the distribution handshake, not EPMD registration. With
no explicit cookie, DREAM follows its configured cookie policy and normally
uses or creates `~/.erlang.cookie`.

The default EPMD mode is automatic: DREAM uses an existing EPMD when reachable
and can start its embedded EPMD otherwise. Configure an external EPMD address
only when the deployment requires one.

Validate configuration without starting a node:

```console
dreamvm daemon --config dream.toml --check
```

## What is not available yet

- `cargo install dreamvm-cli` and `cargo add dreamvm-native` do not work because
  the crates are not published.
- The local `mise-dream` plugin is development tooling, not a public release
  channel.
- There is no separately published compatibility-wrapper crate; `dreamvm link`
  is the supported basename mechanism.

See [known limitations](known-limitations.md) before evaluating a deployment.
