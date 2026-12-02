# Application assembly

`dreamvm build` packages your BEAM applications, linked Rust crates, and
runtime libraries from `dreamvm.toml` into one standalone executable at
`build/<project.name>` that you can copy to a server and run directly:

```console
$ dreamvm build --locked
$ ./build/my_app daemon
```

Pass `--output PATH` or set `[build] output` to write the binary elsewhere.
The assembled binary bundles the configured runtime (`none`, `minimal`, `otp`,
or `elixir`), compiled OTP applications and `priv` assets, linked Rust
services, `#[bif]` modules, and supported Rustler crates into a single
deployment artifact without workstation build tools.

For the complete `dreamvm.toml` schema and precedence rules, see the
[configuration reference](../reference/configuration.md) and
[building a mixed application](../reference/rust-sdk/assembly.md).

## Describe the application in `dreamvm.toml`

Run `dreamvm init` in an existing Mix, rebar3, Gleam, or Cargo repository to
generate a starter `dreamvm.toml`, or write one directly at the project root:

```toml
[project]
name = "my_app"
runtime = "otp"
beam = { kind = "rebar3" }
start_apps = ["my_app"]

[build]
codegen = "jit"
snapshot = true
allocator = "jemalloc"
```

How `dreamvm build` resolves a `dreamvm.toml` project:

1. **`[project]`** selects `runtime` (`"none"`, `"minimal"`, `"otp"`, or
   `"elixir"`), a single BEAM producer (`beam = { kind = "mix" | "rebar3" | "gleam" }`)
   or multiple producers (`[[project.beam_projects]]`), any pre-built OTP
   application trees (`[[project.applications]]` with `name`, `path`, and
   optional `version`), and the applications to start at boot (`start_apps`).
2. **`[rust]`** auto-discovers `native/Cargo.toml`, `native/service/Cargo.toml`,
   or root `Cargo.toml` (unless `manifest` is set explicitly) and links
   workspace library crates that depend on `dreamvm`, `dreamvm-liveview`, or
   `rustler`. Workspace members are the ones Cargo reports (`members` globs,
   `exclude`, and path dependencies inside the workspace), read with that
   workspace's own `.cargo/config.toml`, wherever `dreamvm build` runs from.
   When a crate depends on `rustler`, DREAM automatically patches in its
   safe-Rust Rustler compatibility shim; the BEAM wrapper's `load_nif/2`
   call activates those linked callbacks for its exact loaded module version.
   List pure-Rust `#[bif]` module names under `[rust] companion_modules` to
   synthesize discoverable `.beam` stubs. Each name must be unique and must not
   match a module the application already ships; `dreamvm build` stops and
   names the conflict instead of replacing a `.beam` file.
3. **`--locked`** enforces committed `Cargo.lock` and BEAM lockfiles
   (`mix.lock`, `rebar.lock`, `manifest.toml`) in CI so builds stay
   reproducible.
4. **`--eject DIR`** writes out the generated Cargo workspace for inspection or
   building on a separate build host with plain Cargo.

## Package OTP applications and boot order

An OTP application bundles a set of modules, a root supervision tree, a live
configuration environment, and a list of prerequisite applications. Because
each `.app` file declares its dependencies, listing your top-level application
in `[project] start_apps` (or passing `--start my_app` on the command line)
starts `kernel`, `stdlib`, and every required dependency in order and stops
them in reverse on shutdown. If any declared application fails to start, boot
aborts cleanly instead of serving traffic from a half-started node.

`dreamvm.toml` packages applications in two ways:

- **Source producers:** `[project] beam` (or `[[project.beam_projects]]`) runs
  Mix, rebar3, or Gleam and embeds the compiled application trees and their
  `priv` files.
- **Pre-built application trees:** `[[project.applications]]` embeds an
  existing directory containing `ebin` and optional `priv` assets without
  running a BEAM build tool:

```toml
[[project.applications]]
name = "my_app"
version = "1.0.0"
path = "path/to/my_app"
```

When embedding BEAM code from a custom Rust `build.rs`, `dreamvm-build` provides
lightweight builders (`ErlangApp`, `RebarApp`, `MixApp`, and `GleamApp`) that
compile sources and pack `.zip` archives (`Deflated` compression by default)
without pulling the CLI's AOT or JIT assembler crates into your build script.

Embedded `priv` assets remain readable through ordinary `file:open/2`,
`file:consult/1`, `file:sendfile/2,5`, and `socket:sendfile/5` calls directly
from the immutable bundled archive, so web servers and asset pipelines serve
them without extracting temporary files to disk. See
[coming from Rust](coming-from-rust.md) for a plain-English comparison of Rust
crates and OTP applications.

## Choose codegen, tree-shaking, and feature presets

Configure `[build]` in `dreamvm.toml` (or per-target `[targets.<t>.build]`, or
CLI flags `--codegen`, `--shake`, `--snapshot`/`--no-snapshot`, and
`--strip`/`--no-strip` on `dreamvm build`) to match
your deployment target:

- **Server (`codegen = "jit"`, `runtime_features = ["server"]`):** Tiered
  Cranelift JIT compilation (compiling hot functions and hot loops on the fly),
  `jemalloc`, Erlang distribution, TLS, ports, and read-only boot snapshots
  embedded in the binary's `.rodata` section (`snapshot = true`) for fast cold
  starts. The production binary omits development-only build code such as
  `dreamvm-build` and the `dreamvm dev` hot reload.
- **AOT and W^X-locked targets (`codegen = "aot-only"`, `runtime_features = ["mobile-aot"]`, `allocator = "system"`):**
  Emits and links static `.text` `.o` objects ahead of time so the executable
  runs without a runtime JIT compiler or writable executable memory mappings.
  Use `codegen = "aot"` when static AOT should keep the JIT compiler available
  for dynamically loaded code, or `codegen = "aot-closed"` for direct
  cross-module call relocations and pure leaf inlining across a closed module
  set. A module left out of native compilation still runs; a module DREAM
  cannot load at all is named in a build warning.
- **Whole-program dead-code elimination (`--shake=modules|deep`):** Prunes
  `.beam` modules that nothing can reach from the applications' start
  callbacks, the `[project] entry` module, `[project] start_apps`, and
  `[build] keep_modules` (`modules`), and also strips debug and documentation
  chunks (`deep`) before embedding. A module counts as reachable when another
  reachable module names it, including through `apply/3` with a constant
  module atom or a `fun Module:Function/Arity` value, and modules with an
  `-on_load` hook stay with their application. If a `.beam` file cannot be
  decoded, the build stops and names it instead of guessing what it uses.
- **Rust-only actor services (`[project] runtime = "none"`):** Compiles your
  Cargo binary directly to `build/<project.name>`, linking only the `dreamvm`
  Cargo features declared in `Cargo.toml` (such as `features = ["actors"]`,
  adding `"cluster"` for TCP Erlang distribution or `"grains"` for durable
  virtual actors).

## Run and inspect the assembled binary

Run the assembled binary as a supervised daemon with health probes and
structured JSON logging:

```console
$ DREAMVM_CONFIG=/etc/my_app/dreamvm.toml \
  DREAMVM_COOKIE="$CLUSTER_COOKIE" \
  ./build/my_app daemon
```

- Set `[observability] health_bind = "0.0.0.0:9090"` (or `DREAMVM_HEALTH_BIND`)
  to expose `GET /healthz` and `GET /readyz`.
- `SIGTERM` and `SIGINT` trigger clean OTP `init:stop/0` supervision-tree
  shutdown; configure service-manager stop ceilings (such as `systemd`'s
  `TimeoutStopSec=`) as described in the
  [deployment reference](../reference/operations/deployment.md).
- Run `./build/my_app doctor` inside the deployment image to verify archive
  digests and runtime prerequisites before traffic cutover.

## Worked examples

- [Single-binary packaging and operations](../../examples/13-single-binary-and-ops/README.md):
  assembles an Elixir and Rust application into `build/ops_demo` with `.rodata`
  snapshots, tree-shaking, `dreamvm top`, and `dreamvm inspect crashdump`.
- [Rust BIFs and Rustler NIFs](../../examples/07-rust-bifs-and-rustler-nifs/README.md):
  assembles a Mix application with `#[bif(typed)]` companion modules and a
  statically linked Rustler crate.
- [Rust and Elixir services](../../examples/06-rust-and-elixir-services/README.md):
  a Rust-outer binary embedding a Mix application via `dreamvm.toml`.
- [Phoenix acceptance application](../../acceptance/phoenix_app/): full
  BEAM-only Phoenix assembly with HTTP, LiveView, Channels, PubSub, Presence,
  and cluster tests.

## Related reading

- [Configuration reference](../reference/configuration.md)
- [Building a mixed application (SDK reference)](../reference/rust-sdk/assembly.md)
- [Deployment and operations reference](../reference/operations/deployment.md)
