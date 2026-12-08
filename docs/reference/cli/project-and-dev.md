# Project and development commands

Start with `new` for a new application or `init` to bring an existing one to
DREAM. Once you have a manifest, you can work from the project directory.

| Task | Command |
| --- | --- |
| Start a project | [`new`](#create-a-project-dreamvm-new) or [`init`](#initialize-and-inspect-configuration-dreamvm-init-dreamvm-config) |
| See which settings apply | [`config check` and `config effective`](#initialize-and-inspect-configuration-dreamvm-init-dreamvm-config) |
| Work on a running application | [`dev`](#develop-with-hot-reload-dreamvm-dev) or [`run`](#run-a-project-or-a-single-beam-function-dreamvm-run) |
| Exercise or check your code | [`test` and `test --sim`](#run-project-tests-and-simulations-dreamvm-test), [`check --lint` and `check --specs`](#validate-config-lint-native-rust-and-verify-beam-specs-dreamvm-check) |
| Ship an executable | [`build`](#assemble-an-executable-dreamvm-build) |

## Create a project (`dreamvm new`)

`dreamvm new --native` creates a pure-Rust library using DREAM's actor and
supervision model. The starter includes a typed request and reply, a native
service, and a `dreamvm-test` integration test.

```console
$ dreamvm new --native sample-service
$ cd sample-service
$ dreamvm test
```

Choose a destination that doesn't exist yet. Its directory name becomes the
package name unless you pass `--name NAME`. A native starter's Cargo manifest
points directly into `.dreamvm/source`, where the CLI puts its bundled SDK.

Use `--erlang`, `--elixir`, or `--gleam` when the application keeps BEAM code
beside its Rust service:

```console
$ dreamvm new --elixir sample-service
$ cd sample-service
$ dreamvm test
$ dreamvm dev
```

The generated language test calls the typed Rust BIF `dreamvm_math:add/2`.
After leaving the development session, build and run the standalone executable:

```console
$ dreamvm build
$ ./build/sample_service run
```

The executable invokes its configured `[project] entry` and exits when that
function returns. The starter entry calls the Rust counter through the
language's ordinary `gen_server` protocol.

The Erlang starter uses rebar3, the Elixir starter uses Mix, and the Gleam
starter uses Gleam's build tool. In a mixed starter, hyphens in the project
name become underscores in the executable name. Inside `native/service`,
Cargo can check and test the Rust code using the starter's
[SDK source and Cargo patches](../../guides/install.md#use-the-rust-sdk-crates).

## Initialize and inspect configuration (`dreamvm init`, `dreamvm config`)

Run `dreamvm init` in an existing Mix, Phoenix, Gleam, rebar3, or Cargo
project. It writes `dreamvm.toml` and adds `/dreamvm.local.toml`,
`/.dreamvm/`, and `/build/` to `.gitignore`. To replace a manifest that's
already there, pass `--force`.

When it finds a `Cargo.toml` in the root, in `native/`, or in a direct child
of `native/` or `crates/`, the default CLI
also extracts its SDK into `.dreamvm/source`. It uses `cargo metadata` to
find version dependencies and writes patches for them in `.cargo/config.toml`,
so put Cargo on your `PATH`. It preserves existing patch entries and comments,
warns if Cargo would prefer a legacy `.cargo/config`, and seeds a missing
`Cargo.lock`. It writes `dreamvm.toml` last so you can retry a failed setup.

Use `dreamvm init --sync-sdk` to refresh the SDK patches while preserving
an existing `dreamvm.toml`. This also patches the crate named by an explicit
`[rust] manifest`, including crates outside the conventional directories.

```console
$ dreamvm init
$ dreamvm config check
$ dreamvm config effective --profile prod --json
```

`config check` validates the manifest and recognized environment settings
without starting a VM. To find out why a setting took a particular value,
use `config effective`. Each row shows the value and the source that supplied
it, such as a profile, an environment variable, or the command line.

Both commands search parent directories for `dreamvm.toml` or accept an
explicit `--manifest FILE` (alias `--manifest-path`). Use `--config FILE` or
`DREAMVM_CONFIG` to layer a runtime file over it, `--target TRIPLE` to select
target settings, and `--locked` to omit `dreamvm.local.toml`. See the
[configuration reference](../configuration.md) for all fields and their
precedence.

## Develop with hot reload (`dreamvm dev`)

`dreamvm dev` watches BEAM, Gleam, configuration, dependency, and Rust source
files together and applies changes without losing live sockets or shell state.
In Rust-outer projects with a managed BEAM subproject (`[project] beam`), it
also compiles and watches the BEAM subproject and forwards resolved runtime
context (`DREAMVM_MANIFEST`, optional `DREAMVM_CONFIG`, `DREAMVM_PROFILE`,
`DREAMVM_BEAM_LIB_DIRS`, `DREAMVM_OTP_ROOT`, `DREAMVM_ELIXIR_ROOT`)
automatically.

```console
$ dreamvm dev
$ dreamvm dev --port 4000 --force-build
$ dreamvm dev --once path/to/project
```

| Option | Purpose |
| --- | --- |
| `PATH` | Project root containing `dreamvm.toml`, `mix.exs`, `gleam.toml`, `rebar.config`, or `Cargo.toml`. Defaults to the current directory. |
| `--manifest FILE` | Explicit `dreamvm.toml` base manifest (alias `--manifest-path`). |
| `--config FILE` | External operator runtime override layered over `dreamvm.toml`. |
| `--profile NAME`, `--locked` | Select active profile (`dev` by default) or ignore `dreamvm.local.toml`. |
| `--port PORT` | Set `PORT` for the supervised web or application server. |
| `--no-overlay` | Disable the loopback browser error overlay HTTP endpoint. |
| `--overlay-port PORT` | Bind the browser error overlay on a specific `127.0.0.1` port (`0` picks an ephemeral port). If the port cannot be bound, `dreamvm dev` says so and runs without the overlay. |
| `--force-build` | Force source compilation for `RustlerPrecompiled` dependencies in the current session; their crates are built at startup, their first `:erlang.load_nif/2` loads that build, and a failed build fails `--once`. |
| `--once` | Run the build steps `dreamvm dev` performs before startup, then exit without starting the application: leaf Rust crates and companion modules, `gleam build` or `rebar3 compile`, and for a Rust-outer project its BEAM subprojects and binary. A BEAM-outer Mix project compiles its own sources when the VM starts, so `--once` does not compile them. |

At startup `dreamvm dev` builds and loads the project's own Rust crates. A
Rust crate that is first built when its module calls `:erlang.load_nif/2`,
such as a dependency's crate without `--force-build`, compiles during that call,
which holds the scheduler running it until the build finishes.

Trailing arguments after `--` are passed to the outer runner (for example,
`dreamvm dev -- phx.server`). See
[Interactive development and hot reload](../../guides/dev-workflow-and-hot-reload.md)
and the [dev reload contract](../rust-sdk/dev-reload.md) for layout-hash state
survival, `config/*.exs` live diffing, and `dreamvm:code_info/0,1`.

## Run a project or a single BEAM function (`dreamvm run`)

A BEAM function is identified by its module, function name, and number of
arguments (arity), often abbreviated to MFA. You can run a project entry
or name a single function yourself.

1. **Project mode (`dreamvm run [-- APP_ARGS...]`):** When invoked with no
   positional module/MFA arguments inside a directory tree containing
   `dreamvm.toml`, `dreamvm run` prebuilds and preloads any `[rust]` leaf
   crates, compiles stale BEAM and Rust artifacts, and launches the project
   entry point (see the entry rules below). Pass `--release` to build and run
   under the `prod` profile, and place application arguments after `--` (for
   example, `dreamvm run -- --port 4000`).
2. **Single-MFA mode (`dreamvm run [MODULE.beam] module:function/arity [TERMS...]`):**
   Loads a `.beam` file directly (classic form) or resolves a module already on
   the code path (shorthand form), calls one exported function, and prints its
   return value using Erlang term syntax.

   Arity is 0 to 255. Each `TERM` is an integer of any size, an atom (a bare
   atom starts with a lowercase letter, so `_ignored` and `Name` are rejected;
   quoted atoms accept the escapes `\'` and `\\`), or a list or tuple of terms;
   empty elements such as `[1,]` are rejected. A first argument with
   directories (`ebin/foo.beam`) must be an existing file; a bare `foo` or
   `foo.beam` is looked up on the code path.

**Entry rules.** `[project] entry` is either a call, `"module:function/0"` or
`"module:function/1"` (an arity-1 function receives the arguments after `--`
as a list of strings), or a Mix task such as `"mix phx.server"`.

| Where `run` starts | What it runs |
| --- | --- |
| Project directory (`dreamvm run`) | A Rust binary project runs its Cargo binary. A BEAM project starts `start_apps` and then calls the entry, or runs the Mix task entry. Without an entry, a Mix project runs `mix phx.server` for Phoenix, `mix run --no-halt` for an application with a `mod:` callback, and `mix run` otherwise; a Gleam project runs `gleam run`; any other project starts `start_apps` and keeps running. A Rust library, or a project with nothing to start, exits `2`. |
| Assembled executable (`./build/<name> run`) | Starts the `start_apps` embedded at build time, then calls the embedded entry (without an entry, the node keeps running after the applications start). Only a call entry is embedded; `dreamvm build` drops a Mix task entry because the executable has no project sources, so such a project needs `start_apps` (or a call entry) to run. With neither, `run` exits `2`. |

With an OTP runtime, single-MFA mode boots OTP as `erl -noshell` does and calls
the function in `init`'s boot process after the boot script with the registered
`user` process as its group leader.

```console
$ dreamvm run
$ dreamvm run factorial.beam factorial:fact/1 20
2432902008176640000
$ dreamvm run --pa _build/prod/lib/my_app/ebin my_app:main/0
$ dreamvm run example.beam example:handle/1 '{ok,[1,2,3]}'
```

| Option | Purpose |
| --- | --- |
| `--manifest FILE` | Explicit `dreamvm.toml` base manifest (alias `--manifest-path`). |
| `--config FILE` | External operator runtime override layered over `dreamvm.toml` (overrides `DREAMVM_CONFIG`). |
| `--profile NAME` | Active profile (`dev` by default; overrides `DREAMVM_PROFILE`). A Mix project compiles and runs under `MIX_ENV` when it is set, else the profile's environment: `prod` and `test` map to themselves and other profiles to `dev`. `MIX_BUILD_PATH` is honored, and `VmConfig::from_project()` reads the same build directory. |
| `--release` | Run in release mode (selects `prod` profile unless `--profile` is set). |
| `--log-level LEVEL` | Override the primary log level (`emergency`..`debug`, `all`, or `none`). |
| `--slice-reductions N\|cooperative` | Scheduler preemption slice reduction budget. |
| `--pa DIR`, `--pz DIR` | Prepend (`--pa`) or append (`--pz`) an `ebin` directory in MFA mode. Repeatable; `--pa` keeps argument order. |

`ERL_LIBS` and `[project] code_paths` in [`dreamvm.toml`](../configuration.md)
also supply code paths. A directory containing modules named like OTP's belongs
on `--pz` so it cannot shadow OTP boot modules.

If the called function calls `erlang:halt/0` or `erlang:halt/1`, `run` exits
with the requested status instead of printing a return value, preserving prior
output. If the function raises an exception, `run` prints its class, Erlang
reason, and stacktrace to stderr and exits with status `1`. An ordinary
`exit(17)` is an exception, not a request to exit the host with status `17`.

`run` in MFA mode is intended for a bounded call. Use `daemon` when the
application needs a persistent node or OTP application lifecycle.

## Run project tests and simulations (`dreamvm test`)

```console
$ dreamvm test
$ dreamvm test --rust
$ dreamvm test --beam
$ dreamvm test --sim
$ dreamvm test --sim --seeds 100 --nodes 3 --chaos net,vfs \
    --pa _build/test/lib/my_app/ebin --module my_sim --function run_suite
$ dreamvm test --sim --pa _build/test/lib/my_app/ebin --scenario counterexample.sim.cbor
```

| Option | Purpose |
| --- | --- |
| `--manifest FILE`, `--config FILE`, `--profile NAME` | Explicit `dreamvm.toml` base manifest, operator runtime override, and active profile (`test` by default; overrides `DREAMVM_PROFILE`). |
| `--locked` | Ignore `dreamvm.local.toml`. |
| `--rust`, `--beam` | Run only Rust (`cargo test`) or only BEAM (`mix test`, `gleam test`, `rebar3 eunit`/`ct`) tests. |
| `--sim` | Run the single-OS-thread deterministic multi-node simulator. |
| `--seeds N`, `--seed VALUE` | Number of deterministic seeds to explore and explicit starting 64-bit seed (decimal or `0x...` hex). |
| `--nodes N`, `--schedulers N` | Isolated simulated nodes (`1..=16`) and virtual schedulers per node. |
| `--max-turns N`, `--chaos LIST` | Turn budget per seed and comma-separated fault domains (`net`, `vfs`, or `net,vfs`; anything else is rejected). |
| `--out-reproducer FILE` | Write a failing seed's `.sim.cbor` counterexample to `FILE`. |
| `--replay FILE`, `--scenario FILE` | Replay a `.sim.cbor` counterexample; JSON `outcome` is `reproduced`, `different_failure`, `nondeterministic`, or `resolved` (see the simulation guide). |
| `--pa PATH`, `--module MOD`, `--function FUN` | Load extra `.beam` paths (each must exist) and run one standalone `MOD:FUN/0` scenario instead of `[[test.sim]]`; a run fails when it raises or returns a tuple headed by `error`. A path that does not exist, a module that cannot load, or an entrypoint the code does not export is a setup error (exit 1), not a counterexample. A configured `[project].code_paths` entry that is not a directory is also a setup error. |
| `--json` | Emit structured JSON summary on stdout. |

Without `--sim`, `dreamvm test` discovers `dreamvm.toml` (under the `test`
profile), prebuilds and preloads any `[rust]` leaf crates, runs BEAM tests,
and runs `cargo test` with resolved `DREAMVM_MANIFEST`, `DREAMVM_PROFILE`, and
runtime paths exported. Pass positional `FILTER` tokens or forward extra runner
arguments after `--`.

With `--sim`, passing `--module` or `--replay`/`--scenario` runs that single
standalone target directly (even outside a project). Otherwise, inside a
`dreamvm.toml` project, `dreamvm test --sim` compiles BEAM sources,
auto-prepends compiled `ebin` directories, and executes all `[[test.sim]]`
scenarios declared in `dreamvm.toml` (CLI flags override scenario defaults).
Simulation runs BEAM code and warns when the project configures `[rust]`
crates, which are skipped in this mode.
When multiple `[[test.sim]]` scenarios run in one invocation, each derives a
distinct reproducer filename (`<module>_<function>.sim.cbor`, or
`<stem>_<module>_<function>.sim.cbor` when `--out-reproducer` is set) so
scenarios do not overwrite each other. When invoked with no `[[test.sim]]`,
`--module`, or `--replay`, it runs the built-in cluster-quiescence scenario.

`dreamvm test` exits `0` when every suite passes, `1` when a suite fails or the
project cannot be prepared (whatever status the underlying runner used), and
`2` for an invalid invocation or project configuration.

## Validate config, lint native Rust, and verify BEAM specs (`dreamvm check`)

`dreamvm check` runs up to three phases: configuration, native Rust lints,
and BEAM spec and behaviour verification. What it builds depends on whether you
name files:

- **Project mode (`dreamvm check`, optionally with `--only-config`, `--lint`, or
  `--specs` to select phases):** Discovers `dreamvm.toml` and checks the
  project. The lint phase scans the project's Rust sources and then runs
  `cargo check` when `[rust]` is present; the specs phase first compiles the
  BEAM project (for example `mix compile` or `rebar3 compile`) and then
  verifies its `.beam` files. Pass `--no-compile` to skip both builds and check
  only what is already on disk.
- **Path mode (`dreamvm check --lint PATH...` or `dreamvm check --specs
  PATH...`):** Checks only the named `.rs` files (lint), `.beam` files
  (specs), or directories, and rejects a path that no selected phase reads.
  It needs no manifest and never builds anything. Outside a project, `--lint`
  or `--specs` without a path checks the current directory the same way.

The specs phase checks each module once. Identical copies of a `.beam` file
are checked once; two different files holding the same module, for example
one project compiled under two build profiles, are an error that names both
paths, so check one of them.

A spec may name types from modules outside the checked set, such as
`String.t()` or `Inspect.Opts.t()`. Those resolve against the installed OTP and
Elixir libraries located through the `[toolchain]` roots in `dreamvm.toml`,
`DREAMVM_OTP_ROOT` and `DREAMVM_ELIXIR_ROOT`, or the `erl` and `elixir` on
`PATH`.

```console
$ dreamvm check
$ dreamvm check --only-config
$ dreamvm check --lint native/my_app/src
$ dreamvm check --lint --deny-lints native/my_app/src
$ dreamvm check --explain-lint DVM-L001
$ dreamvm check --list-lints
$ dreamvm check --specs --stamp --json path/to/ebin
```

| Option | Purpose |
| --- | --- |
| `--manifest FILE` | Path to `dreamvm.toml` base manifest. |
| `--config FILE` | External operator runtime override layered over `dreamvm.toml`. |
| `--profile NAME`, `--locked` | Select active profile or ignore `dreamvm.local.toml` (matching CI). |
| `--only-config` | Run only `dreamvm.toml` config and environment validation. |
| `--lint` | Run only the native Rust lint phase (plus `cargo check` in project mode unless `--no-compile`). |
| `--specs` | Run only BEAM `-spec`/`@spec` and `-behaviour`/`@behaviour` verification (compiling the BEAM project first in project mode unless `--no-compile`). |
| `--deny-lints`, `--advisory` | Fail on lint findings (`--deny-lints`) or include allow-by-default advisory checks (`--advisory`). |
| `--explain-lint ID` (alias `--explain`) | Print the explanation page for a lint ID or slug and exit (`0` if known, `2` if unknown). |
| `--list-lints` | Print the complete native lint catalog and exit. |
| `--stamp` | Stamp verified clean `.beam` files on disk with `-dreamvm_spec_verified(true)`. Each file is replaced whole, so a failed write leaves it unchanged; a symlink's target is stamped. Stamping stops at the first file it cannot write, and files stamped before it keep their stamp. |
| `--no-compile` | In project mode, skip the BEAM compile and `cargo check` and check existing artifacts only. |
| `--json` | Emit machine-readable JSON diagnostics. |

A lint run ends with a coverage line on stderr, such as `no findings in 12
files` or `12 files scanned, 0 skipped`. Inputs it cannot cover are listed as
skipped, and the summary then reads `N scanned, M skipped; coverage is
incomplete`, or `no Rust source was scanned; M skipped` when nothing could be
scanned at all.

| Exit | Meaning |
| ---- | ------- |
| `0` | The scan finished. Without `--deny-lints`, findings and skipped inputs do not fail it as long as at least one Rust file was scanned. An empty but readable tree is not an incomplete scan. |
| `1` | `--deny-lints` and at least one finding, or, in project mode, `cargo check` failed. Either takes precedence over `3` from the same lint run. |
| `2` | Usage error. A named path is rejected before scanning when it does not exist, its metadata cannot be read, or it is not a directory or a file the selected checks read. |
| `3` | The scan did not cover its input: skipped inputs left no Rust file scanned (even without `--deny-lints`), or, under `--deny-lints`, any input was skipped. |

An input that passes the path check can still be skipped. A readable directory
holding an unreadable `.rs` file is scanned without that file, which is listed
as skipped and so ends with `3` only under the conditions above. In a project
run, a failed `cargo check` ends the lint phase with `1` even when the scan
alone would have ended with `3`. When `dreamvm check` runs both the lint and
specs phases, the higher of their two exit codes wins.

Look up individual findings in the [native Rust lint catalog](../native-lints.md).

## Assemble an executable (`dreamvm build`)

`dreamvm build` reads `dreamvm.toml` (under the `prod` profile, ignoring
`dreamvm.local.toml`) and writes a standalone executable to
`build/<project.name>` beside the manifest by default (`build/dreamvm` when
`[project] name` is unset), adding the target's executable suffix (`.exe` on
Windows, `.wasm` on `wasm32`). `--output FILE` takes precedence over
`[build] output`, which is resolved relative to the manifest directory and
takes precedence over the default:

- **Rust-outer binary projects** (pure-Rust actors or a root Rust binary
  embedding BEAM): compiles the Cargo `--release` binary (honoring
  `[rust] manifest`, `[rust] bin`, and `--target`) and stages it to the
  configured output path.
- **BEAM-outer projects** (`mix`, `rebar3`, `gleam`): compiles the BEAM
  producer and any linked Rust crates, packs the runtime bundle, embeds
  `project.entry` and `start_apps`, and assembles a standalone runner
  executable at the configured output path.

```console
$ dreamvm build
$ dreamvm build --locked --profile prod
$ ./build/my_app daemon --start my_app
```

| Option | Purpose |
| --- | --- |
| `--manifest FILE` | Path to `dreamvm.toml` base manifest (defaults to upward discovery). |
| `--config FILE` | External operator runtime override layered over `dreamvm.toml` (overrides `DREAMVM_CONFIG`). |
| `--output FILE` | Destination path (overrides `[build] output`; otherwise `build/<project.name>` beside the manifest). |
| `--profile NAME` | Active `[profiles.<NAME>]` overlay (`prod` by default). |
| `--target TRIPLE` | Rust target triple for cross-compilation. Overrides `DREAMVM_TARGET` and `[build] target`; the host triple is the default. |
| `--codegen MODE` | `jit` (default), `aot`, `aot-only` (omits Cranelift and `memmap2`), or `aot-closed` (direct cross-module calls, disables hot reload). A standalone AOT build fails with an error when the embedded frozen atom table does not decode, rather than silently rebuilding it. |
| `--shake MODE` | `none`, `modules`, or `deep` reachability tree-shaking (paired with `[build] keep_modules`). |
| `--snapshot`, `--no-snapshot` | Require a boot snapshot or skip capture. By default capture is attempted for a BEAM build and a capture failure falls back to bundled modules. Rebuild after upgrading DREAM: a snapshot module generated by another version, such as one kept with `--eject`, is rejected at startup. |
| `--strip`, `--no-strip` | Strip symbols in the generated release binary (`--strip`) or keep them (`--no-strip`). |
| `--verify-specs` | Run static cross-module spec and behaviour verification before packing. |
| `--locked` | Enforce committed `Cargo.lock` and BEAM lockfiles (`mix.lock`, `rebar.lock`, `manifest.toml`). |
| `--package-cache DIR` | Redirect Hex, rebar3, and Gleam package caches. |
| `--scratch-dir DIR` | Override `DREAMVM_BUILD_SCRATCH_DIR` for temporary assembly artifacts (conflicts with `--eject`). |
| `--eject DIR` | Keep the generated Rust binary crate for inspection or offline Cargo builds (preserves an existing `<DIR>/Cargo.lock` unless `--force` is passed). |
| `--force` | Overwrite an existing `<DIR>/Cargo.lock` when regenerating with `--eject`. |

`Cargo.toml` and `Cargo.lock` own the Rust dependency graph, while `[rust]` in
`dreamvm.toml` controls Cargo invocation. When the generated runtime crate
fails to build, the error names the `[rust] build_tool` driver that ran, such
as `` `cross build --target aarch64-unknown-linux-gnu` failed with exit status: 101 ``.
Omitted rebar3 and Gleam tools use
DREAM's pinned content-addressed build cache (`DREAMVM_BUILD_TOOL_CACHE`).
Release builds enable ThinLTO (`lto = "thin"`) by default. When
`[rust] companion_modules` is set, `dreamvm build` synthesizes matching
companion `.beam` discovery stubs for linked `#[bif]` exports.
The scan reads the `.rs` files of the linked crates as text: it skips items
under `#[cfg(test)]` but evaluates no other `cfg` and does not follow `mod`
declarations, so a `#[bif]` behind another disabled `cfg` still gets a stub
export. Write each `#[bif(module = ...)]` as a string literal, or rely on the
crate's `bif_module!("name")` default, which is read from `src/lib.rs` (or
`src/main.rs` when there is no library); a module given as a constant path
stops the build with an error naming the file. Stubs list exports found in
source and are not stamped as spec verified.

A Rust library that ships precompiled Erlang or Elixir modules can declare
them in its `Cargo.toml`.

```toml
[package.metadata.dreamvm]
beam_fixtures = ["fixtures/my_adapter.beam"]
```

Include those files when you publish the crate. Use paths relative to the
crate's manifest directory, with forward slashes and without `..` components.
Symlink targets must stay inside the crate. Name each file after its BEAM
module, followed by `.beam`. Packages can share a fixture filename when
the files have identical contents.

Set `[rust] manifest` in `dreamvm.toml` to your library's `Cargo.toml` to
build it with `dreamvm dev`, `dreamvm mix`, and `dreamvm run` even when
its SDK dependencies come through an ecosystem crate such as
`dreamvm-liveview`.

DREAM stages fixtures from the native crate and its resolved Rust
dependencies in `.dreamvm/companions/ebin` for BEAM compilation. Assembled
executables carry the modules in the `dreamvm_companions` application.

Follow the [assembly walkthrough](../../guides/assembly.md) to try a copied
executable, or look up a manifest field in the
[configuration reference](../configuration.md).
