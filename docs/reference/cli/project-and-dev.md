# Project and development commands

Use `new` to create an application or `init` to add DREAM to an existing
project. From that directory, you can inspect the configuration, run code with
hot reload, test it, and build the executable you'll deploy.

| Task | Command |
| --- | --- |
| Start a project | [`new`](#create-a-project-dreamvm-new) or [`init`](#initialize-and-inspect-configuration-dreamvm-init-dreamvm-config) |
| See which settings apply | [`config check` and `config effective`](#initialize-and-inspect-configuration-dreamvm-init-dreamvm-config) |
| Work on a running application | [`dev`](#develop-with-hot-reload-dreamvm-dev) or [`run`](#run-a-project-or-a-single-beam-function-dreamvm-run) |
| Exercise or check your code | [`test` and `test --sim`](#run-project-tests-and-simulations-dreamvm-test), [`check --lint` and `check --specs`](#validate-config-lint-native-rust-and-verify-beam-specs-dreamvm-check) |
| Ship an executable | [`build`](#assemble-an-executable-dreamvm-build) and [package BEAM fixtures](#ship-compiled-beam-modules-with-a-rust-crate) |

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

For a mixed project, choose one language and a fresh directory. These
commands create equivalent starters for Erlang (rebar3) and Elixir (Mix).

| Starter | Erlang | Elixir |
| --- | --- | --- |
| Create | `dreamvm new --erlang sample-service` | `dreamvm new --elixir sample-service` |
| Generated test | `?assertEqual(42, dreamvm_math:add(20, 22)).` | `assert :dreamvm_math.add(20, 22) == 42` |
| Start the linked Rust counter | `{ok, Counter} = dreamvm_native:spawn_link(dreamvm_counter, [], counter).` | `{:ok, counter} = DreamVM.Native.spawn_link(:dreamvm_counter, [], :counter)` |
| Send it a request | `gen_server:call(Counter, {increment, 42}).` | `GenServer.call(counter, {:increment, 42})` |

The generated test calls `dreamvm_math:add/2`, a Rust built-in function that
takes two integers. The application entry exercises a different interface. It
gets a process ID from `spawn_link` and sends that process a counter request.
The `--gleam` starter exercises both interfaces through Gleam's Erlang externals.

From either starter, run the tests and package the application:

```console
$ cd sample-service
$ dreamvm test
$ dreamvm build
$ ./build/sample_service run
```

The executable calls its embedded entry and exits when the call returns.
The generated manifest converts hyphens in the project name to underscores
for the executable name. For interactive changes, run `dreamvm dev` in the
project root. Inside `native/service`, Cargo uses the starter's
[SDK patches](../../guides/start/01-install.md#start-a-project) for Rust checks and tests.

## Initialize and inspect configuration (`dreamvm init`, `dreamvm config`)

Run `dreamvm init [PATH]` in an existing Mix, Phoenix, Gleam, rebar3, or Cargo
project. The path defaults to the current directory. DREAM writes
`dreamvm.toml` and adds `/dreamvm.local.toml`, `/.dreamvm/`, and `/build/`
to `.gitignore`. To replace a manifest that's already there, pass `--force`.

When it finds a `Cargo.toml` in the root, in `native/`, or in a direct child
of `native/` or `crates/`, the default CLI
also extracts its SDK into `.dreamvm/source`. It uses `cargo metadata` to
find version dependencies and writes patches for them in `.cargo/config.toml`,
so put Cargo on your `PATH`. It preserves existing patch entries and comments,
warns if Cargo would prefer a legacy `.cargo/config`, and seeds a missing
`Cargo.lock`. It writes `dreamvm.toml` last so you can retry a failed setup.

For a Cargo workspace with a virtual manifest, init selects its sole
runnable member. If several members can run, use
`dreamvm init --rust-manifest crates/my_app/Cargo.toml` to choose one.
Mix, rebar3, and Gleam projects can discover several native libraries
from their conventional directories.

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

Both commands default to the daemon profile, `prod`. They search parent
directories for `dreamvm.toml` or accept `--manifest FILE` (alias
`--manifest-path`). Use `--config FILE` or
`DREAMVM_CONFIG` to layer a runtime file over it, `--target TRIPLE` to select
target settings, and `--locked` to omit `dreamvm.local.toml`. See the
[configuration reference](../configuration.md) for all fields and their
precedence.

## Develop with hot reload (`dreamvm dev`)

`dreamvm dev` watches BEAM, Gleam, configuration, dependency, and Rust source
files together. It reloads compatible changes into the running application.
When the terminal shortcut reader starts, it prints its keys, including `r`
to reload changed crates and `o` to open the latest compile error.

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

Arguments after `--` go to the outer runner. For example, in a Phoenix
project use `dreamvm dev -- phx.server` to start the web server. See
[Interactive development and hot reload](../../guides/polyglot/06-dev-reload-lints-and-specs.md)
and the [dev reload contract](../rust-sdk/dev-reload.md) for layout-hash state
survival, `config/*.exs` live diffing, and `dreamvm:code_info/0,1`.

## Run a project or a single BEAM function (`dreamvm run`)

A BEAM function is identified by its module, function name, and number of
arguments (arity), often abbreviated to MFA. You can run a project entry
or name a single function yourself.

| Invocation | What it runs |
| --- | --- |
| `dreamvm run [-- APP_ARGS...]` | Run the project in this directory or a parent. DREAM compiles the necessary artifacts and prepares linked Rust code for BEAM projects. Put application arguments after `--`, as in `dreamvm run -- --port 4000`. |
| `dreamvm run [MODULE.beam] module:function/arity [TERMS...]` | Call one export and print the result as an Erlang term. Omit the file to find the module on the code path. A path with a directory must name an existing file. |

Arity ranges from 0 to 255. Arguments can be integers of any size, atoms,
lists, or tuples. A bare atom starts with a lowercase letter. Within a
single-quoted atom, use `\'` for a quote and `\\` for a backslash.
An empty list is valid, but an empty element such as the last one in
`[1,]` is a usage error.

**Project entry rules**

| Where `run` starts | What happens |
| --- | --- |
| Rust binary project | Runs the Cargo binary. A Rust library without a binary or BEAM entry has nothing to run and exits `2`. |
| BEAM project with `[project] entry` | Starts `start_apps` and calls `"module:function/0"` or `"module:function/1"`. An arity-1 entry receives the arguments after `--` as a list of strings. A Mix task entry such as `"mix phx.server"` runs that task. |
| Mix project without an entry | Runs `mix phx.server` for Phoenix, `mix run --no-halt` for an application with a `mod:` callback, or `mix run` otherwise. |
| Other BEAM project without an entry | A Gleam project runs `gleam run`. Other projects start `start_apps` and keep running, or exit `2` if there's nothing to start. |
| Copied executable (`./build/<name> run`) | Starts the embedded applications and calls the embedded entry. With applications alone, it keeps running. Only a function entry can be embedded, so a project with a Mix task entry needs `start_apps` to run this way. With neither, it exits `2`. |

With an OTP runtime, single-MFA mode boots OTP as `erl -noshell` does and calls
the function in `init`'s boot process after the boot script with the registered
`user` process as its group leader.

```console
$ dreamvm run lists:sum/1 '[1,2,3]'
6
$ dreamvm run Elixir.Enum:sum/1 '[1,2,3]'
6
```

The shell quotes keep the list together as one argument. Both commands call a compiled
function and print its return value. For
your own module, pass its file before the function name or put its `ebin`
directory (compiled modules) on the code path with `--pa`. Elixir module
names on this command line include their `Elixir.` prefix.

| Option | Purpose |
| --- | --- |
| `--manifest FILE` | Explicit `dreamvm.toml` base manifest (alias `--manifest-path`). |
| `--config FILE` | External operator runtime override layered over `dreamvm.toml` (overrides `DREAMVM_CONFIG`). |
| `--profile NAME` | Active profile (`dev` by default; overrides `DREAMVM_PROFILE`). A Mix project compiles and runs under `MIX_ENV` when it is set, else the profile's environment: `prod` and `test` map to themselves and other profiles to `dev`. `MIX_BUILD_PATH` is honored, and `VmConfig::from_project()` reads the same build directory. |
| `--release` | Run in release mode (selects `prod` profile unless `--profile` is set). |
| `--log-level LEVEL` | Override the primary log level (`emergency`..`debug`, `all`, or `none`). |
| `--slice-reductions N\|cooperative` | Scheduler preemption slice reduction budget. |
| `--pa DIR`, `--pz DIR` | Prepend (`--pa`) or append (`--pz`) an `ebin` directory in MFA mode. Repeatable; `--pa` keeps argument order. |

For a Rust binary, `run` forwards `[rust] features` and
`default_features` to Cargo. `--release` wins over `[rust] cargo_profile`.
Without either setting, the default is Cargo's `release` profile for a
production environment and `dev` otherwise. Each `[rust] rustflags` entry
is one compiler argument. DREAM appends those entries after the first
available flag source from `CARGO_ENCODED_RUSTFLAGS`, `RUSTFLAGS`, and
`CARGO_BUILD_RUSTFLAGS`.

`ERL_LIBS` and `[project] code_paths` in [`dreamvm.toml`](../configuration.md)
also supply code paths. A directory containing modules named like OTP's belongs
on `--pz` so it cannot shadow OTP boot modules.

If the called function calls `erlang:halt/0` or `erlang:halt/1`, `run` exits
with the requested status instead of printing a return value, preserving prior
output. If the function raises an exception, `run` prints its class, Erlang
reason, and stacktrace to stderr and exits with status `1`. For example,
`exit(17)` raises an exception and exits the CLI with status `1`.

`run` in MFA mode is intended for a bounded call. Use `daemon` when the
application needs a persistent node or OTP application lifecycle.

## Run project tests and simulations (`dreamvm test`)

```console
$ dreamvm test
$ dreamvm test --rust
$ dreamvm test --beam
$ dreamvm test --sim
```

To run one scenario, point `--pa` at its compiled code and name the
zero-argument function. These commands exercise the Erlang and Elixir
versions of the [checkout replay example](../../guides/observability-and-debugging/03-time-travel-and-forensics.md).

| Task | Erlang | Elixir |
| --- | --- | --- |
| Compile | `dreamvm erlc +debug_info checkout.erl` | `dreamvm elixirc checkout.ex` |
| Simulate | `dreamvm test --sim --pa checkout.beam --module checkout --function submit` | `dreamvm test --sim --pa Elixir.Checkout.beam --module Elixir.Checkout --function submit` |

Both versions raise a `{short_reservation, 1, 2}` exception. The simulator
exits with status 1 and saves a reproducer for that seed. Use `--replay` with
the saved file and the same `--pa` path to check a fix.

| Option | Purpose |
| --- | --- |
| `--manifest FILE`, `--config FILE`, `--profile NAME` | Explicit `dreamvm.toml` base manifest, operator runtime override, and active profile (`test` by default; overrides `DREAMVM_PROFILE`). |
| `--locked` | Ignore `dreamvm.local.toml`. |
| `--rust`, `--beam` | Run only Rust (`cargo test`) or only BEAM (`mix test`, `gleam test`, `rebar3 eunit`/`ct`) tests. |
| `--sim` | Run the single-OS-thread deterministic multi-node simulator. |
| `--seeds N`, `--seed VALUE` | Number of seeds (default 1) and starting 64-bit seed (default `0x51A02026`, decimal or hex accepted). |
| `--nodes N`, `--schedulers N` | Simulated nodes (default 3, clamped to 1 through 16) and virtual schedulers per node (default 2, minimum 1). |
| `--max-turns N`, `--chaos LIST` | Turn budget per seed (default 5000) and optional comma-separated fault domains (`net`, `vfs`, or `net,vfs`; anything else is rejected). |
| `--out-reproducer FILE` | Write a failing seed's `.sim.cbor` counterexample to `FILE`. |
| `--replay FILE`, `--scenario FILE` | Replay a `.sim.cbor` counterexample; JSON `outcome` is `reproduced`, `different_failure`, `nondeterministic`, or `resolved`. Only a resolved replay exits `0`. |
| `--pa PATH`, `--module MOD`, `--function FUN` | Load extra `.beam` paths (each must exist) and run one standalone `MOD:FUN/0` scenario instead of `[[test.sim]]`; a run fails when it raises or returns a tuple headed by `error`. A path that does not exist, a module that cannot load, or an entrypoint the code does not export fails setup (exit 1) before a scenario runs. A configured `[project].code_paths` entry that is not a directory is also a setup error. |
| `--json` | Emit a simulation summary on stdout. Requires `--sim`. |

Without `--sim`, `dreamvm test` discovers `dreamvm.toml` (under the `test`
profile), prebuilds and preloads any `[rust]` leaf crates, runs BEAM tests,
and runs `cargo test` with resolved `DREAMVM_MANIFEST`, `DREAMVM_PROFILE`, and
runtime paths exported. In a rebar3 project, EUnit runs first, followed by
Common Test if `test/` contains a `*_SUITE.erl` file. In a Mix project the
BEAM test command is `mix test`. Use positional `FILTER` arguments to select
tests. When both suites are configured, select `--rust` or `--beam` before
forwarding runner options after `--`.

Without a DREAM manifest, the current directory selects the suite by its
first matching build file (`mix.exs`, `gleam.toml`, `rebar.config`, then `Cargo.toml`).

In a project, `--sim` compiles the BEAM sources and adds their compiled
directories to the simulator's code path. If the project has a native Rust
manifest or packages, it warns that simulation skips those crates. Use
`dreamvm test --beam` to exercise a BEAM suite that calls native Rust.

By default the simulator runs each `[[test.sim]]` scenario in manifest
order. Command-line options override the scenario settings. With several
scenarios, a failure writes `<module>_<function>_<n>.sim.cbor`, where `n`
starts at 1. With `--out-reproducer fail.sim.cbor`, the corresponding name
is `fail_<module>_<function>_<n>.sim.cbor` in the same directory.

**A successful run with 0 turns** is expected for the built-in idle cluster.
Without a scenario or entry function, the simulator has no application work
to schedule. It also warns on stderr if a non-replay run loads no user
`.beam` files. To exercise your code, declare a `[[test.sim]]` scenario or
pass `--pa PATH --module MOD --function FUN` (default function `sim_entry`).
An explicit module or `--replay` selects one target and also works outside
a project.

`dreamvm test` exits `0` when every suite passes, `1` when a suite fails or the
project cannot be prepared, and
`2` for an invalid invocation or project configuration.

## Validate config, lint native Rust, and verify BEAM specs (`dreamvm check`)

`dreamvm check` runs up to three phases: configuration, native Rust lints,
and BEAM spec and behaviour verification. You can combine phase selectors.
What it builds depends on whether you name files:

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
  With paths and no phase selector, both lint and specs run. Path mode needs
  no manifest and never builds anything. Outside a project, `--lint`
  or `--specs` without a path checks the current directory the same way.

If rebar3 or Gleam is absent from `PATH`, the specs phase reports the
skipped compilation and checks any existing artifacts. If you configure a
`tool` executable, its absence or failure makes the check fail.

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
| `--json` | Write the BEAM spec report as JSON on stdout. Lint findings and coverage go to stderr. |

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

When lint and specs both run, the higher phase exit code wins.

Look up individual findings in the [native Rust lint catalog](../native-lints.md).

## Assemble an executable (`dreamvm build`)

`dreamvm build` reads `dreamvm.toml` (under the `prod` profile, ignoring
`dreamvm.local.toml`) and writes a standalone executable to
`build/<project.name>` beside the manifest by default (`build/dreamvm` when
`[project] name` is unset), adding the target's executable suffix (`.exe` on
Windows, `.wasm` on `wasm32`). `--output FILE` takes precedence over
`[build] output`, which is resolved relative to the manifest directory and
takes precedence over the default.

- For a project with a Rust binary, DREAM builds the selected Cargo binary
  using `[rust] cargo_profile` (default `release`) and copies it to the output
  path. Use `[rust] manifest`, `[rust] bin`, and `--target` to select the build.
- For a Mix, rebar3, or Gleam application, DREAM compiles the BEAM project
  and linked Rust crates, then packages them with the runtime. The executable
  carries the project's function entry and `start_apps`.

Mix builds use `prod` by default. To choose another environment, set
`beam = { kind = "mix", mix_env = "staging" }` under `[project]`.
Automatically discovered Rust dependencies that only produce a `cdylib`
are skipped. To link one into the executable, add `"rlib"` to its
`[lib] crate-type`.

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
| `--codegen MODE` | `jit` (default), `aot`, `aot-only` (precompiled code without the JIT), or `aot-closed` (direct cross-module calls, disables hot reload). An unreadable embedded atom table stops standalone AOT compilation. |
| `--shake MODE` | Select `none` (default), `modules`, or `deep` to control removal of unreachable code. Use `[build] keep_modules` to retain modules called by name at runtime. |
| `--snapshot`, `--no-snapshot` | Require a boot snapshot or skip capture. By default capture is attempted for a BEAM build and a capture failure falls back to bundled modules. Rebuild after upgrading DREAM: a snapshot module generated by another version, such as one kept with `--eject`, is rejected at startup. |
| `--strip`, `--no-strip` | Strip symbols in the generated release binary (`--strip`) or keep them (`--no-strip`). |
| `--verify-specs` | Run static cross-module spec and behaviour verification before packing. |
| `--locked` | Enforce committed `Cargo.lock` and BEAM lockfiles (`mix.lock`, `rebar.lock`, `manifest.toml`). |
| `--package-cache DIR` | Redirect Hex, rebar3, and Gleam package caches. |
| `--scratch-dir DIR` | Override `DREAMVM_BUILD_SCRATCH_DIR` for temporary assembly artifacts (conflicts with `--eject`). |
| `--eject DIR` | Keep the generated Rust binary crate for inspection or offline Cargo builds (reuses the lockfile from a previous assembly unless you pass `--force`). |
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

### Ship compiled BEAM modules with a Rust crate

Declare the files in the library's `Cargo.toml` so applications that depend
on it can compile against those modules and include them in an executable.

```toml
[package.metadata.dreamvm]
beam_fixtures = ["fixtures/arith.beam"]
```

Include those files when you publish the crate. Use paths relative to the
crate's manifest directory, with forward slashes and without `..` components.
Symlink targets must stay inside the crate. Name each file after its BEAM
module, followed by `.beam`. Packages can share a fixture filename when
the files have identical contents.

In the consuming application, set `[rust] manifest` in `dreamvm.toml` to
the native library's `Cargo.toml` to build it with `dreamvm dev`, `dreamvm mix`, and `dreamvm run` even when
its SDK dependencies come through an ecosystem crate such as
`dreamvm-liveview`.

DREAM stages fixtures from the native crate and its resolved Rust
runtime dependencies in `.dreamvm/companions/ebin` for BEAM compilation.
A packaged BEAM application carries them in `dreamvm_companions`.

Follow the [assembly walkthrough](../../guides/build-and-ops/01-single-binary-and-snapshots.md) to try a copied
executable, or look up a manifest field in the
[configuration reference](../configuration.md).
