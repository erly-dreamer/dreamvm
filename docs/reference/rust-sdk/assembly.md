# Build a mixed Rust and BEAM application

This page specifies the exact assembly contract for `dreamvm build` and
`dreamvm-build`: producer execution (`mix`, `rebar3`, `gleam`), output and
lockfile rules, pre-warmed `.rodata` boot snapshots, archive limits, native
crate linking, and build provenance.

For a hands-on walkthrough, start with the
[assembly guide](../../guides/assembly.md). For the full `dreamvm.toml` schema
and precedence rules, see the [configuration reference](../configuration.md).
For production deployment of assembled binaries (`build/<name>`), see
[Deployment](../operations/deployment.md) and the
[single-binary and ops example](../../../examples/13-single-binary-and-ops/).

## Prerequisites and producer-tool cache

Application assembly requires:

- a `dreamvm` distribution executable built with the default `embedded-source`
  feature (an already-assembled application binary omits compilation sources
  and cannot run `dreamvm build`);
- the Rust toolchain matching the bundled DREAM sources; and
- network access only when a required `rebar3` or `gleam` release or uncached
  package is absent from the host and DREAM's caches.

`dreamvm` supplies the pinned OTP and Elixir runtime archives directly. A `mix`
producer runs the distribution executable's own `mix` command unless `tool`
overrides it. When `tool` is omitted for `rebar3` or `gleam`, DREAM imports a
matching `mise.toml`-pinned host binary or downloads and SHA-256-verifies the
official release into `$XDG_CACHE_HOME/dreamvm/tools` (or
`$HOME/.cache/dreamvm/tools`, overridable via `DREAMVM_BUILD_TOOL_CACHE`),
verifying its digest before each reuse.

For embedded runtime archives, OTP defaults to storing its 202 boot-path `.beam`
entries uncompressed (`DREAMVM_EMBED_OTP_ZIP_POLICY=boot-beams-stored`, with
`deflated` as the compact opt-out), and Elixir defaults to storing `ebin`
entries uncompressed (`DREAMVM_EMBED_ELIXIR_ZIP_POLICY=ebin-stored`, with
`deflated` as the compact opt-out).

## Output path, `Cargo.lock`, and `--target`

Place `dreamvm.toml` at the project root:

```toml
[project]
name = "my_app"
runtime = "elixir"

[[project.beam_projects]]
kind = "mix"

[rust]
manifest = "native/my_app_native/Cargo.toml"
```

Build the self-contained executable:

```console
dreamvm build
```

- **Default output (`build/<name>`):** Without `--output` or `[build] output`,
  `dreamvm build` writes the executable to `build/<name>` (`build/my_app`, plus
  `.exe` or `.wasm` where the target requires that suffix).
- **Locked builds (`--locked`):** `Cargo.toml` and `Cargo.lock` own the Rust
  dependency graph. Passing `--locked` requires an up-to-date `Cargo.lock` (and
  locked BEAM manifests such as `mix.lock` or `manifest.toml`). The build exits
  with status `5` if resolution would add or change an external package: every
  external package must be one that `Cargo.lock` (or the SDK's own lock) pins,
  and a pinned checksum must carry through unchanged. Each path package that
  `Cargo.lock` records (other than the SDK's own crates) must keep its locked
  version and may not gain a dependency the lock does not record; dropping one
  is not an error. DREAM does not compare the dependency edges between pinned
  external packages, because Cargo unifies features across the assembled
  graph and may add edges among packages the lock already pins:

  ```console
  dreamvm build --locked
  ```

- **Cross-target builds (`--target`):** Pass `--target <TRIPLE>` when the Rust
  target and linker are installed:

  ```console
  dreamvm build --locked --target x86_64-unknown-linux-musl
  ```

  Without `--target`, the build uses `DREAMVM_TARGET`, then `[build] target`
  (a profile's first), then Cargo's host triple, which DREAM resolves
  explicitly so ambient Cargo target settings do not alter the output target
  unexpectedly. The same triple selects the `[targets.<triple>]` overlays.

## Scratch directories and package caches

- **Build scratch (`--scratch-dir` / `DREAMVM_BUILD_SCRATCH_DIR`):** Without
  `--eject`, DREAM creates a self-cleaning workspace under
  `$XDG_CACHE_HOME/dreamvm/build` or `$HOME/.cache/dreamvm/build` (including
  private `MIX_BUILD_PATH` and `MIX_DEPS_PATH`) and removes it on completion or
  failure. `--scratch-dir` or `DREAMVM_BUILD_SCRATCH_DIR` relocates that
  workspace onto another disk without falling back to `/tmp`.
- **Package-object cache (`--package-cache` / `DREAMVM_BUILD_PACKAGE_CACHE`):**
  Stores Hex (`hex/`), rebar3 (`rebar3/`), and Gleam package objects under one
  shared root across projects while keeping per-project build and dependency
  trees isolated.

## Producer contracts (`mix`, `rebar3`, `gleam`)

Each `[[project.beam_projects]]` entry resolves `project` and path-qualified
`tool` overrides relative to `dreamvm.toml` and enforces a per-step deadline
(`timeout_seconds`, default `1800` seconds / 30 minutes) across dependency
inspection, fetch, and compile. On Unix, timed-out commands terminate their
entire process group; captured `stdout` and `stderr` retain up to `1 MiB` per
stream (head + tail with exact omitted-byte counts). The lock snapshots taken
before and after each producer step read at most `16 MiB`; a larger lock file
fails its snapshot read.

- **Mix (`kind = "mix"`):** Runs `mix deps --all`, `mix deps.get --check-locked`
  (when dependencies exist, requiring an unchanged `mix.lock`), and
  `mix compile` under `MIX_ENV=prod`. Dereferences `priv` symlinks, includes
  consolidated protocols, and embeds the full resolved OTP application graph.
  At runtime, assembled CLI-backed binaries route `System.cmd("mix", ...)` and
  sibling BEAM launcher names back to the same binary via a private tool
  directory.
- **rebar3 (`kind = "rebar3"`):** Runs `rebar3 compile` (`_build/default/lib`)
  or `rebar3 as <profile> compile` (`_build/<profile>/lib`), failing if
  `rebar.lock` is created or modified during assembly.
- **Gleam (`kind = "gleam"`):** Runs `gleam export erlang-shipment` and packs
  `build/erlang-shipment`, requiring an Erlang-target project with an unchanged
  `manifest.toml`.

Each producer must emit complete OTP application directories containing one
`ebin/*.app` file and at least one `.beam` module.

## Runtime profiles and pre-warmed `.rodata` snapshots

| `[project] runtime` | Embedded archives | Use it for |
| --- | --- | --- |
| `none` | No BEAM runtime archives | Pure-Rust actor binaries |
| `minimal` | Declared application archives only | Self-contained `.beam` payloads whose full `.app` dependency closure is bundled |
| `otp` | Pinned OTP archive + bundled apps | Erlang and Gleam applications without Elixir dependencies |
| `elixir` | Pinned OTP and Elixir archives + bundled apps | Elixir, Mix, and Phoenix applications |

### Pre-warmed boot snapshots (`[build] snapshot = true`)

`snapshot = true` (default, or `--snapshot`) loads bundled `.beam` modules,
boot support modules, and core runtime modules into a single-scheduler build-time
VM at the quiescent pre-network boundary, compacts live actor heaps into
read-only old-generation slices, seals boot atoms, and compiles a
`PrevalidatedBootImage` into `.rodata`. Bounded `run` invocations without extra
code-path overrides restore directly from `.rodata` while advancing local
reference IDs and reseeding OS randomness; `daemon`, `erl`, and interactive
tool subcommands boot from the embedded runtime bundle. Snapshot capture
rejects open OS sockets, files, ports, and unserializable native resources.

On first host lookup, `otp` and `elixir` executables materialize OTP's
`inet_gethost` port helper under
`$XDG_CACHE_HOME/dreamvm/erts-bin/<digest>/inet_gethost` (or
`$HOME/.cache/dreamvm/erts-bin`, falling back to the OS temp directory); nothing
is written beside the assembled binary.

## Explicit OTP application trees and archive limits

`[[project.applications]]` embeds pre-built OTP application directories in
manifest order:

```toml
[project]
runtime = "otp"

[[project.applications]]
name = "my_app"
version = "1.2.3"
path = "_build/prod/lib/my_app"
```

- Includes regular files recursively under `ebin/` (required, with matching
  `ebin/<name>.app` name and version) and `priv/` (optional), omitting `src/`,
  `test/`, and `doc/`.
- Rejects overlapping roots, symlinks, path traversal, dynamic native
  libraries, executable port binaries, and duplicate application names.
- Normalizes archive paths, modes, timestamps, and entry order.
- Supports read-only `file:*`, `prim_file:*`, `File.stat/1`, `filelib`, and
  `code:priv_dir/1` directly against the embedded archive:
  - opening a bundled asset for write or append returns `{error, eacces}`;
  - writing or truncating an open bundled descriptor returns `{error, ebadf}`;
  - `prim_file:read_handle_info_nif/1` on a bundled descriptor returns
    `{error, enotsup}`; and
  - passing a closed raw handle or negative offset to `socket:sendfile` or
    `prim_file:get_handle_nif/1` returns `{error, einval}` (`{error, badarg}`
    from `prim_inet:sendfile/4`).

Archive size ceilings:

| Scope | Limit |
| --- | --- |
| Applications per executable | `256` |
| Aggregate compressed application archives | `1 GiB` |
| Aggregate uncompressed application bytes | `2 GiB` |
| Aggregate archive entries | `65,536` |
| Entries per application | `16,384` |
| Uncompressed bytes per application | `512 MiB` |
| Single file size / `.app` file size | `128 MiB` / `1 MiB` |

Rust-owned binaries that keep their own `fn main()` can pack an OTP application
directory from `build.rs` with `dreamvm_build::pack_application`:

```rust,no_run
let bytes = dreamvm_build::pack_application(
    "my_app",
    "1.2.3",
    std::path::Path::new("target/beam/my_app"),
)?;
std::fs::write(std::path::Path::new(&std::env::var("OUT_DIR")?).join("my_app.zip"), bytes)?;
# Ok::<(), Box<dyn std::error::Error>>(())
```

Pass the resulting bytes to `EmbeddedApplication`, `ApplicationBundle`, and
`RuntimeBundle`; see [Embed DREAM in a Rust application](embedding.md).

## Link native Rust crates

Under `[rust]` in `dreamvm.toml`, Cargo settings (`manifest`, `packages`,
`features`, `default_features`, `cargo_profile`, `build_tool`, `rustflags`, and
`companion_modules`) link native Rust crates (`#[bif]`, `register_service!`,
`dreamvm-liveview`, and Rustler 0.37.4 crates) statically into the executable:

```toml
[project]
name = "my_app"
runtime = "elixir"

[[project.beam_projects]]
kind = "mix"

[rust]
manifest = "native/local_native/Cargo.toml"
default_features = false
features = ["unicode"]
```

- **Automatic Rustler 0.37.4 shim:** When a linked crate depends on `rustler`
  (`0.37.4`), `dreamvm build` patches `rustler` to DREAM's source shim
  automatically; see the
  [Rust BIFs and Rustler NIFs example](../../../examples/07-rust-bifs-and-rustler-nifs/),
  [Phoenix and Rust LiveView example](../../../examples/10-phoenix-rust-liveview/),
  and [Rustler compatibility report](../rustler-compatibility-report.md).
- **Unwinding requirement:** Assembly rejects `panic = "abort"` in `RUSTFLAGS`
  or `CARGO_BUILD_RUSTFLAGS` because native panic isolation requires unwinding;
  see [Failures, exits, and cancellation](lifecycle.md).
- **SDK facade:** Linked crates depend on `dreamvm` (see
  [Write Rust functions that BEAM code can call](native-functions.md) and
  [Choose where native Rust runs](process-homes.md)). BEAM code starts
  registered native services via `dreamvm_native:spawn_link/2,3`
  (`DreamVM.Native.spawn_link/2,3`).

## Runtime startup, filesystem overrides, and `--eject`

Bundling places applications on the code path without starting them
automatically. Configure `[project] start_apps = ["my_app"]` in `dreamvm.toml`
or pass repeatable `--start APP` to `daemon`:

```console
./build/my_app daemon --config dreamvm.toml
```

Operator runtime overrides (`--config`, `DREAMVM_CONFIG`, `dreamvm.local.toml`)
stay external to the assembled binary. `-pa` and then `[project] code_paths`
directories come before the bundled applications, so `./build/my_app erl -pa ...`
can load edited modules ahead of the embedded ones. Bundled applications come
before OTP and `ERL_LIBS`, and `-pz` directories come last, so those two only add
modules the executable does not bundle. `-mode embedded` ignores `ERL_LIBS`.
Nothing on the path replaces the modules OTP preloads, such as `erlang` and
`counters`.

Pass `--eject <DIR>` to retain the generated Cargo workspace (`.dreamvm/source`
and `.dreamvm/runtime` archives) for inspection or offline rebuilds:

```console
dreamvm build --eject build/assembled
```

Re-running an ejected build updates changed files in place while preserving
unchanged file mtimes for incremental Cargo reuse. Runtime archives are named
by content (`otp-<sha256>.zip`), so a rebuild that fails leaves the previous
archives and the Cargo configuration naming them usable; archives the new
configuration no longer names are removed once it is written. A generation
with no applications also retires the previous generation's `.dreamvm/notices`
third-party license directory. Assembled `otp` and `elixir`
binaries report manifest, lockfile, application-bundle, and runtime-archive
SHA-256 digests via `dreamvm:build_info/0` (verified by `dreamvm doctor`).
