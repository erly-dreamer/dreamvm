# Building a mixed Rust and BEAM application

`dreamvm build` creates an application-specific DREAM executable. It can
compile Mix, rebar3, and Gleam projects and embed their
`ebin` and `priv` trees. The resulting executable can run on a compatible host
without loose application files or an installed Erlang, Elixir, or Gleam
runtime.

The [Phoenix acceptance application](../../../acceptance/phoenix_app/) packages
a Mix application into an assembled executable running BEAM processes with
Tier-1/Tier-2 Cranelift JIT (or build-time `--codegen` AOT). Linked application
Rust functions, Rust LiveView components (see the
[Tokenboard example](../../../examples/tokenboard/)), and runtime-installed
compiled Rust service factories support BEAM callers; see
[Use Erlang and Rust](../../guides/erlang-with-rust.md).

If the application needs only DREAM's Rust process model, start with
`dreamvm new --native PATH` instead. That command creates a native-only Cargo
project with a typed service and a live-VM test. Return to this guide when the
application needs bundled Erlang, Elixir, or Gleam code.

For a new mixed application, `dreamvm new --erlang PATH` creates a rebar3 and
Rust project, `dreamvm new --elixir PATH` creates a Mix and Rust project, and
`dreamvm new --gleam PATH` creates a Gleam and Rust project. All three use the
assembly manifest described below. Existing projects can add the same files
directly.

## Before you build

Assembly currently requires:

- a DREAM distribution executable built with the default `embedded-source`
  feature;
- the Rust toolchain used by the bundled DREAM source; and
- network access when a required rebar3 or Gleam release is absent from both
  the build host and DREAM's producer-tool cache.

The distribution executable supplies the exact OTP and Elixir archives selected
by the runtime profile. Rebuilding an ejected project does not need OTP or
Elixir installed. A Mix producer uses the distribution executable's own `mix`
command unless `tool` overrides it. For omitted rebar3 and Gleam tools, DREAM
checks the version from `mise.toml`. It imports a matching host executable when
one is available, otherwise it downloads the official release and verifies its
checked SHA-256 before extraction. The resulting executable lives in DREAM's
persistent build-tool cache, where its digest is verified before every reuse.
Their standard Erlang and Elixir subprocesses resolve through the distribution
executable first. Selecting either producer therefore does not add a separate
host OTP installation to the assembly requirements.

The producer-tool cache is separate from self-cleaning build scratch. It uses
`$XDG_CACHE_HOME/dreamvm/tools` or `$HOME/.cache/dreamvm/tools`; set
`DREAM_BUILD_TOOL_CACHE` to choose another location. After one successful
acquisition, later builds need neither the network nor a host installation for
that tool. A missing or damaged entry is reacquired when a checked download is
available for the host platform. Setting `tool` opts out of pinning, downloads,
and caching for that project entry.

Each Mix producer gets private build and dependency directories inside the
generated workspace. Existing `_build` and `deps` directories in the source
project are not inputs to assembly. Package-manager state is a separate build
input: producer commands inherit the build process's `HOME`, `MIX_HOME`, and
`HEX_HOME`, and may use the network when a locked package is missing. Their
`PATH` starts with private entries for the distribution executable's Erlang and
Elixir commands, followed by the build host's `PATH`. A project task that
invokes `git`, `make`, a native compiler, or another external program still
needs that tool on the build host. Producer failures include the command and
its captured output.

This is the application-assembly path. Building a DREAM distribution with a
different OTP or Elixir version still needs those inputs on the build host.
Finer-grained runtime-content selection is not implemented yet.

Stock and generated runtime bundles load the raw BEAM bytes of their
archives, as filesystem paths, `.ez` files, escripts, and explicit byte loading
do.

For embedded runtime archives, OTP defaults to storing its 202 boot-selected
BEAM entries uncompressed (`DREAM_EMBED_OTP_ZIP_POLICY=boot-beams-stored`,
with `deflated` as the explicit compact opt-out), and Elixir defaults to
storing `ebin` entries uncompressed (`DREAM_EMBED_ELIXIR_ZIP_POLICY=ebin-stored`,
with `deflated` as the explicit compact opt-out). Configured and generated
archives remain byte-authoritative.

DREAM's crates are not published yet. A normal source build of `dreamvm-cli`
contains the DREAM and erly sources used by assembly. A generated application
binary deliberately omits those sources, so use the distribution executable,
not a previously assembled application, to run another build. See
[Installing DREAM](../../guides/install.md#build-a-binary-with-native-crates).

## Assemble a Mix application

Place `dream.toml` beside `mix.exs`:

```toml
[project]
name = "my_app"
runtime = "elixir"

[[project.beam_projects]]
kind = "mix"

[rust]
manifest = "native/my_app_native/Cargo.toml"
```

Then build the executable:

```console
dreamvm build \
  --output build/bin/my_app
```

Without `--output`, the result is written beside the build manifest using
Cargo's executable name, normally `dreamvm` and `dreamvm.exe` or `dreamvm.wasm`
where the target requires that suffix. The build also writes `dream.build.lock`
there. Commit that lockfile; it is the generated Cargo lock used to resolve
later builds.

Use `--locked` in CI and release builds:

```console
dreamvm build \
  --locked \
  --output build/bin/my_app
```

This requires an existing `dream.build.lock` and fails if Cargo would change
the resolved Rust dependency graph. Run an unlocked build when you intend to
refresh dependencies, then review and commit the new lockfile. `--locked`
does not disable the network or isolate language package caches.

To build for another Rust target, pass its target triple:

```console
dreamvm build \
  --target x86_64-unknown-linux-musl \
  --output build/bin/my_app
```

The target and a suitable linker must already be installed for the active Rust
toolchain. When `--target` is omitted, DREAM reads Cargo's host triple and uses
it explicitly; ambient Cargo target configuration does not silently change the
output. Cargo reports the completed executable path, so platform suffixes such
as `.exe` and `.wasm` do not have to be guessed by the builder.

BEAM modules and application metadata are normally target-neutral. Native Rust
crates are compiled for the selected target. Native libraries and executable
ports inside BEAM application payloads remain unsupported because DREAM cannot
yet verify and materialize matching target assets.

### Build scratch

Without `--eject`, DREAM creates a self-cleaning build workspace under the
user's cache directory. It uses `$XDG_CACHE_HOME/dreamvm/build` when
`XDG_CACHE_HOME` is set, otherwise `$HOME/.cache/dreamvm/build`. The generated
crate, its Cargo target, and normalized BEAM application trees share that
workspace and are removed when the build finishes or fails.

Use `--scratch-dir` when that cache filesystem does not have enough space:

```console
dreamvm build \
  --scratch-dir /mnt/build-scratch \
  --output build/bin/my_app
```

`DREAM_BUILD_SCRATCH_DIR` provides the same host-level setting for scripts and
CI. The command-line option takes precedence. This location is deliberately not
part of `dream.toml`: it affects where a build runs, not what goes into
the executable. DREAM does not fall back to the system temporary directory; if
neither cache variable is available, the error explains how to choose a
scratch directory.

The workspace also owns the Mix producer's `MIX_BUILD_PATH` and
`MIX_DEPS_PATH`. They are removed with a non-ejected build workspace. An
ejected build keeps the generated Cargo project, but Mix output is still a
temporary producer input and is normalized into application archives. This
prevents stale project-local build output from entering the executable; it is
not an offline package cache.

### Package downloads

Use one persistent package-object cache when builds should not depend on each
developer's default package cache:

```console
dreamvm build \
  --package-cache /var/cache/my_app/beam-packages \
  --output build/bin/my_app
```

`DREAM_BUILD_PACKAGE_CACHE` provides the same setting for scripts and CI; the
command-line option takes precedence. Mix stores Hex package objects below
`hex/`, rebar3 uses `rebar3/`, and Gleam derives its package cache from the
selected root. Projects in one build may reuse those objects while retaining
separate build and dependency directories.

DREAM does not copy credentials or packages from the user's existing caches.
The first build may therefore need registry credentials and network access.
This setting controls cache placement and reuse; it is not an offline or
network-sandbox mode. Git dependencies, producer hooks, native compilers, and
other project tools remain explicit build-host inputs.

The Mix producer runs these commands with `MIX_ENV=prod`:

```console
mix deps --all
mix deps.get --check-locked  # only when the project declares dependencies
mix compile
```

A dependency-bearing project must already have `mix.lock`, and none of those
commands may change it. DREAM reads the complete graph from its private Mix
build path, dereferences Mix's top-level `priv` links, includes consolidated
protocol modules, and embeds each discovered application. Mix and Hex remain
responsible for dependency resolution.

At runtime, a generated application using the stock CLI composition exposes
its own `erl`, `mix`, `elixir`, and other supported multi-call names to BEAM
child processes. `System.cmd("mix", ...)` and Mix tasks that spawn another
language tool therefore return to the same application binary even when only
that one file was distributed. This uses a private temporary link directory;
an explicitly empty BEAM environment gets a private `PATH` containing only
DREAM's compatibility commands.
Acceptance coverage exercises direct `mix cmd`, a function alias that starts a
second `mix` OS process through `Mix.shell().cmd`, and Mix's partitioned
dependency compiler with the host tool path removed. The `mix cmd --shell`
case is covered separately with only the platform shell supplied outside
DREAM's private tool directory. Child standard input, output, exit status, and
executable discovery stay inside the assembled application.

This routing covers DREAM's BEAM tool entry points. A Mix task or alias that
starts another program, such as `git`, `make`, or an application-specific port
executable, still depends on that program unless the application packages and
exposes it deliberately. Prefer doing build-only orchestration before assembly.
Runtime tools should be treated as application resources with an explicit
target and provenance, not inferred from shell commands in `mix.exs`.

`project` defaults to the manifest directory. When `tool` is omitted, DREAM
runs the current executable with its `mix` command. Set `tool` only to override
that behavior:

```toml
[[project.beam_projects]]
kind = "mix"
project = "apps/web"
tool = ".mise/shims/mix"
```

Relative project paths and tool paths containing a directory separator are
resolved from `dream.toml`. A bare tool name is resolved through the
original build-host `PATH` before DREAM adds its private language-tool prefix
for producer subprocesses.

Every command run by a Mix, rebar3, or Gleam producer has a 30-minute
deadline. Set `timeout_seconds` on that `[[project.beam_projects]]` entry when a
project needs a different limit:

```toml
[[project.beam_projects]]
kind = "mix"
timeout_seconds = 3600
```

The limit applies separately to dependency inspection, dependency fetching,
and compilation. On timeout, DREAM stops the producer before returning. On
Unix it places each command in its own process group and stops its compiler and
helper descendants too. Standard output and standard error are drained
concurrently. DREAM retains at most 1 MiB from each stream, split between the
beginning and end, and reports the exact number of omitted bytes when output is
truncated.

## Choose the runtime contents

Every build manifest must select one profile:

| Profile | Embedded runtime | Use it for |
| --- | --- | --- |
| `minimal` | No OTP or Elixir archive | Specialized payloads whose complete application dependency graph is declared in the manifest |
| `otp` | Pinned OTP archive | Erlang and Erlang-target Gleam applications that do not depend on Elixir |
| `elixir` | Pinned OTP and Elixir archives | Elixir, Mix, and applications whose `.app` resource names `elixir` |

The builder rejects an `otp` payload whose `.app` resource depends on Elixir.
For `minimal`, every application named in an embedded `.app` dependency list
must also be present as a bundled application. The profile controls runtime
contents, not Cargo features for your native crates.

### Pre-warmed boot snapshots

Set `snapshot = true` under `[build]` in `dream.toml` (the default, or pass
`--snapshot` to `dreamvm build`) when the assembled executable should pre-warm
its bundled modules, frozen atoms, literal pool, ETS tables, and quiescent
actor heaps into read-only `.rodata` at build time:

```toml
[project]
runtime = "otp"

[build]
snapshot = true
```

```console
dreamvm build --snapshot --output build/bin/my_app
```

During assembly, DREAM loads the application `.beam` modules, its boot support
modules, and (for `otp` or `elixir` profiles) a selected core runtime subset
into a fresh single-scheduler VM at the quiescent pre-network boundary (minimal
bundles with OTP `kernel` and `stdlib` archives on the code path also pre-start
the minimal kernel I/O stand-ins). Module `-on_load` hooks run in that standard
build-time VM under DREAM's trusted-input contract rather than inside an OS
sandbox. Capture then compacts live actor heaps into read-only old-generation
slices, seals boot atoms, and compiles the resulting `PrevalidatedBootImage`
into the generated Rust crate. Application start callbacks and remaining
runtime modules load normally at start; bounded `run` invocations without extra
code-path overrides restore directly from `.rodata` without re-parsing the
captured `.beam` modules, advancing local reference IDs and reseeding fresh OS
randomness on every start, while `daemon`, `erl`, and interactive tool commands
continue to boot from the embedded runtime bundle. Snapshot capture refuses OS
sockets, files, ports, and unserializable native resources that remain open
when capture finishes. Rust-owned `build.rs` pipelines can generate the same
`.rodata` module via `dreamvm_build::capture_bundle_snapshot_rodata`.

Compiled-in OTP and Elixir archives are validated before the VM starts. The
same check applies when an embedding application supplies runtime bytes:
malformed archives, unsafe or duplicate paths, non-file entries, and archives
without a `lib/<application>/ebin/<file>` payload fail during configuration.

An `otp` or `elixir` executable writes one file outside itself when it starts.
OTP's host-name lookup runs the `inet_gethost` port program, and a program
inside the executable cannot be run in place, so the first start writes it to
`$XDG_CACHE_HOME/dreamvm/erts-bin/<digest>/inet_gethost`. Without
`XDG_CACHE_HOME` the directory is `$HOME/.cache/dreamvm/erts-bin`, and without
either it is under the system temporary directory. The file is derived from the
executable, so deleting it is safe: the next start writes it again. Nothing is
written next to the executable.

## Add rebar3 or Gleam projects

BEAM projects can be combined in one manifest. They are built in manifest
order, and the applications produced by each project are sorted by application
name before being appended to the executable's code path.

For rebar3:

```toml
[project]
runtime = "otp"

[[project.beam_projects]]
kind = "rebar3"
project = "services/catalog"
profile = "prod"
```

The default profile runs `rebar3 compile` and reads `_build/default/lib`. Any
other simple profile name runs `rebar3 as PROFILE compile` and reads
`_build/PROFILE/lib`. With no `tool`, DREAM uses its pinned producer-tool
cache. A project may begin without `rebar.lock`, but the build fails if rebar3
creates or changes that file; review the new lock and run assembly again.
Rebar3 can also run through an assembled executable's compatibility commands
and load changed source and `priv` content ahead of the bundle.

For Gleam:

```toml
[project]
runtime = "otp"

[[project.beam_projects]]
kind = "gleam"
project = "services/rules"
```

The producer runs `gleam export erlang-shipment` and consumes
`build/erlang-shipment`. The project must target Erlang and already contain
`manifest.toml`; the build fails if that file changes. `tool` defaults to
the pinned cached Gleam compiler. Its subprocesses use DREAM's `escript` and
`erlc` commands during assembly. The cached compiler remains a build input and
is not copied into the assembled executable.

Each producer must yield complete OTP application directories with one
`ebin/*.app` resource and at least one `.beam` file. DREAM embeds the whole
resolved application graph, not only the top-level project.
The generated application exposes DREAM's documented Erlang and Elixir
compatibility commands. It does not gain `rebar3` or `gleam` commands merely
because those tools produced its application archives.

## Embed already-built applications

Use `[[project.applications]]` when another build step already produced ordinary OTP
application trees:

```toml
[project]
runtime = "otp"

[[project.applications]]
name = "my_app"
version = "1.2.3"
path = "_build/prod/lib/my_app"

[[project.applications]]
name = "my_dependency"
version = "2.0.0"
path = "_build/prod/lib/my_dependency"
```

Each path must contain `ebin/<name>.app`; its application name and literal
version must match the manifest. `ebin` is required and `priv` is optional.
Explicit applications keep manifest order. Their names must not collide with
each other or with applications discovered from a BEAM project.

The application payload is exact: DREAM includes every regular file below
`ebin/` and `priv/`, recursively, and does not include sibling directories such
as `src/`, `test/`, or `doc/`. Application code can read bundled files with
`file:read_file/1` or a read-only `file:open/2`, enumerate directories with
`file:list_dir/1` and `file:list_dir_all/1`, and use the equivalent
`prim_file` calls. Metadata reads through `file:read_file_info/1,2`,
`file:read_link_info/1,2`, `erl_prim_loader:read_file_info/1`, `File.stat/1`,
and `filelib` report the archive's exact size, file type, and mode. Bundles do
not contain symlinks, so their stat and lstat results agree. An archive is not a host filesystem: access is `read`, unavailable timestamps
are `undefined`, and host-only identity fields are zero.
`code:priv_dir/1` returns the virtual `priv` path used by those functions. No
extraction beside the executable is required.

Bundled-asset file and `sendfile` error contracts:

- Opening a bundled asset for write or append returns `{error, eacces}`.
- Writing to or truncating an open bundled descriptor returns `{error, ebadf}`.
- Calling `prim_file:read_handle_info_nif/1` on a bundled descriptor returns
  `{error, enotsup}`.
- Passing a closed raw handle or negative offset to `socket:sendfile` or
  `prim_file:get_handle_nif/1` returns `{error, einval}` (`{error, badarg}`
  from `prim_inet:sendfile/4`).

The packer rejects overlapping roots, symlinks, path traversal, native
libraries, executable ports, and duplicate application identities. It
normalizes archive paths, file modes, timestamps, and ordering, but does not
rewrite `.beam` compile metadata or other file contents. Reproducible payload
bytes still depend on the language compiler and its flags.

Bundling is the redistribution path, not a requirement for the edit-compile-run
loop. Ordinary filesystem code paths supplied with `-pa`, `ERL_LIBS`, or
`dream.toml` remain ahead of the bundled application paths. Point one of those
at the current build output to reload code and resources from disk while the
bundle remains the fallback release snapshot.

One executable is limited to 256 applications, 1 GiB of compressed application
archives, 2 GiB uncompressed, and 65,536 archive entries. One application is
limited to 16,384 entries and 512 MiB uncompressed; one file may be at most 128
MiB, and an `.app` resource at most 1 MiB.

## Package an application from a Rust build script

A Rust-owned executable does not need to hand its `main` function to
`dreamvm build`. Add `dreamvm-build` under `[build-dependencies]`, compile the
BEAM sources into an ordinary OTP application directory, and package it from
`build.rs`:

```rust,no_run
let bytes = dreamvm_build::pack_application(
    "my_app",
    "1.2.3",
    std::path::Path::new("target/beam/my_app"),
)?;
std::fs::write(std::path::Path::new(&std::env::var("OUT_DIR")?).join("my_app.zip"), bytes)?;
# Ok::<(), Box<dyn std::error::Error>>(())
```

The root must contain `ebin/my_app.app`, compiled modules, and optional `priv`
files. At runtime, include the archive and pass it through
`EmbeddedApplication`, `ApplicationBundle`, and `RuntimeBundle` from the
`dreamvm` facade. `minimal` is sufficient only when the complete
application graph needs no OTP library modules. Use `RuntimeBundle::otp` when
the application calls modules such as `gen_server` or `application`.

The [embedded rules example](../../../examples/embedded-rules) shows the complete
path and runs its copied binary with an empty environment. Compiler tools are
needed while Cargo builds the project, but the resulting executable does not
read the source tree, application output, or host language installation.

## Link native Rust crates

In unified `dream.toml`, `Cargo.toml` and `Cargo.lock` own the Rust dependency
graph while `[rust]` controls Cargo invocation (`manifest`, `packages`,
`features`, `default_features`, `cargo_profile`, `build_tool`, `rustflags`, and
`companion_modules`; see the
[unified configuration reference](../configuration.md#rust)):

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

When the linked Cargo crate depends on `rustler` (`0.37.4`), `dreamvm build`
patches its `rustler` dependency to DREAM's source shim automatically (legacy
`dream.build.toml` manifests mark the same crate entry with
`rustler_shim = true`). The [Rustler NIF oracle](../../../acceptance/rustler_oracle/)
assembles an unchanged Rustler crate via `acceptance/rustler_oracle/dream.toml` and
compares it directly against stock OTP. Linked Rust callbacks execute through
the shim after their wrapper commits `load_nif/2`. The general C NIF ABI and
dynamic NIF libraries are not supported.

The generated binary links each selected crate and collects its `#[bif]`
registrations. Native functions become callable through the ordinary runtime
provider table; NIF wrappers must complete their module load transaction. The
manifest hash reported by `dreamvm:build_info/0` distinguishes artifacts
assembled with different feature selections.

Native crates run in the same process and address space as the VM. Treat their
entire Cargo dependency graph as trusted code. Assembly does not sandbox them.
It also refuses `panic = "abort"` in `RUSTFLAGS` or
`CARGO_BUILD_RUSTFLAGS`, because DREAM's native panic boundary requires
unwinding. See [Failures, exits, and cancellation](lifecycle.md).

Native application code, including environment-aware BIFs, should depend on
the public `dreamvm` facade. The
[native call-context guide](env-and-suspend.md) shows the one-dependency BIF
surface and its scheduler rules.

While DREAM's Rust packages remain unpublished, an external path-native crate
resolves its exact `dreamvm` version from the source bundle carried by
the distribution CLI. The generator does not patch other DREAM crates;
application code must not use this mechanism to reach runtime internals.

## Start bundled applications

Assembly puts application modules, `.app` metadata, and `priv` resources on the
code path. It does not start the applications merely because they are bundled.
Start them through the normal OTP application controller. For a daemon, list
them under `[project] start_apps` in `dream.toml`:

```toml
# dream.toml
[project]
start_apps = ["my_app"]
```

```console
./build/bin/my_app daemon --config dream.toml
```

The repeatable `--start APP` daemon option is the command-line equivalent.
Deployment secrets and operator overrides (`--config`, `DREAM_CONFIG`,
`dream.local.toml`) remain separate from the assembled binary and are not
embedded automatically.

For development, keep using filesystem code paths such as `-pa`, `-pz`,
`ERL_LIBS`, or `[project] code_paths` in `dream.toml`. They take precedence over the
bundled baseline. An assembled Elixir application can run its normal Mix tasks
directly:

```console
./build/bin/my_app mix run
./build/bin/my_app mix test
./build/bin/my_app mix phx.server
```

Mix compiles current source and `priv` resources into `_build`; later commands
recompile changed files. Phoenix's own code reloader keeps its usual role: its
request hook asks Mix to compile stale modules before dispatch. DREAM does not
add another watcher or replace the framework's reload policy.

`just acceptance-phoenix-reload` covers the framework path. It prepares a
temporary Phoenix development build with the pinned host toolchain, starts
`mix phx.server` through an assembled DREAM executable, changes an Elixir
module and resource, and verifies both changes on the next request. The server
runs with an empty `PATH`, so it cannot borrow a host `erl`, `elixir`, or `mix`
executable. It does receive the pinned `MIX_HOME`, which contains the Hex
archive installed by the fixture setup. Initial compilation uses the host
toolchain; DREAM's self-hosted Mix path is not yet used for first-time
compilation of a graph this large.

An Erlang project can run an external rebar3 archive through the assembled
runtime, then add rebar3's loose `ebin` directory ahead of the bundle:

```console
./build/bin/my_app escript /path/to/rebar3 compile
./build/bin/my_app erl \
  -pa "$PWD/_build/default/lib/my_app/ebin" \
  -noshell -eval 'my_app:run(), halt(0).'
```

The rebar3 archive remains a development input; it is not embedded in the
application merely because the rebar3 producer built it. Its BEAM and standard
compiler subprocesses use the assembled executable's OTP runtime. Project
plugins, hooks, ports, Git dependencies, and native compilation may still need
their own host tools.

A Gleam project keeps the native Gleam compiler outside the assembled
executable. Create DREAM's standard BEAM tool entries, then run the compiler by
absolute path with those entries first:

```console
mkdir -p build/dream-tools
./build/bin/my_app link "$PWD/build/dream-tools" --force
PATH="$PWD/build/dream-tools" \
  XDG_CACHE_HOME="$PWD/build/gleam-cache" \
  /path/to/gleam export erlang-shipment
./build/bin/my_app erl \
  -pa "$PWD/build/erlang-shipment/my_app/ebin" \
  -noshell -eval 'my_app:run(), halt(0).'
```

The private path gives Gleam DREAM-backed `erl`, `erlc`, and `escript`
commands without adding a `gleam` runtime command. The package-cache setting
controls placement and reuse; it neither seeds packages nor disables the
network. Dependencies may need registry credentials and network access, while
Git dependencies, native compilation, or project-specific subprocesses need
their own host tools. Put any deliberately supplied tool directories after the
DREAM tool directory.

## Inspect or keep the generated Cargo project

Pass `--eject` to retain the generated crate:

```console
dreamvm build \
  --eject build/assembled \
  --output build/bin/my_app
```

The ejected project contains its own workspace, the bundled DREAM and erly
sources under `.dreamvm/source`, and the selected runtime archives under
`.dreamvm/runtime`. Its generated Cargo configuration points at those archives
with project-relative paths. It can be copied away from the checkout that
created it and rebuilt without an OTP or Elixir installation. If the manifest
uses local native paths, copy the surrounding application tree as well so those
relative paths still resolve.

Running the same ejected build again updates the project in place. Generated
files whose bytes have not changed keep their filesystem metadata, so Cargo can
reuse the release graph. Changed source and payload files are replaced, and
files no longer present in the source or application bundle are removed. Treat
the ejected files as generated output; make application changes in the source
manifest and projects, then run `dreamvm build` again.

For an OTP or Elixir profile, the assembled executable exposes its provenance
through `dreamvm:build_info/0`:

```console
./build/bin/my_app erl -noshell -eval \
  'io:format("~p~n", [dreamvm:build_info()]), halt(0).'
```

The map reports the runtime profile, Rust target, manifest and Cargo lock
hashes, native crate source labels and each entry's `rustler_shim` boolean,
ordered applications and their archive hashes, and the aggregate
application-bundle hash. It also reports SHA-256
digests for the exact compressed OTP and Elixir archives carried by the
selected profile. `minimal` reports neither archive, `otp` reports only OTP,
and `elixir` reports both. `doctor` hashes the embedded bytes again and rejects
a provenance mismatch. Plain distribution binaries report an unstamped build
instead.

For a Rustler assembly, `./build/bin/my_app inspect
rustler-compatibility` correlates that manifest choice with the generated
Rustler module, NIF, scheduling, cost, and automatic resource inventory linked
into the exact executable. This inventory describes linked declarations; dispatch still requires the
exact module version to complete its load transaction. The
[report reference](../rustler-compatibility-report.md) explains its
limits.

## Current limitations

- DREAM's crates and release binaries are not published yet, so assembly starts
  from a source-built distribution executable carrying the compilation bundle.
- Pinned rebar3 and Gleam releases have checked acquisition and offline cache
  reuse. Rust, OTP, Elixir, Cargo packages, Mix/Hex packages, explicit tool
  overrides, other external tools, and network policy still come from the
  build host. The explicit package-object cache does not seed itself or make
  arbitrary producer work offline, and there is no complete offline mode for
  the whole build.
- Loose Mix, rebar3, and Gleam build output takes precedence over the bundled
  application and is checked across source and `priv` changes. rebar3 runs
  through the assembled OTP runtime; Gleam uses its external compiler with
  only the assembled executable's BEAM commands on `PATH`. Phoenix's
  request-driven reload is also checked through an assembled executable. The
  build manifest does not yet describe named overlays.
- Native libraries and executable ports inside BEAM application payloads are
  rejected rather than copied into an archive where the operating system could
  not execute them.
