# Installing DREAM

After building DREAM from source, you will have a single executable that can
run Erlang and Elixir applications and support Rust-owned process homes, and
provide `erl`, `elixir`, `iex`, `mix`, and other familiar BEAM tool commands.
DREAM is currently source-only; there are no published crates or prebuilt
binaries yet.

## Build requirements

A source checkout needs:

- the DREAM repository checkout (which contains both the `erly-*` foundational
  BEAM crates and `dreamvm-*` runtime crates under `crates/`);
- the Rust toolchain pinned in `mise.toml` and `rust-toolchain.toml` (currently
  Rust 1.100.0);
- [`mise`](https://mise.jdx.dev) for the toolchains pinned in `mise.toml`,
  including Erlang/OTP 29.1.2 and Elixir 1.20.5-otp-29;
- `just`, the command runner holding the canonical build and test recipes;
- a C toolchain and the normal native build dependencies used by Cargo crates.

Gleam examples and Gleam application producers use the pinned Gleam 1.19.2
toolchain; the default DREAM binary does not need Gleam.

The default CLI build includes the Erlang and Elixir standard libraries in the
binary. Erlang/OTP and Elixir are therefore needed at build time. The resulting
binary runs without a separate Erlang or Elixir installation.

## Build from source

Clone the repository, review `mise.toml`, and install the pinned toolchains.

```console
git clone https://github.com/erly-dreamer/dreamvm.git
cd dreamvm
mise trust
mise install
mise current
```

`mise current` prints what is actually active, which is the first thing to
check if a build fails with a toolchain mismatch.

To verify a minimal Rust-only VM without Erlang or Elixir code, run the native
counter example:

```console
mise exec -- cargo run --manifest-path examples/native-counter/Cargo.toml
```

```text
count: 50
shutdown: Drained
```

To build the full `dreamvm` multi-call executable with bundled OTP and Elixir
standard libraries:

```console
mise exec -- cargo build --release -p dreamvm-cli
./target/release/dreamvm --version
./target/release/dreamvm doctor
```

If you configured a custom Cargo target directory, use its `release/dreamvm`
path in place of `target/release/dreamvm`.

`dreamvm doctor` inspects the runtime embedded in the executable and the local
node prerequisites. The normal check is self-contained: it does not look for
the source checkout, `mise.toml`, or an external `erl` when the selected
runtime is already embedded and validated. Contributors can opt into the pinned
external OTP check:

```console
./target/release/dreamvm doctor --mise-toml mise.toml
```

If a build fails on a toolchain mismatch (for example, `RUSTUP_TOOLCHAIN`
overriding `rust-toolchain.toml`), see [Troubleshooting](troubleshooting.md).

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
`elixir`, `elixirc`, `iex`, `mix`, `run_erl`, `to_erl`, `heart`, and
`erl_call`. Unix uses relative symbolic links. Other platforms create
suffixed executable entries such as `erl.exe`, using hard
links when possible and copies otherwise. Dispatch depends on the executable
basename, so handwritten wrapper scripts are not equivalent.

The command is idempotent. `--force` replaces a stale entry only when its DREAM
ownership record still matches its contents. It never replaces an unrelated
file. An exact copy of the current executable can be adopted safely if it has
no ownership record. If a concurrent change prevents rollback, DREAM leaves the
original files in a reported recovery directory instead of overwriting the new
arrival.

Verify a few entry points:

```console
dreamvm --version
erl -version
iex --version
```

On Unix, you can also install the checkout with the
[local mise plugin](../../mise-dream/README.md).

## Build a binary with native crates

A default distribution build carries the unpublished DREAM and erly Cargo
sources needed by `dreamvm build`. The generated project refers to those
sources through `.dreamvm/source`, so `--eject` output can be copied or checked
into another repository and built there without the original DREAM checkout.
Local native crate paths remain relative to the application layout, so copy the
application tree when it contains path-based native crates.

```console
dreamvm build --eject build/dreamvm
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
mise exec -- cargo build --release -p dreamvm-cli
mise exec -- cargo xtask install
```

The command writes under `~/.local/share/dream/<version>/` by default and
prints the exact root. It creates the `bin/`, `erts-*/bin/`, and `releases/`
paths expected by OTP release scripts. Use `--prefix <dir>` or `--vsn <value>`
to override the defaults.

This installer is for release-layout testing. It installs `bin/dreamvm` and
uses `dreamvm link` for every compatibility command DREAM implements, so
`erlc`, `escript`, `dialyzer`, and the Elixir tools run on DREAM rather than a
system BEAM. On Unix it also installs `run_erl` and `to_erl`: generated release
daemon commands can own their PTY, FIFO pair, and rotating log without a system
ERTS, and operators can attach through the standard version-1 pipe protocol.
On Unix it also installs `heart`, the watchdog OTP's `heart.erl` starts when a
node is given `-heart`: if the node stops beating, the watchdog kills what is
left of it and runs `HEART_COMMAND`. It installs `erl_call`, which connects to
a running node over distribution and runs code on it, so shell scripts that
drive a node that way keep working. The `epmd`
entry is an external-daemon compatibility shim; DREAM nodes can use their
embedded EPMD without it.

A normal Mix release includes C ERTS and its generated script selects that
bundled runtime. To make the unmodified `bin/<app>` script select DREAM from
the target `PATH`, build an exact-version release without bundled ERTS:

```elixir
releases: [
  my_app: [include_erts: false]
]
```

Mix disables its release hot-code-upgrade tasks when `include_erts: false`. Use
this artifact shape only when deployment replaces the whole node.

Then place this installation's `bin/` first on `PATH` before invoking the
release script. `start`, `start_iex`, `eval`, `rpc`, `remote`, and the related
commands reach DREAM through `erl`; `daemon` and `daemon_iex` additionally use
DREAM's `run_erl`. Mix requires the target runtime to have the exact ERTS
version used to assemble an `include_erts: false` release, so build it with the
OTP version pinned by this DREAM distribution. The native `dreamvm daemon
--release-root <path>` route remains the simpler choice for an existing release
that already bundles C ERTS.

## Add application code

Default builds contain OTP and Elixir, but not your application or third-party
dependencies. For a distributable application, declare your BEAM producer
(`[project] beam`) or pre-built application trees (`[[project.applications]]`)
in `dream.toml` and run `dreamvm build`. The output contains the selected
runtime, application modules, dependency modules, and `priv` resources; see
[Application assembly](assembly.md) and the
[unified `dream.toml` configuration reference](../reference/configuration.md).

For development and existing loose release trees, add `ebin` directories with
the ordinary code-path mechanisms:

- `-pa <dir>` or `-pz <dir>`;
- `ERL_LIBS` for OTP-style library directories;
- `[project] code_paths` in `dream.toml`.

The embedded Rust API is different: `VmConfig::new()` starts with an empty code
path. Use `VmConfig::library_dir(...)` or `library_dirs(...)` when an embedded
host needs BEAM modules. See
[the embedding guide](../reference/rust-sdk/embedding.md).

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

## What to do next

With `dreamvm` on your path, try one of these:

- Run the native counter example to see a typed Rust service in action: `cargo
  run --manifest-path examples/native-counter/Cargo.toml`
- Create a new project: `dreamvm new --native my-service` for pure Rust, or
  `dreamvm new --elixir my-app` for a mixed Rust and Elixir application.
- Read the [guides](README.md) to learn how to build with DREAM,
  starting from your background ([Rust](coming-from-rust.md) or
  [Erlang/Elixir](coming-from-beam.md)).
- Browse the [example directory](../../examples/README.md) for more runnable
  starting points.

## What is not available yet

- `cargo install dreamvm-cli` and `cargo add dreamvm` do not work
  because the crates are not published.
- There is no separately published compatibility-wrapper crate; `dreamvm link`
  is the supported basename mechanism.

See [known limitations](../reference/known-limitations.md) before evaluating a deployment.
