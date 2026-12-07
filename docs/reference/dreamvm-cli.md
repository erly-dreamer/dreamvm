# `dreamvm` command reference

The `dreamvm` command runs projects and BEAM code, starts long-lived nodes,
assembles self-contained executables, inspects runtime artifacts, and provides
familiar Erlang and Elixir tools from the same executable.

Run `dreamvm --help` to see every command, or `dreamvm <command> --help` for
the complete options accepted by one command.

## Quick start: choose a command

In an existing Mix, Gleam, rebar3, or Cargo repository that does not yet have a
[`dreamvm.toml`](configuration.md) manifest, run `dreamvm init` once:

```console
$ dreamvm init         # generate dreamvm.toml (one-time setup)
```

Once a project has `dreamvm.toml`, the everyday workflow takes zero flags:

```console
$ dreamvm dev          # live hot-reload loop for BEAM, Gleam, config, and Rust
$ dreamvm run          # build stale artifacts and start the project entry point
$ dreamvm test         # run BEAM and Rust tests (add --sim for deterministic simulation)
$ dreamvm check        # validate config, lint native Rust, and verify BEAM specs
$ dreamvm build        # assemble build/<name>
```

| Group | Command | Purpose |
| --- | --- | --- |
| **Project workflow** | `dreamvm new` | Create a native Rust, Erlang, Elixir, or Gleam project |
| | `dreamvm init` | Initialize `dreamvm.toml` in an existing project |
| | `dreamvm run` | Run the current project, or call one exported BEAM function |
| | `dreamvm dev` | Run the interactive polyglot hot-reload loop |
| | `dreamvm test` | Run project tests (`--rust`, `--beam`, or `--sim` simulation) |
| | `dreamvm check` | Validate `dreamvm.toml`, lint native Rust (`--lint`), and verify BEAM specs (`--specs`) |
| | `dreamvm build` | Assemble a self-contained executable (`build/<name>`) |
| **Operations and runtime** | `dreamvm daemon` | Start a long-lived node |
| | `dreamvm config` | Validate `dreamvm.toml` (`check`) or inspect resolved settings and where each came from (`effective`) |
| | `dreamvm cluster` | Probe or issue RPC calls against a distributed node |
| | `dreamvm top` | Inspect live processes, schedulers, memory, and grains |
| | `dreamvm doctor` | Check runtime health, prerequisites, and `--compat` report |
| | `dreamvm link` | Install compatibility names (`erl`, `iex`, `mix`, `run_erl`, and siblings) |
| **Debugging and inspection** | `dreamvm inspect` | Inspect `.beam` files (`chunks`, `atoms`, `ir`), `crashdump`, and `rustler-compatibility` |
| | `dreamvm debug` | Debug over `dap`, `replay` `.sim.cbor`, `export` incidents, and `bisect` commits |
| | `dreamvm mcp` | Serve the Model Context Protocol (MCP) server for crashdump, live-node, and replay triage |
| **BEAM toolchain shims** | `dreamvm erl`, `erlc`, `escript`, `ct_run`, `dialyzer`, `typer` | Erlang toolchain commands |
| | `dreamvm elixir`, `elixirc`, `iex`, `mix` | Elixir toolchain commands |

## Initialize and inspect configuration (`dreamvm init`, `dreamvm config`)

`dreamvm init` inspects an existing Mix, Phoenix, Gleam, rebar3, or Cargo
directory, writes a starter `dreamvm.toml`, and adds `/dreamvm.local.toml`,
`/.dreamvm/`, and `/build/` to `.gitignore`. When the directory holds a Cargo
project (`native/Cargo.toml` or a root `Cargo.toml`) and this `dreamvm` carries
its bundled DREAM source (the default build), it also extracts that source to
`.dreamvm/source`, adds `.cargo/config.toml` `[patch.crates-io]` entries for the
SDK crates the workspace's members depend on by version (read through
`cargo metadata`, so `cargo` must be on `PATH`), and seeds a missing
`Cargo.lock`, so `rust-analyzer` and `cargo check` work immediately. Existing
patch entries and config comments are left as written, and a legacy
`.cargo/config` beside the generated file draws a warning because Cargo reads
it first. Cargo setup runs first
and `dreamvm.toml` is written last, so a failed run can simply be repeated.
`dreamvm init` is never interactive, and it refuses to overwrite an existing
`dreamvm.toml` unless `--force` is passed.

```console
$ dreamvm init
$ dreamvm config check
$ dreamvm config effective --profile prod --json
```

`dreamvm config check` validates `dreamvm.toml` and recognized environment
variables without starting the VM. `dreamvm config effective` prints every
resolved setting alongside its winning provenance source (`cli`, `env:...`,
`runtime-file`, `local:dreamvm.local.toml`, `target:...`, `profile:...`,
`base:dreamvm.toml`, or `default`). Pass `--locked` to omit
`dreamvm.local.toml`, matching `dreamvm build` and CI evaluation. Both commands
resolve the base project manifest via `--manifest FILE` (alias
`--manifest-path FILE`, or upward `dreamvm.toml` discovery) and layer
`--config FILE` or `DREAMVM_CONFIG` on top at Rung 3. See the
[unified configuration reference](configuration.md) for every field and
precedence rule.

## Create a project (`dreamvm new`)

`dreamvm new --native` creates a pure-Rust library using DREAM's actor and
supervision model. The starter includes a typed request and reply, a native
service, and a `dreamvm-test` integration test.

```console
$ dreamvm new --native sample-service
$ cd sample-service
$ dreamvm test
```

After creating the project, `dreamvm new` prints the next commands to run:
`dreamvm test` for a native project, or `dreamvm build` followed by
`./build/<name> run` for a mixed project.

The destination must not already exist. Its directory name becomes the Cargo
package name; use `--name NAME` when they should differ.

Because DREAM's crates are not published yet, the generated `.dreamvm/source`
directory contains the exact SDK sources bundled with the `dreamvm` executable,
and `Cargo.toml` uses only paths inside the generated project. Keep that
directory with the project and treat it as generated code.

Use `--erlang`, `--elixir`, or `--gleam` when the application keeps BEAM code
beside its Rust service:

```console
$ dreamvm new --elixir sample-service
$ cd sample-service
$ dreamvm build
$ ./build/sample_service elixir -e 'IO.inspect(SampleService.run())'
{:count, 42}
```

The Erlang starter is a rebar3 project, the Elixir starter is a Mix project,
and the Gleam starter is a Gleam project. Each includes a typed Rust service,
`.cargo/config.toml` SDK patches so `cargo check` and `cargo test` work
directly inside `native/service`, `.gitignore` entries for
`/dreamvm.local.toml`, `/.dreamvm/`, and `/build/`, and a unified
`dreamvm.toml` manifest. A mixed starter's `[project] name` replaces hyphens
with underscores, so `sample-service` builds `build/sample_service`. The
assembled executable contains the application, native service, and runtime
bundle.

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
[Interactive development and hot reload](../guides/dev-workflow-and-hot-reload.md)
and the [dev reload contract](rust-sdk/dev-reload.md) for layout-hash state
survival, `config/*.exs` live diffing, and `dreamvm:code_info/0,1`.

## Run a project or a single BEAM function (`dreamvm run`)

`dreamvm run` supports two modes:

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

`ERL_LIBS` and `[project] code_paths` in [`dreamvm.toml`](configuration.md)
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
| `--manifest FILE`, `--config FILE`, `--profile NAME` | Explicit `dreamvm.toml` base manifest, Rung 3 runtime override, and active profile (`test` by default; overrides `DREAMVM_PROFILE`). |
| `--locked` | Ignore `dreamvm.local.toml`. |
| `--rust`, `--beam` | Run only Rust (`cargo test`) or only BEAM (`mix test`, `gleam test`, `rebar3 eunit`/`ct`) tests. |
| `--sim` | Run the single-OS-thread deterministic multi-node simulation engine (`SimDriver`). |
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

See [Native Rust lints](native-lints.md) for the full lint catalog and
guidance on handling findings.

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
| `--snapshot`, `--no-snapshot` | Enable or disable embedding a pre-warmed `64 B`-aligned `.rodata` boot snapshot (overrides `[build] snapshot`). Rebuild after upgrading DREAM: a snapshot module generated by another version, such as one kept with `--eject`, is rejected at startup. |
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

See [Application assembly](../guides/assembly.md) and the
[unified configuration reference](configuration.md) for the full manifest
schema and runtime profiles.

## Start a long-lived node (`dreamvm daemon`)

`dreamvm daemon` starts the VM, loads its runtime and configuration, starts the
requested OTP applications, and serves until it receives a shutdown signal.

```console
$ dreamvm daemon --name api@127.0.0.1 --cookie local-dev --start my_app
```

Common options:

| Option | Purpose |
| --- | --- |
| `--manifest FILE` | Explicit `dreamvm.toml` base manifest (alias `--manifest-path`). If omitted, `./dreamvm.toml` in the current directory is used when present (no upward walk). |
| `--config FILE` | External operator runtime override layered over `dreamvm.toml` (overrides `DREAMVM_CONFIG`). |
| `--name NODE` | Start a distributed node named `name@host` (long names, like `erl -name`). |
| `--sname NODE` | Start a distributed node with a short name (like `erl -sname`). Cannot be combined with `--name`. |
| `--cookie COOKIE` | Set the distribution cookie, including an explicitly empty value (`""`). |
| `--beam-env inherit\|empty` | Choose whether BEAM code inherits host variables. Empty mode supplies a private tool `PATH`; either mode supplies a private `HOME` when none is set. |
| `--beam-env-set NAME=VALUE` | Set one variable in the BEAM environment. An explicit `PATH` follows DREAM's private tool directory. Repeatable. |
| `--release-root DIR` | Launch from an OTP release tree, including its boot script, code, config, cookie, node defaults, and release environment. |
| `--vm-args FILE` | Read an OTP `vm.args` file. |
| `--sys-config FILE` | Read an OTP `sys.config` file over the release's own and any `-config`. Repeat for last-file-wins overrides. |
| `--boot FILE` | Run an OTP boot script. |
| `--boot-var VAR VALUE` | Bind a variable used by a boot script. |
| `--start APP` | Start an OTP application. Repeatable. |
| `--epmd-mode auto\|embedded\|external` | Choose how EPMD is provided (`auto` embeds if free or connects externally, `embedded` always embeds, `external` requires an external EPMD). |
| `--healthz-addr IP:PORT` | Serve `/healthz` and `/readyz` HTTP probes. |
| `--slice-reductions VALUE` | Set scheduler preemption slice reductions (`>= 1`) or `cooperative` (accepted on `daemon`, `erl`, and `run`; language tools inherit `[vm] slice_reductions` or `DREAMVM_SLICE_REDUCTIONS`). |
| `--shutdown-time MS` | Bound the daemon's shutdown drain. A positive `MS` forwards `-shutdown_time MS` to OTP `init`, which forces the remaining processes to stop when it fires; `0` means no deadline (unbounded drain). Also set the service manager's stop timeout (`TimeoutStopSec=` / `terminationGracePeriodSeconds`) as the hard wall-clock kill boundary. |
| `--check` | Parse and validate `dreamvm.toml`, `vm.args`, `sys.config`, environment overrides, and node/cookie settings without booting the BEAM runtime, loading `.app` files for `start_apps`, or binding sockets. |

A named noninteractive daemon without `--boot` opens distribution before
starting applications so startup can synchronize with peers. A boot script that
starts `kernel` publishes distribution through the supervised `net_kernel`
child's startup request.

A node name and its name domain must agree. Short names cannot carry a dotted
host, so `-sname n@127.0.0.1` is refused at startup with
`Can't set short node name!` and exit status `1`, matching Erlang. Use `-name`
for a dotted host; a host without a dot is valid under either domain. A name
supplied without choosing a domain (`[node] name` in `dreamvm.toml` or
`DREAMVM_NODE`) takes its domain from the name itself (a dotted host selects
long names). `dreamvm daemon --name` always selects long names and
`dreamvm daemon --sname` always selects short names.

Arguments after `--` use standard Erlang runtime spelling. Before `--`,
`dreamvm daemon` accepts only its own options, so a misspelled option or an
Erlang flag such as `-name` placed there is a usage error (exit `2`):

```console
$ dreamvm daemon -- -name api@127.0.0.1 -setcookie local-dev \
    -config releases/0.1.0/sys
```

- **`+A N`:** Sets the async I/O worker count (`1..=1024`). Without `+A`,
  `ERL_THREAD_POOL_SIZE` (including via `-env`) supplies the count, clamped to
  that range; an out-of-range explicit `+A` fails startup.
  `erlang:system_info(thread_pool_size)` reports the active count (a
  synchronously driven embedded VM without an async runtime raises
  `error:notsup`).
- **`-pa` and `-pz`:** Inline `-pa` adds each directory to the front of the
  code path in turn (`-pa a b -pa c` yields `c`, `b`, `a`), preceding
  `--vm-args` `-pa` entries. `-pz` appends in source order. (`dreamvm run --pa`
  preserves argument order.)
- **Signals:** After readiness, `SIGTERM` and `SIGINT` begin graceful shutdown
  across all scheduler homes. Before readiness, `SIGTERM` cancels boot
  immediately. A second signal forces immediate exit. See the
  [deployment reference](operations/deployment.md) for the complete process
  contract.

## Use Erlang and Elixir tools

On cold cache misses, Erlang and Elixir startup prepares core boot modules in
parallel, and standard non-distributed runs persist a private (`0700`)
prevalidated boot snapshot under `$XDG_CACHE_HOME/dreamvm/boot-cache/u<uid>/`
(or `$HOME/.cache/dreamvm/boot-cache/u<uid>/`, pruned toward 8 `.snap` files
with best-effort eviction; override directory with `DREAMVM_BOOT_CACHE_DIR`).
A run uses the snapshot only
when its first `-boot` is the stock `start_clean` or `no_dot_erlang` script, as
OTP's `init` picks the first `-boot`. A bare name does not count when a file
named `<name>.boot` exists in the working directory, because OTP reads that file
first. A snapshot file larger than 256 MiB or that is not a regular file is
ignored. Repeat single-expression
`dreamvm elixir -e` commands whose AST compiles cleanly without compile-time
side effects or warnings reuse a private content-addressed `.beam` cache under
`eval-cache/u<uid>/` (pruned toward 128 entries with best-effort eviction).
Set `DREAMVM_NO_BOOT_CACHE=1` or `DREAMVM_NO_EVAL_CACHE=1` to bypass either
cache.

The language-tool commands execute the modules bundled into the active DREAM
runtime rather than shelling out to an external Erlang or Elixir installation.

```console
$ dreamvm erl
1> lists:sum([1, 2, 3]).
6

$ dreamvm elixir -e 'IO.puts(Enum.sum([1, 2, 3]))'
6

$ dreamvm mix test
$ dreamvm iex -S mix
```

In a directory with a `mix.exs`, `dreamvm mix` (and `mix` after `dreamvm link`)
builds and loads the project's Rust crates before the task starts:

- **Which crates:** libraries that depend on `dreamvm`, `dreamvm-liveview`,
  `dreamvm-nif`, `dreamvm-core-bif`, or `rustler`, found through `Cargo.toml`,
  `native/Cargo.toml`, `native/*`, and `crates/*` in the project, its umbrella
  applications, and the dependencies active for `MIX_ENV` and `MIX_TARGET`.
  Symlinked directories, and a `Cargo.toml` that links to a file outside the
  package, are not followed; name such a crate in `[rust] manifest`.
- **SDK source:** a crate may take the SDK by version, or from DREAM's Git
  repository at the revision `dreamvm` was built from. An installed `dreamvm`
  without its Git checkout accepts only a version.
- **Failures:** a crate that fails to build stops the command with exit status
  `1`, and so does a project Mix cannot read. A fetched Git or Hex dependency
  that uses only Rustler is reported and skipped, so tasks that never load its
  NIF still run. A `path:` dependency counts as your own code.
- **Nested Mix:** a `mix` started by the task reuses the loaded crates while
  the project, environment, target, dependencies, and DREAM configuration are
  the same, and prepares its own otherwise.
- **Not prepared:** `--help`, `--version`, `elixir -S mix`, and `iex -S mix`.
  Use `dreamvm dev` for a shell with the crates loaded.

`dreamvm build` links only the crates `[rust]` selects, and warns about a
`dreamvm` crate in another Mix package that the executable will not contain.

Mix accepts `-h`/`--help` and `-v`/`--version`, plus `dreamvm mix help TASK`
(`--search`, `--names`, `--aliases`). `elixir -S mix` and `iex -S mix` use the
same bundled Mix entry point.

Exit status, standard output, and standard error follow the language tool when
they are part of its command-line contract. That includes a standard output
whose reader has gone away, as in `dreamvm erl -noshell -eval '...' | head -1`.
As in `erl`, the first write that fails with `epipe` stops the `user` I/O
server: the logger reports `Writer crashed (epipe)` on stderr, the pending
`io:format/1` raises `terminated`, and later writes to `user` raise `badarg`.
If the failure is not caught, an `-eval` halts the boot with status 1 and
prints `Runtime terminating during boot (...)`, even when standard error is
closed too. Logger lines emitted while that halt is in progress race the halt
in both runtimes and may not appear.

| Family | Subcommands |
| --- | --- |
| Erlang | `erl`, `erlc`, `escript`, `ct_run`, `dialyzer`, `typer` |
| Elixir | `elixir`, `elixirc`, `iex`, `mix` |

### Key `erl` / `iex` launcher options

| Flag or environment | Behavior on DREAM |
| --- | --- |
| `ERL_OTP29_FLAGS`, `ERL_AFLAGS`, CLI, `ERL_FLAGS`, `ERL_ZFLAGS` | Applied in standard OTP order; `-args_file` and `-extra` preserve source order. Unsupported options fail even when supplied via environment variables. |
| `-config FILE`, `-configfd FD [FD ...]` | Multiple sources merge in command-line order (last value wins). On Unix, `-configfd` reads each inherited descriptor to EOF and closes it. See [OTP application configuration](configuration.md#otp-application-configuration). |
| `init:get_argument/1`, `get_arguments/0`, `get_plain_arguments/0` | Queries route through the `init` process mailbox (surviving name unregistration via PID). Embedded VMs without OTP `init` read canonical `VmConfig` arguments directly. |
| `-epmd COMMAND`, `-start_epmd false` | On Unix, runs `COMMAND` for named nodes before boot; fails if no EPMD is listening rather than falling back to embedded EPMD. `-start_epmd false` suppresses it while keeping the argument visible to `init`. |
| `-no_epmd -proto_dist PROTOCOL` | Starts an unnamed VM without EPMD while retaining arguments in `init`. Later `net_kernel:start` reports `nodistribution`; statically named nodes fail with an alternative-carrier diagnostic. |
| On-demand `net_kernel:start/1,2` and `stop/0` | Unnamed nodes without `-no_epmd` can start distribution dynamically, stop it cleanly (`net_kernel:stop/0` resets `node()`, `is_alive()`, `nodes()`, and creation; returns `{error, not_found}` when stopped and `{error, not_allowed}` on CLI-named nodes), and restart later. |
| `-sname CHILD -master MASTER` | Relays boot `file_server_2` and `user` I/O through `MASTER` (requires `-name`/`-sname`, matching cookie, and default EPMD or `ERL_DIST_PORT`). |
| `-kernel sync_nodes_optional\|mandatory\|timeout` | Consumed by OTP's `kernel_config` process (last value wins; finite timeout fails on missing mandatory peers; budgets above `4294967295` ms trigger linked timer `timeout_value`). |
| `kernel.epmd_module` / `-epmd_module` | Must resolve to an atom; setting both is an error. On-demand native transport supports `erl_epmd`; custom registrars start under `net_sup` and refuse transport startup with `nodistribution` unless bypassed by `ERL_DIST_PORT`. |
| `-man PAGE` | On Unix, opens installed OTP manual pages from the `man/` tree beside DREAM's installation via host `man`. |
| `-make`, `-compile FILE...`, `-S MOD FUN [ARGS...]` | `-make` compiles from `Emakefile` (ignoring trailing args); `-compile` compiles explicit files; `-S` calls one terminal MFA passing remaining tokens as strings. |
| Interactive TTY and `-remsh` | Local `dreamvm erl` and `dreamvm iex` run OTP `user_drv`/`group` over native `prim_tty` (Ctrl-C BREAK menu, `SIGWINCH`, `SIGTSTP`/`SIGCONT`). `-noshell`, `-noinput`, `run`, and `escript` use the same stack without a terminal; an explicit `-user` option replaces the `user` server. Remote shells (`-remsh`/`--remsh`) work as client or target, including OTP 23+ dynamic hidden client names when `-name`/`-sname` is omitted. |
| `--pipe-to PIPE_DIR LOG_DIR` | On Unix, runs Elixir/IEx behind an OTP-compatible detached FIFO pipe and rotating `erlang.log.N` logs (default 5 generations, 100,000 bytes; tune with `RUN_ERL_LOG_GENERATIONS` and `RUN_ERL_LOG_MAXSIZE`). As with OTP's `run_erl`, a log rotates when the next write would pass the size, and that write lands whole in the new file. |

```console
$ dreamvm erl -make
$ dreamvm erl -compile src/example.erl
$ dreamvm erl --cookie local-dev -- -remsh api@127.0.0.1
$ dreamvm iex --name console@127.0.0.1 --cookie local-dev --remsh api@127.0.0.1
$ dreamvm iex --pipe-to ./run/pipe ./run/log
```

### Compatibility command names (`dreamvm link`)

`dreamvm link` installs all 14 compatibility basenames recognized by DREAM's
`argv[0]` multi-call dispatcher so scripts, releases, and build tools invoke
DREAM under standard OTP and Elixir command names:

- **Erlang tools (10):** `erl`, `erlc`, `escript`, `ct_run`, `dialyzer`,
  `typer`, `run_erl`, `to_erl`, `heart`, `erl_call`
- **Elixir tools (4):** `elixir`, `elixirc`, `iex`, `mix`

A build installs only the names it can run: `erl_call` needs the
`distribution` feature, and `run_erl` and `to_erl` need Unix. Unix uses relative symbolic links; other platforms create suffixed executables
(preferring hard links and falling back to copies).

```console
$ dreamvm link ./bin
$ PATH="$PWD/bin:$PATH" erl -version
$ dreamvm link --release-root /opt/my_app
$ dreamvm link --release-root /opt/my_app --revert
```

Use `--list` to preview entries. `--force` replaces stale entries only when
DREAM can verify it created them; unrelated files are never overwritten.

### Bare runtime flags

Any first argument beginning with `-` or `+` (apart from `-h`, `--help`, `-V`,
`--version`, and `--`) runs as `dreamvm erl ...`:

```console
$ dreamvm -noshell -eval 'io:format("~p~n", [node()]), halt().'
```

A VM that `dreamvm run` starts reports `dreamvm` as its `progname`, and
`peer`, `slave`, and Common Test start child nodes by running `progname`
directly with runtime flags; this form keeps those child nodes working. Because unrecognized leading
flags start a VM instead of printing usage, pass an explicit subcommand when
forwarding untrusted arguments.

`+C` time-warp flags (`+C no_time_warp`, `+C single_time_warp`,
`+C multi_time_warp`) are accepted for launcher flag compatibility, while DREAM
currently reports `no_time_warp` from `erlang:system_info(time_warp_mode)` (see
[OTP parity gaps](otp-parity-gaps.md)). Each VM owns its monotonic clock;
monotonic time starts at `erlang:system_info(start_time)`
(`-576460752000000000` ns) and supports absolute timers up to
`erlang:system_info(end_time)`.

## Inspect and diagnose

### Inspect BEAM files, crashdumps, and Rustler compatibility (`dreamvm inspect`)

```console
$ dreamvm inspect chunks example.beam
$ dreamvm inspect atoms example.beam
$ dreamvm inspect ir example.beam example:handle/1
$ ./build/my_app inspect rustler-compatibility
$ ./build/my_app inspect rustler-compatibility --json
$ dreamvm inspect crashdump erl_crash.dump | jq '.header.slogan'
$ dreamvm inspect crashdump query --tier summary erl_crash.dump.cbor
$ dreamvm inspect crashdump query --tier section --section incidents --max-items 20 erl_crash.dump.cbor
```

- **`chunks` / `atoms` / `ir`:** Summarizes `.beam` chunks (counts and MD5, read
  from the container without loading code), prints its atom
  table, or lowers one function into DREAM's instruction representation.
- **`rustler-compatibility`:** Read-only inventory run against an assembled
  application executable (`./build/my_app inspect rustler-compatibility`, or
  with `--json`) correlating `BuildInfo` (`NativeCrate`) `rustler_shim: true`
  records stamped by `dreamvm build` (when a native crate's `Cargo.toml`
  depends on `rustler`) with linked Rustler modules, NIF MFAs, schedules, fixed
  report-only costs, automatic resource callbacks, caveats, permanent declines,
  and coverage gaps. Running it on the stock `dreamvm` binary reports
  `build: null` and `crates: []`. See the
  [Rustler compatibility report reference](rustler-compatibility-report.md).
- **`crashdump` / `crashdump query`:** Decodes DREAM CBOR crashdumps or OTP
  `erl_crash.dump` text files to JSON (available in both `dreamvm` and
  assembled production binaries). `query` projects CBOR snapshots at three
  tiers. `summary` without `--section` previews at most five processes and
  incidents beside the full section counts. Otherwise each list section,
  including the atom table at the `full` tier, keeps at most `--max-items N`
  entries (default 10 for `summary`, 100 for `section`, all for `full`), and
  `truncations` gains a `section_<name>_max_items` entry for each list cut.
  `--section ets` is the same as `--section ets_tables`. Atom-table JSON values carry decoded atom
  identities without OTP display quotes or escapes. See
  [Operator observability](operations/observability.md).

### Check an installation (`dreamvm doctor`)

```console
$ dreamvm doctor
$ dreamvm doctor --json
$ dreamvm doctor --compat
$ dreamvm doctor --compat --json
```

`doctor` checks the embedded runtime, build provenance, EPMD, distribution
cookie, and host services. Build provenance compares the digest metadata
stamped at assembly time against the digests recorded on the embedded OTP and
Elixir archives, the stamped application names and versions against the
bundled applications, and the application-bundle digest's presence against
whether applications are bundled; archive bytes are not re-hashed. Add
`--mise-toml mise.toml` when checking a source-development checkout.

`doctor --compat` prints the embedded compatibility report: pinned OTP, ERTS,
Elixir, Gleam, `rebar3`, and Rust versions; the runtime capabilities compiled
into the executable (`jit`, `aot`, `distribution`, `rustler`, `c_openssl`,
`pcre2`, `runtime_profile`); module and linked native BIF counts; and
explicit architectural boundaries. Combine with `--json` for the schema
matching `dreamvm:compat_report/0`. It runs no health checks, so it rejects
`--epmd-address` and `--mise-toml`.

### Debug, export incidents, bisect commits, and serve MCP (`dreamvm debug`, `dreamvm mcp`)

```console
$ dreamvm debug dap --pa _build/dev/lib/my_app/ebin
$ dreamvm debug dap --listen 127.0.0.1:4711
$ dreamvm debug arm-shadow my_worker --head 16 --tail 64
$ dreamvm debug freeze my_worker --scope process --lease-ms 30000
$ dreamvm debug thaw 1
$ dreamvm debug rings erl_crash.dump.cbor --json
$ dreamvm debug replay counterexample.sim.cbor --pa _build/test/lib/my_app/ebin --step-cause
$ dreamvm debug lineage erl_crash.dump.cbor --json
$ dreamvm debug arm-context --match my_web:handle/2 --route "POST /checkout"
$ dreamvm debug export --dump erl_crash.dump.cbor --pa _build/prod/lib/my_app/ebin --out incident.sim.cbor
$ dreamvm debug bisect --scenario incident.sim.cbor --good v0.1.0 --bad HEAD
$ dreamvm mcp --stdio --dump erl_crash.dump.cbor --pa _build/prod/lib/my_app/ebin
```

All ten `dreamvm debug` subcommands:

| Subcommand | Purpose and key options |
| --- | --- |
| `debug dap` | Serve the Debug Adapter Protocol over `--stdio` or `--listen 127.0.0.1:PORT` (`--freeze-scope process\|tree\|node`, `--lease-ms`, `--dev-mode`, `--pa`), with copy-on-write `.beam` breakpoints, `ShadowRing` frames, stitched polyglot stacktraces, and reverse stepping (`stepBack`, `reverseContinue`). |
| `debug arm-shadow <TARGET>` | Validate bounds and print the `dreamvm_debug:shadow_stack/2` `beam_call` expression (or JSON descriptor with `--json`) to evaluate on a live node (`--head`, `--tail`, `--json`). |
| `debug freeze <TARGET>` | Validate scope/lease guardrails and print the `dreamvm_debug:freeze/3` `beam_call` expression (`--scope process\|tree\|node`, `--lease-ms` default `120000` / max `600000`, `--dev-mode` required for `node`, `--json`). Evaluating that call on the live node returns the `LeaseId` used to thaw. |
| `debug thaw <LEASE_ID>` | Print the `dreamvm_debug:thaw/1` `beam_call` expression (or JSON with `--json`) to release a live `LeaseId` returned by `dreamvm_debug:freeze/3` before its auto-thaw timer expires. |
| `debug rings <PATH>` | Query `FlightRing` and `ShadowRing` excerpts from a CBOR crashdump or snapshot (`--incident ID`, `--json`). |
| `debug replay <SCENARIO>` | Deterministic time-travel replay of `.sim.cbor` counterexamples (`--pa`, `--turn`, `--flight-seq`, `--step-back`, `--step-cause`, `--checkpoint-interval`, `--command`, `--interactive`, `--json`) plus counterfactual branches (`--branch-partition A:B`, `--branch-asymmetric`, `--branch-drop-timers`, `--branch-permute`). |
| `debug lineage <TARGET_OR_DUMP>` | Inspect the 16-slot `StateLineage` transition ring on a CBOR snapshot (`--incident ID`, `--json`) or print the live `dreamvm_debug:arm_lineage/2` and `lineage/1` calls for a process. |
| `debug arm-context --match <M:F/A>` | Print the `dreamvm_debug:arm_context/2` `beam_call` expression (or JSON with `--json`) for an ingress `CausalToken` rule (`--match` / `--target`, `--route LABEL`, `--ttl-ms` default `300000`, `--json`). |
| `debug export` | Reproduce a crash incident from a zero-arity entry point and write a `.sim.cbor` scenario (`--dump`, required `--pa`, `--out`). The entry point is inferred from the incident unless `--module` names it; `--function` (default `sim_entry`) needs `--module`. The scenario is minimized unless `--no-shrink` is given. A failed write leaves any previous file at `--out` unchanged, and `--json` prints ready-to-run `next_verbs` with the paths shell-quoted. |
| `debug bisect` | Binary-search git commits (`--scenario`, `--good`, `--bad`, optional `--command CMD` custom probe) inside a temporary git worktree (exporting `DREAMVM_BISECT_SCENARIO`, `DREAMVM_BISECT_COMMIT`, `DREAMVM_BISECT_SEED`, and `DREAMVM_BISECT_WORKTREE`). The probe's exit status is the verdict: `0` good, `125` skip (also used when the probe is killed by a signal), `126` scenario surface divergence (exits `2` naming the divergence commit), anything else bad. The range between `--good` and `--bad` must be linear: a range containing a merge commit is refused, so choose both endpoints on one branch. `--good` must pass and `--bad` must fail when tested. With `--json`, skipped commits before the first testable bad commit report `status: found_with_skips`, a null `first_bad_commit`, and `first_testable_bad_commit`. |

`debug replay` reports what the recording supports. `--flight-seq` seeks to the
first turn whose flight rings reach that sequence and fails when no replayed
turn does. `--step-cause` follows a sampled link from a receive to a send,
matched by a digest of the message's first bytes; a receive that several sends
could explain stays unlinked. A counterfactual branch reports
`failure_observed`: whether an uncaught root exception, an error-headed root
result or a recorded incident appears after the mutation, not whether it is the
failure seen before the branch. An out-of-range focus node is an error.

The `debug dap` session reports what it observed. A request needs a numeric
`seq` and a `command`, or it fails without running. `launch` arguments must be
an array of integers in the small-integer range, and any other entry fails the
request instead of being dropped. Each `launch` that names a call starts a fresh
simulated cluster and an empty rewind history. A `setBreakpoints` reply carries
one result per requested breakpoint, with an unverified entry for a missing or
out-of-range line. A `pause` request answers with a `stopped` event of reason
`pause`; a breakpoint hit reports reason `breakpoint` with the frozen process as
the thread. A `continue` or `next` that exhausts its step budget with work still
runnable emits a `stopped` event with reason `pause`; `terminated` means the
program ran to completion. A reverse step that lands on the launch state reports
reason `entry`. When a rewind cannot replay to its checkpoint, the request fails
with `replay_diverged` and the session is left as it was. Continuing releases
only the debugger's own freeze leases; a process the program suspended with
`erlang:suspend_process/1` stays suspended. The `variables` scope lists the
non-nil inline X registers (the first few) and selected causal fields, not
extended X registers or Y slots.

The `arm-shadow`, `freeze`, `thaw`, and `arm-context` subcommands are local
policy planners: they do not connect to or mutate a remote node over
distribution. Instead, they emit the validated `dreamvm_debug:*` `beam_call`
expression (and structured JSON with `--json`) for you to evaluate inside the
running node's remote shell or via RPC. Evaluating `dreamvm_debug:freeze/3` on
the live node returns the numeric `LeaseId` to pass to `dreamvm debug thaw`.

`dreamvm mcp` serves the Model Context Protocol (MCP) triage server for
crashdump, live-node, replay, and diagnostic tools (`read_only` by default
unless `--allow-mutating` is passed), advertising `capability`,
`runtime_cost`, and `payload_class` alongside `dreamvm://session/summary`.
`dreamvm_incident_annotate` requires a loaded dump and a known incident id and
reports an error otherwise. With `--allow-mutating` it saves the dump through a
temporary file and a rename; if saving fails it returns `persist_failed` and
leaves both the file and the session unchanged. `dreamvm_debug_freeze` rejects
a `scope` other than `process`, `tree`, or `node`, and `dreamvm_sim_check`
rejects integer arguments outside the small-integer range and reports
`turn_limit_reached` when a run stops at its turn bound. Requests that are not
valid JSON-RPC 2.0 envelopes receive error `-32600`, including a `params` that is
not an object. `dreamvm_debug_arm_shadow` only plans: it returns the call to
evaluate on a live node, and the session summary's `planned_shadow_count`
counts those plans, not armed actors.

A spec may name types from modules outside the checked set, such as
`String.t()` or `Inspect.Opts.t()`. Those resolve against the installed OTP and
Elixir libraries: the `[toolchain]` roots in `dreamvm.toml`,
`DREAMVM_OTP_ROOT` and `DREAMVM_ELIXIR_ROOT`, or the `erl` and `elixir` on
`PATH`.

### Inspect live processes and native memory (`dreamvm top`)

```console
$ dreamvm top --node api@127.0.0.1 --cookie local-dev --sort memory --limit 25
$ dreamvm top --grains --node api@127.0.0.1 --cookie local-dev
$ dreamvm top --native --sort mailbox --json --dump erl_crash.dump.cbor
```

`dreamvm top` renders scheduler run queues, combined VM and tracked native heap
memory totals, and process rows sorted by `executing`, `memory`, or `mailbox`.
The header's `reductions` total sums every scheduler. Per-process reductions
are not sampled, so each row reports `executing_us`, the microseconds the
process has spent executing on a scheduler, instead.
Pass `--native` for native Rust processes only, `--grains` on a live local or
`--node` VM for virtual-actor residency, forwarders, activations/passivations,
snapshot/ETF restore counts, durable reminders, and fencing kills, `--node`
(with `--cookie COOKIE`, or `--cookie-file FILE` to keep the cookie out of the
process list) for live distribution RPC, or `--dump FILE` for an offline CBOR
snapshot.

## Probe a cluster (`dreamvm cluster`)

`dreamvm cluster` creates a transient hidden node and connects to one or more
peers over Erlang distribution without requiring a local DREAM daemon.

| Command | Result |
| --- | --- |
| `cluster ping PEER` | Print `pong` or `pang`. |
| `cluster nodes PEER` | List nodes visible from the probe connection. |
| `cluster status PEER` | Report connected nodes, hidden nodes, and uptime. |
| `cluster app-status APP PEER` | Report whether an OTP application is running, loaded, or absent. |
| `cluster rpc NODE MODULE FUNCTION` | Make an `rpc:call` and print the returned term as `io_lib:format("~tw", [Term])` does, such as `{ok,42}`. Atoms outside Latin-1 print as themselves. |
| `cluster global-converge N1 N2` | Check global-name convergence between two nodes. |

Probes accept `--name`, `--cookie`, and `--epmd-address`. RPC arguments use
repeatable `--arg TERM` options (integers, quoted strings, and atoms). A string
arg carries its double quotes literally through the shell, as in
`--arg '"a string"'`; the inner characters are taken as-is (no escape
notation).
`MODULE` and `FUNCTION` names must fit OTP's 255-character atom limit.

Reserve a dedicated `--global-name` for `cluster global-converge`. On
convergence it prints `converged` (exit `0`); on disagreement it prints
`divergent` (exit `1`); if registration, RPC, transport, or cleanup fails it
writes diagnostics to stderr with nothing on stdout and exits `1`.

```console
$ dreamvm cluster ping api@127.0.0.1 --cookie local-dev
pong
$ dreamvm cluster rpc api@127.0.0.1 erlang system_info \
    --arg schedulers_online --cookie local-dev
```

## Exit status

Argument parsing and configuration errors exit with status `2`. Language-tool
commands preserve tool-specific exit codes (for example, `dreamvm erl` exits
`1` on an invalid emulator flag such as `+P 1000` or `+t 8191`). Main DREAM
subcommands use these conventions:

| Command | Status | Meaning |
| --- | --- | --- |
| `run` (MFA mode) | `0` | Function returned successfully. |
| `run` (MFA mode) | `1` | Function raised an exception or returned no result. |
| `run` (MFA mode) | `3` | Module or export could not be loaded. |
| `run` (MFA mode) | `4` | Internal VM fault. |
| `check` | `0` / `1` / `2` | Clean / check or denied lint failure / invalid usage, config, or unknown lint ID. |
| `test` | `0` / `1` / `2` | Every suite passed / a suite failed or the project could not be prepared / invalid invocation or configuration. |
| `cluster ping` | `0` / `1` | Peer answered / could not be reached. |
| `cluster global-converge` | `0` / `1` | Printed `converged` / printed `divergent` or failed on stderr. |
| `inspect crashdump` | `0` / `2` / `3` | Decoded and printed / file unreadable / invalid dump format or schema. |
