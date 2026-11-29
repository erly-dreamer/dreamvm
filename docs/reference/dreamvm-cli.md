# Command-line guide

The `dreamvm` command can run BEAM code, start a long-lived node, assemble a
self-contained application, and provide familiar Erlang and Elixir tools from
the same executable.

Run `dreamvm --help` to see every command, or `dreamvm <command> --help` for
the complete options accepted by one command.

## Choose a command

| Task | Command |
| ---- | ------- |
| Call one exported BEAM function | `dreamvm run` |
| Start a long-lived node | `dreamvm daemon` |
| Open an Erlang or Elixir shell | `dreamvm erl`, `dreamvm iex` |
| Use an Erlang or Elixir tool | `dreamvm erlc`, `escript`, `ct_run`, `dialyzer`, `typer`, `elixir`, `elixirc`, or `mix` |
| Initialize `dream.toml` in an existing repository | `dreamvm init` |
| Validate or inspect resolved configuration | `dreamvm config check`, `dreamvm config effective` |
| Create a Rust, Erlang, Elixir, or Gleam project | `dreamvm new` |
| Run the interactive polyglot hot-reload loop | `dreamvm dev` |
| Assemble a self-contained executable | `dreamvm build` |
| Install compatibility command names | `dreamvm link` |
| Inspect a BEAM file | `dreamvm inspect` |
| Probe another node | `dreamvm cluster` |
| Check a local installation | `dreamvm doctor` |
| Read or query a DREAM or OTP crashdump | `dreamvm crashdump` |
| Debug processes over DAP or deterministic replay | `dreamvm debug` |
| Export a crash incident to a `.sim.cbor` reproducer | `dreamvm incident export` |
| Bisect git commits against a `.sim.cbor` scenario | `dreamvm bisect` |
| Serve the four-surface MCP triage server | `dreamvm mcp` |
| Run deterministic multi-node simulations | `dreamvm test --sim` |
| Verify `.beam` specs and behaviours statically | `dreamvm check --specs` |
| Inspect live VM processes and memory | `dreamvm top` |
| Check native Rust code | `dreamvm lint` |

## Initialize and inspect configuration (`dreamvm init`, `dreamvm config`)

`dreamvm init` inspects an existing Mix, Phoenix, Gleam, rebar3, or Cargo
directory, writes a starter `dream.toml`, materializes `.cargo/config.toml` SDK
patches when a Cargo manifest is present so `rust-analyzer` and `cargo check`
work immediately, and adds `/dream.local.toml` to `.gitignore`. It refuses to
overwrite an existing `dream.toml` unless `--force` is passed.

```console
$ dreamvm init
$ dreamvm config check
$ dreamvm config effective --profile prod --json
```

`dreamvm config check` validates `dream.toml` and recognized environment
variables without starting the VM. `dreamvm config effective` prints every
resolved setting alongside its winning provenance source (`cli`, `env:...`,
`runtime-file`, `local:dream.local.toml`, `target:...`, `profile:...`,
`base:dream.toml`, or `default`). Pass `--locked` to omit `dream.local.toml`,
matching `dreamvm build` and CI evaluation. Both commands choose the file the
same way as `dreamvm build`: `--manifest FILE` (or its alias `--config FILE`),
then `DREAMVM_CONFIG`, then the nearest `dreamvm.toml` from the current
directory up to the repository root. See the
[unified configuration reference](configuration.md) for every field and
precedence rule.

## Create a project

`dreamvm new --native` creates a small library that uses DREAM's Rust process
model without the BEAM bytecode engine. The starter includes a typed request
and reply, a native service, and a `dreamvm-test` integration test.

```console
$ dreamvm new --native sample-service
$ cd sample-service
$ cargo test
```

The destination must not already exist. Its directory name becomes the Cargo
package name; use `--name NAME` when they should differ.

DREAM's crates are not published yet, so the generated `.dreamvm/source`
directory contains the exact SDK sources bundled with the `dreamvm` executable.
The Cargo manifest uses only paths inside the generated project. Keep that
directory with the project and treat it as generated code.

Use `--erlang`, `--elixir`, or `--gleam` when the application will keep BEAM
code beside its Rust service:

```console
$ dreamvm new --elixir sample-service
$ cd sample-service
$ dreamvm build --output build/sample-service
$ ./build/sample-service elixir -e 'IO.inspect(SampleService.run())'
{:count, 42}
```

The Erlang starter is an ordinary rebar3 project, the Elixir starter is an
ordinary Mix project, and the Gleam starter is an ordinary Gleam project. Each
includes a small typed Rust service, pre-configured `.cargo/config.toml` SDK
patches so `cargo check` and `cargo test` work directly inside `native/service`,
and a unified `dream.toml` manifest. The assembled executable contains the
application, native service, and selected runtime. Choose the language
explicitly so the generated source tree follows that ecosystem's normal
conventions.

## Develop with hot reload (`dreamvm dev`)

`dreamvm dev` watches BEAM, Gleam, configuration, dependency, and Rust source
files together and applies changes without losing live sockets or shell state.
It is compiled only into non-release development builds; invoking `dreamvm dev`
on a `--release` production executable exits with status `2`.

```console
$ dreamvm dev
$ dreamvm dev --port 4000 --force-build
$ dreamvm dev --once path/to/project
```

| Option | Purpose |
| ------ | ------- |
| `PATH` | Project root containing `mix.exs`, `gleam.toml`, `rebar.config`, `dream.toml`, or a Rust binary `Cargo.toml`. Defaults to the current directory. |
| `--port PORT` | Set `PORT` for the supervised web or application server. |
| `--no-overlay` | Disable the loopback browser error overlay HTTP endpoint. |
| `--overlay-port PORT` | Bind the browser error overlay on a specific `127.0.0.1` port (`0` picks an ephemeral port). |
| `--open` | Open the application URL in the system browser once ready. |
| `--force-build` | Force source compilation for `RustlerPrecompiled` dependencies in the current session. |
| `--once` | Detect project topology, prebuild leaf Rust crates, verify dev hooks, and exit. |

Trailing arguments after `--` are passed to the outer runner (for example,
`dreamvm dev -- phx.server`). See
[Interactive development and hot reload](../guides/dev-workflow-and-hot-reload.md)
and the [dev reload contract](rust-sdk/dev-reload.md) for layout-hash state
survival, 3-rung `config/*.exs` reloading, and `dreamvm:code_info/0,1`.

## Run a BEAM function

`dreamvm run` loads a `.beam` file or resolves a module on the code path, calls
one exported function, and prints its return value using Erlang term syntax.
With an OTP runtime it boots OTP as `erl -noshell` does and calls the function
where `erl -run` and `-eval` would: in `init`'s boot process, after the boot
script, with the registered `user` process as its group leader. Ordinary I/O
requests and spawned children use the same kernel I/O servers.

A headless OTP boot initializes the standard-error encoding through the ordinary
`io` request path before user startup completes. Native-only I/O bootstrap does
not require the OTP `io` module.

```console
$ dreamvm run factorial.beam factorial:fact/1 20
2432902008176640000
```

The function name uses `module:function/arity` syntax. Arguments may be
integers, atoms, lists, or tuples:

```console
$ dreamvm run example.beam example:handle/1 '{ok,[1,2,3]}'
```

Use `--pa DIR` to prepend an `ebin` directory to the code path and `--pz DIR`
to append one, as `erl -pa` and `-pz` do: modules the function calls load from
them on first use. Both options may be repeated, and the first `--pa` directory
given comes first. A directory with modules named like OTP's belongs on `--pz`,
so it cannot shadow the modules OTP boots. `ERL_LIBS` and `[project] code_paths` in
[`dream.toml`](configuration.md) can also supply code paths. Like `daemon`,
`run` reads `dream.toml` from the current directory when `--config` is omitted;
pass `--config FILE` to name another one.

```console
$ dreamvm run --pa _build/prod/lib/my_app/ebin my_app my_app:main/0
```

`run` is intended for a bounded call. Use `daemon` when the application needs
a persistent node or OTP application lifecycle.

If the called function calls `erlang:halt/0` or `erlang:halt/1`, `run` exits
with the requested status instead of printing a return value. For example,
`halt(0)` exits successfully and `halt(17)` exits with status 17. Output written
before the halt is preserved.

If the called function raises an exception, `run` prints its class, Erlang
reason, and stacktrace to stderr and exits with status 1. An ordinary
`exit(17)` is an exception, not a request to exit the host with status 17.

## Start a node

`dreamvm daemon` starts the VM, loads its runtime and configuration, starts the
requested OTP applications, and serves until it receives a shutdown signal.

```console
$ dreamvm daemon --name api@127.0.0.1 --cookie local-dev --start my_app
```

Common options include:

| Option | Purpose |
| ------ | ------- |
| `--config FILE` | Read DREAM configuration. If omitted, `dream.toml` in the current directory is used when present. |
| `--name NODE` | Start a distributed node named `name@host`. |
| `--cookie COOKIE` | Set the distribution cookie, including an explicitly empty value. |
| `--beam-env inherit\|empty` | Choose whether BEAM code inherits host variables. Empty mode supplies a private tool `PATH`; either mode supplies a private `HOME` when none is set. |
| `--beam-env-set NAME=VALUE` | Set one variable in the BEAM environment. An explicit `PATH` follows DREAM's private tool directory. Repeat as needed. |
| `--release-root DIR` | Launch from an OTP release tree, including its boot script, code, config, cookie, node defaults, and release environment. |
| `--vm-args FILE` | Read an OTP `vm.args` file. |
| `--sys-config FILE` | Read an OTP `sys.config` file. Repeat for last-file-wins overrides. |
| `--boot FILE` | Run an OTP boot script. |
| `--boot-var VAR VALUE` | Bind a variable used by a boot script. |
| `--start APP` | Start an OTP application. Repeat as needed. |
| `--epmd-mode auto\|embedded\|external` | Choose how EPMD is provided. |
| `--healthz-addr HOST:PORT` | Serve `/healthz` and `/readyz` HTTP probes. |
| `--slice-reductions VALUE` | Set scheduler preemption slice reductions (`>= 1`) or `cooperative` (accepted on `daemon`, `erl`, and `run`; language tools such as `elixir` and `mix` inherit `[vm] slice_reductions` from `dream.toml` or `DREAM_SLICE_REDUCTIONS`). |
| `--check` | Parse configuration and application metadata without starting the node. |

The full command also covers release discovery, code paths, distribution
ports, logging, crashdumps, and shell startup. See `dreamvm daemon --help` and
the [unified `dream.toml` configuration reference](configuration.md).

A named noninteractive daemon without `--boot` opens distribution before
starting applications, so application startup can synchronize with peers. A
boot script that starts kernel publishes distribution through the original
supervised `net_kernel` child's startup request.

A node name and its name domain have to agree. Short names cannot carry a
dotted host, so `-sname n@127.0.0.1` is refused at startup with `Can't set short
node name!` and exit status 1, the same way Erlang refuses it. Use `-name` for a
dotted host.
A host without a dot is valid under either domain. A name supplied without
choosing a domain (`[node] name` in `dream.toml`, or `DREAM_NODE`) takes its domain
from the name itself, so a dotted host there selects long names rather than
being refused. `dreamvm daemon --name` always selects long names, which accept
both.

Arguments after `--` use the usual Erlang runtime spelling. This lets a
release wrapper pass its existing VM arguments without translating them:

```console
$ dreamvm daemon -- -name api@127.0.0.1 -setcookie local-dev \
    -config releases/0.1.0/sys
```

`+A N` sets the async I/O worker count from 1 through 1024. Without `+A`,
`ERL_THREAD_POOL_SIZE` supplies the count, including a value set by `-env`;
otherwise the default is one, as on Erlang/OTP. An explicit out-of-range
`+A` fails startup, while the environment setting is clamped to that range.
`erlang:system_info(thread_pool_size)` reports the workers in the runtime that
serves the VM. A synchronously driven embedded VM with no async runtime raises
`error:notsup` for that query.

A `-pa` flag adds each of its directories to the front of the code path in
turn, as `erl -pa` does, so a later directory takes precedence over an earlier
one, within a flag and across flags: `-pa a b -pa c` gives `c`, `b`, `a`.
Inline `-pa` flags precede those from `--vm-args`; `-pz` directories remain in
source order at the end of the path. `dreamvm run --pa` instead keeps the order
the directories are given in.

After readiness, `SIGTERM` and `SIGINT` begin a graceful shutdown. All scheduler
homes continue application cleanup, including processes and timers created
before the final `+S` topology is wired. Before
readiness, `SIGTERM` cancels boot immediately. A second signal during shutdown
terminates the process immediately. See the [deployment guide](operations/deployment.md)
for the complete process contract.

## Use Erlang and Elixir tools

On cold cache misses, Erlang and Elixir startup prepares core boot modules in
parallel, and standard non-distributed runs automatically persist a private
(`0700`) prevalidated boot snapshot under
`$XDG_CACHE_HOME/dreamvm/boot-cache/u<uid>/` (falling back to
`$HOME/.cache/dreamvm/boot-cache/u<uid>/`, bounded to 8 `.snap` files). Repeat
single-expression `dreamvm elixir -e` commands whose AST compiles cleanly
without compile-time side effects or warnings also reuse a private
content-addressed `.beam` cache under `eval-cache/u<uid>/` (bounded to 128
entries). Set `DREAM_NO_BOOT_CACHE=1` or `DREAM_NO_EVAL_CACHE=1` to bypass
either cache. Library modules used only by your expression retain ordinary
loading on demand.

The language-tool commands run the modules included in the selected DREAM
runtime. They do not shell out to a separately installed Erlang or Elixir
runtime.

```console
$ dreamvm erl
1> lists:sum([1, 2, 3]).
6

$ dreamvm elixir -e 'IO.puts(Enum.sum([1, 2, 3]))'
6

$ dreamvm mix test

$ dreamvm iex -S mix
```

Mix accepts `-h` or `--help` for its top-level help and `-v` or `--version`
for version information. Task-specific options follow the task name. Use
`dreamvm mix help TASK` for one task, or `dreamvm mix help --search PATTERN`,
`--names`, or `--aliases` to explore the available tasks and project aliases.
The familiar `elixir -S mix` and `iex -S mix` forms use the same bundled Mix
entry point. They do not need a separate `mix` script beside the executable.

The available commands are:

| Family | Commands |
| ------ | -------- |
| Erlang | `erl`, `erlc`, `escript`, `ct_run`, `dialyzer`, `typer` |
| Elixir | `elixir`, `elixirc`, `iex`, `mix` |

Each command accepts the options of the corresponding language tool where
DREAM supports the underlying behavior. Its `--help` output describes the
supported surface and calls out known gaps. Exit status, standard output, and
standard error follow the language tool when they are part of its command-line
contract.

That includes a standard output whose reader has gone away, as in
`dreamvm erl -noshell -eval '...' | head -1`. As in `erl`, the first write that
fails with `epipe` stops the `user` I/O server: the logger reports
`Writer crashed (epipe)` on stderr, the pending `io:format/1` raises
`terminated`, and later writes to `user` raise `badarg`. If the failure is not
caught, an `-eval` halts the boot with status 1 and prints
`Runtime terminating during boot (...)`, even when standard error is closed
too. Logger lines emitted while that halt is in progress race the halt in both
runtimes and may not appear.

The Erlang launcher accepts `-configfd FD [FD ...]` for supervisors and
container entry points that pass application configuration through inherited
descriptors. DREAM reads each descriptor to EOF, closes it, and keeps the
parsed value available if the VM restarts. Multiple `-config` and `-configfd`
sources retain their command-line order, so the last value for an application
key wins just as it does on OTP. This descriptor form is available on Unix.

The launcher also reads Erlang's standard flag environment variables. Flags
are applied as `ERL_AFLAGS`, the command line, `ERL_FLAGS`, then `ERL_ZFLAGS`.
You can use `-args_file` in any of those sources. If more than one source uses
`-extra`, their plain arguments keep that same order. Unsupported options still
produce an error when they come from an environment variable; they are not
silently skipped.

Argument queries through `init:get_argument/1`, `init:get_arguments/0`, and
`init:get_plain_arguments/0` use the original init process mailbox. Suspending
init delays the reply; removing its registered name still permits raw requests
to that retained PID. Plain arguments returned by the public API are strings.
Rust embeddings without a registered init process read their canonical launch
arguments directly, including when no launch metadata was supplied.

On Unix, `dreamvm erl -epmd 'COMMAND' -name NAME` uses `COMMAND` to start an
external EPMD before the VM starts. This is useful for an OTP-compatible custom
launcher or wrapper; most applications should use `--epmd-mode` instead. The
custom command runs only for a named node, and `-start_epmd false` suppresses
it while keeping `-start_epmd` visible through `init:get_argument(start_epmd)`.
If the command does not leave an EPMD listening, node startup fails rather
than silently falling back to DREAM's embedded daemon.

`dreamvm erl -no_epmd -proto_dist PROTOCOL` starts an unnamed VM without
starting or contacting EPMD, and keeps both arguments available through
`init:get_arguments/0`. This is useful for code that only conditionally starts
distribution. DREAM's native distribution still relies on EPMD, so a later
`net_kernel:start` reports a supervisor startup failure containing
`nodistribution`, and a statically named node fails with a clear
alternative-carrier diagnostic.

Without `-no_epmd`, an unnamed `dreamvm erl` VM may start distribution later
with `net_kernel:start/1,2`. This works with the scheduler count selected by
`+S`; no listener, peer, or EPMD resource is acquired before the request. The
call returns only after the listener and every scheduler's distribution worker
are ready. The same VM can stop that on-demand node and start a fresh
distribution incarnation later:

```erlang
{ok, Supervisor} = net_kernel:start([worker, shortnames]),
Supervisor = whereis(net_sup),
true = is_pid(whereis(net_kernel)),
true = is_alive(),
ok = net_kernel:stop(),
nonode@nohost = node(),
{ok, _NewPid} = net_kernel:start([worker, shortnames]).
```

`net_kernel:stop/0` closes peers, reports node-down events, releases the
listener and EPMD registration, removes the native `net_kernel` process, and
resets `node()`, `is_alive()`, `nodes()`, and the node creation before it
returns. An admitted connection query that is still pending completes with
`false` during shutdown. Pending distributed spawns that have not reached the
connection complete with their original `noconnection` reply, including
requests still waiting for their scheduler owner. It returns `{error, not_found}` when no
on-demand node is running.
A node started with `-name` or `-sname` has a process-level owner, so trying to
stop it from BEAM code returns `{error, not_allowed}`.

`dreamvm erl -sname CHILD -master MASTER` starts an OTP-compatible master
child. During boot its local `file_server_2` and `user` processes relay file
operations and I/O through `MASTER`, so the master must be reachable with the
same cookie. `-master` requires `-name` or `-sname`. The early boot path
supports default EPMD discovery and `ERL_DIST_PORT`; a custom BEAM
`epmd_module` is not available unless `ERL_DIST_PORT` bypasses its callbacks.

Kernel startup options use the final merged application environment. For
example, a configuration file can bound optional peer discovery:

```erlang
[{kernel, [{sync_nodes_optional, ['worker@host']},
           {sync_nodes_timeout, 2000}]}].
```

Later configuration files and command-line `-kernel` values replace earlier
values, including empty node lists and `infinity`. Without a timeout,
synchronization is disabled and node lists are not validated. Explicit
`infinity` waits for every mandatory and optional peer. With a finite timeout,
missing optional peers permit startup; missing mandatory peers fail kernel
startup. These values are consumed by the original OTP `kernel_config`
process, including malformed-list errors and the linked timer worker's
`timeout_value` failure for budgets above `4294967295` milliseconds. That
worker failure does not complete the trapping synchronization process.
A bare daemon with a configured timeout starts the kernel application before
publishing readiness.

`kernel.epmd_module` can select a registrar from a configuration file or
command-line application environment. Its effective value must be an atom;
specifying it together with the init argument `-epmd_module` is an error when
startup consumes it. An unnamed boot leaves these values inert until a later
`net_kernel:start/1,2`. That call reads the current application environment,
including `application:set_env` changes, and returns OTP's structured
supervisor startup failure before native publication if validation fails.

On-demand native transport supports the default `erl_epmd` registrar. A
custom registrar starts under the actual distribution supervisor, but its
transport child refuses startup with `nodistribution`; it does not fall back
to default EPMD. Custom `register_node/3` callbacks need the original child
execution context. Initial named custom selection also retains the early
`-master` and initial `pg` callback restrictions unless `ERL_DIST_PORT`
bypasses those callbacks.

On Unix, `dreamvm erl -man lists` opens an installed OTP manual page through
the operating system's `man` command. DREAM points `MANPATH` at the `man/`
directory beside its installation; it does not look through a source checkout
or borrow documentation from another Erlang installation. This command needs
the host `man` viewer and a matching manual-page tree on disk. Those files are
optional installation documentation and are not part of the embedded runtime
archive.

To compile the modules selected by an ordinary `Emakefile`, use the Erlang
launcher directly:

```console
$ dreamvm erl -make
Recompile: src/example
```

This is OTP's batch make mode: it recompiles changed modules with the bundled
compiler and exits. Arguments after `-make` are ignored.

For an explicit file list, use the compiler batch mode:

```console
$ dreamvm erl -compile src/example.erl
```

`-S` runs one terminal MFA and passes every remaining token as a list of
strings. For example, `dreamvm erl -S project_tool main check --verbose` calls
`project_tool:main(["check", "--verbose"])` with no interactive shell.

Local interactive `dreamvm erl` and `dreamvm iex` sessions run OTP's `user_drv`,
`group`, and line editor over native `prim_tty`, supporting the Ctrl-C BREAK
menu, `SIGWINCH` terminal resize, and `SIGTSTP`/`SIGCONT` job control. `-noshell`,
`-noinput`, `run`, and `escript` use the same stack without a terminal, and
an explicit `-user` option replaces the `user` server.

Erlang and IEx shells may act as either side of a remote shell connection:
DREAM works as a target for stock `erl -name client@host -remsh dreamvm@host`
as well as a client. Omitting `-name` or `-sname` on the client lets the target
assign a hidden dynamic node name during the distribution handshake (matching
OTP 23+):

```console
$ dreamvm erl --cookie local-dev -- -remsh api@127.0.0.1

$ dreamvm iex --name console@127.0.0.1 --cookie local-dev \
    --remsh api@127.0.0.1
```

On Unix, Elixir and IEx can also run behind an OTP-compatible detached pipe:

```console
$ dreamvm iex --pipe-to ./run/pipe ./run/log
```

The command returns after the VM, FIFO pair, and first rotating
`erlang.log.N` file are ready. Clients that speak OTP's pipe protocol can
attach to the FIFO directory; input and terminal-size changes reach the PTY,
while output is streamed to the client and written to the logs. Logs default
to five generations and 100,000 bytes each. Set `RUN_ERL_LOG_GENERATIONS` or
`RUN_ERL_LOG_MAXSIZE` to change those bounds. The FIFO entries disappear when
the VM exits. The assembled executable supervises itself, so this mode does
not require host Erlang or Elixir programs. Other platforms report the
unsupported launcher option clearly.

### Compatibility command names

`dreamvm link` creates entries such as `erl` and `mix` for scripts and build
tools that expect the traditional command names. Unix uses relative symbolic
links to the DREAM executable. Other platforms create suffixed executable
entries such as `erl.exe`, using hard links when possible and copies otherwise.

```console
$ dreamvm link ./bin
$ PATH="$PWD/bin:$PATH" erl -version
```

Use `--list` to preview the entries. `--force` replaces stale entries only when
DREAM can verify that it created them; unrelated files are never overwritten.

### Bare runtime flags

`dreamvm` also accepts an Erlang runtime command line directly, with no
subcommand word. Any first argument beginning with `-` or `+`, apart from
`--help`/`-h` and `--version`/`-V`, runs as though it had been written
`dreamvm erl ...`:

```console
$ dreamvm -noshell -eval 'io:format("~p~n", [node()]), halt().'
```

This is required for compatibility. When OTP starts a peer, slave, or Common
Test node it resolves the program to run from `progname`, then appends runtime
flags with no subcommand word, so a launcher that answered those with a usage
error could never host a child node.

The runtime defaults to `+C multi_time_warp`. Use `+C no_time_warp` or
`+C single_time_warp` to choose a different clock policy at startup. Each VM
owns its clock policy; starting another VM does not change it. Monotonic time,
system time, and the published time offset come from the same clock. As on a
64-bit OTP node, Erlang monotonic time starts at
`erlang:system_info(start_time)`, `-576460752000000000` nanoseconds, and an
absolute timer may be set anywhere up to `erlang:system_info(end_time)`. Startup
reports an error if the host clock cannot be qualified.

The consequence is that an unrecognised flag starts a VM instead of failing.
`dreamvm -v` opens an interactive shell that waits on standard input, where a
usage error would have exited immediately, and `dreamvm -eval '...'` evaluates
whatever it is given. Pass an explicit subcommand when the arguments come from
somewhere you do not control. A first argument that is not a flag is still read
as a subcommand name.

## Assemble an executable

`dreamvm build` reads `dream.toml`, compiles configured BEAM projects and
auto-discovered Cargo crates, and writes one self-contained executable linked
against `dreamvm-runner`.

```console
$ dreamvm build
$ dreamvm build --locked --profile prod
$ ./dreamvm daemon --start my_app
```

`Cargo.toml` and `Cargo.lock` own the Rust dependency graph, while `[rust]` in
`dream.toml` controls Cargo invocation (`manifest`, `packages`, `features`,
`default_features`, `cargo_profile`, `build_tool`, `rustflags`). The manifest
may include Mix, rebar3, and Gleam project producers (`[project] beam` or
`[[project.beam_projects]]`). Omitted rebar3 and Gleam tools use DREAM's pinned
content-addressed build cache; the first build imports a matching host
executable or downloads the checked official release, and later builds reuse
that verified object offline. Use `--target TRIPLE` for a configured Rust
target, `--profile NAME` for a `[profiles.<NAME>]` overlay, `--codegen`
(`jit`, `aot`, `aot-only`, `aot-closed`) to emit and link native `.text` `.o`
objects (`aot-only` omits Cranelift from the final executable, and `aot-closed`
enables direct cross-module `call` relocations and pure leaf inlining),
`--shake` (`none`, `modules`, `deep`, paired with `[build] keep_modules` in
`dream.toml`) to prune unreachable `.beam` modules and strip non-runtime debug
chunks and unused literals, `--output FILE` to choose the destination, `--verify-specs` to run static
cross-module spec and behaviour verification over built BEAM applications
before packing, `--locked` to enforce committed `Cargo.lock` and BEAM
lockfiles, `--snapshot` to embed a pre-warmed `.rodata` boot snapshot, or
`--eject DIR` to keep the generated Rust binary crate for inspection. Release
builds enable ThinLTO (`lto = "thin"`) by default. When `[rust]
companion_modules` is set in `dream.toml`, `dreamvm build` synthesizes and
packs matching companion `.beam` discovery stubs for linked `#[bif]` exports.

See [Application assembly](../guides/assembly.md) and the
[unified configuration reference](configuration.md) for the manifest schema,
runtime profiles, Cargo feature presets, and deployment workflow.

## Inspect and diagnose

### Inspect a BEAM file

```console
$ dreamvm inspect chunks example.beam
$ dreamvm inspect atoms example.beam
$ dreamvm inspect ir example.beam example:handle/1
```

`chunks` summarizes the file's IFF chunks, `atoms` prints its atom table, and
`ir` lowers one function and prints DREAM's instruction representation.

### Inspect linked Rustler compatibility

```console
$ dreamvm inspect rustler-compatibility
$ dreamvm inspect rustler-compatibility --json
```

Run this read-only command on an assembled application to correlate its
`rustler_shim = true` manifest entries with the Rustler modules, NIF MFAs,
schedules, fixed report-only costs, and automatic resource callback flags
linked into that exact executable. It also carries the supported profile
summary, current caveats, permanent declines, and coverage gaps. It does not
call NIFs or certify an arbitrary dependency. See the
[Rustler compatibility report reference](rustler-compatibility-report.md)
for the JSON schema and how to read the limits.

### Check an installation

```console
$ dreamvm doctor
$ dreamvm doctor --json
$ dreamvm doctor --compat
$ dreamvm doctor --compat --json
```

`doctor` checks the embedded runtime, build provenance, EPMD, the distribution
cookie, and host services used by the VM. Pass `--json` to emit the health
check results as structured JSON. Add `--mise-toml mise.toml` when you
also want to check the source-development toolchain. An assembled executable
does not need `mise` or a separate `erl` at runtime. For assembled builds,
`doctor` verifies the exact OTP and Elixir archive digests recorded at build
time; a `minimal` build reports that it carries no runtime archives.

`doctor --compat` prints the build-embedded compatibility report: pinned OTP,
ERTS, Elixir, Gleam, `rebar3`, and Rust versions; active runtime capabilities
(`jit`, `aot`, `distribution`, `rustler`, `native_processes`, `c_openssl`,
`c_pcre2`, and `runtime_profile`); documented module and linked native BIF
counts; and explicit architectural boundaries (such as disabling C NIF and
`erl_ddll` shared-library `dlopen`, 61-bit small integers, and
implementation-defined map and ETS hash traversal order). Combine `--compat`
with `--json` for the machine-readable schema matching `dreamvm:compat_report/0`.

### Read or query a crashdump

```console
$ dreamvm crashdump erl_crash.dump | jq '.header.slogan'
$ dreamvm crashdump query --tier summary erl_crash.dump.cbor
$ dreamvm crashdump query --tier section --section incidents erl_crash.dump.cbor
```

`dreamvm crashdump <FILE>` reads DREAM's CBOR crashdump format or an OTP
`erl_crash.dump` text file and prints JSON. `dreamvm crashdump query` projects
DREAM CBOR snapshots at three progressive disclosure tiers (`summary`,
`section`, or `full`) with explicit truncation receipts. OTP text keeps the
`erly-crashdump` section model, so fields such as the slogan live below
`.header`; DREAM CBOR keeps DREAM's own schema. Atom-table values in the JSON
are the decoded identities: OTP's display quotes and escapes are removed, so
an atom written as `'X'` appears as `"X"`, not `"X'"`. See [Operator
observability](operations/observability.md) for dump configuration and diagnostic
workflows.

### Debug processes (`dreamvm debug`), export incidents (`dreamvm incident`), bisect commits (`dreamvm bisect`), and serve MCP triage (`dreamvm mcp`)

```console
$ dreamvm debug dap --pa _build/dev/lib/my_app/ebin
$ dreamvm debug dap --listen 127.0.0.1:4711
$ dreamvm debug replay counterexample.sim.cbor --pa _build/test/lib/my_app/ebin --step-cause
$ dreamvm debug lineage erl_crash.dump.cbor --json
$ dreamvm debug arm-context my_web:handle/2 --route "POST /checkout"
$ dreamvm incident export --dump erl_crash.dump.cbor --pa _build/prod/lib/my_app/ebin --out incident.sim.cbor
$ dreamvm bisect --scenario incident.sim.cbor --good v0.1.0 --bad HEAD
$ dreamvm mcp --stdio --dump erl_crash.dump.cbor --pa _build/prod/lib/my_app/ebin
```

`dreamvm debug dap` serves the Debug Adapter Protocol over stdio or loopback TCP
using per-actor copy-on-write `.beam` breakpoints, `ShadowRing` tail-call
frames, stitched polyglot stacktraces, and reverse stepping (`stepBack` and
`reverseContinue`) backed by periodic actor heap slice checkpoints.

`dreamvm debug replay` opens a `.sim.cbor` counterexample for deterministic
time-travel inspection (`--turn`, `--flight-seq`, `--step-back`, `--step-cause`,
and `--command`). `step-cause` jumps backward from a message receive turn to the
exact sender turn across schedulers and simulated nodes, while counterfactual
branch flags (`--branch-partition`, `--branch-drop-timers`, `--branch-permute`,
or scripted `branch heal`) fork the paused simulation at turn `N` and report
whether the invariant still fails without disturbing the paused state.
`dreamvm debug lineage` inspects the 16-slot `StateLineage` transition ring on a
CBOR crash snapshot or prints the live `dreamvm_debug:arm_lineage/2` and
`dreamvm_debug:lineage/1` calls for a process, and `dreamvm debug arm-context`
formats ingress `CausalToken` rules (`dreamvm_debug:arm_context/1,2`).

`dreamvm incident export` writes a deterministic `.sim.cbor` fixture after it
reproduces the selected incident from a zero-arity entry point. Pass `--pa`
with the directories containing the application's compiled `.beam` files.
Use `--module` and `--function` to supply a zero-arity entry if the dump cannot
identify one. The command reports an error if it cannot load the entry or
reproduce the incident. It minimizes the reproduced schedule by default.

`dreamvm bisect` binary-searches git commits between `--good` and `--bad`
against a fixed `.sim.cbor` scenario inside an isolated temporary git worktree.
Commits whose probe exits `125` (build failure) are skipped automatically, and
commits where the scenario input surface diverged (`126`) exit with status `2`
and report the divergence commit explicitly.

`dreamvm mcp` exposes DREAM's four-surface Model Context Protocol server
(`read_only` by default unless `--allow-mutating` is supplied), advertising
`capability`, `runtime_cost`, and `payload_class` on every verb alongside
`dreamvm://session/summary`.

### Run deterministic simulations (`dreamvm test --sim`)

```console
$ dreamvm test --sim --seeds 100 --nodes 3 --chaos net,vfs \
    --pa _build/test/lib/my_app/ebin --module my_sim --function run_suite
$ dreamvm test --sim --pa _build/test/lib/my_app/ebin --scenario counterexample.sim.cbor
```

`dreamvm test --sim` steps `1..=16` isolated simulated nodes on one OS thread
with `O(1)` virtual-clock timeout compression, shrinks failing fault and
interleaving schedules via `ddmin` and preemption coalescing into `.sim.cbor`
bundles, and verifies bit-identical replay digests with `--replay` or
`--scenario`.

### Verify BEAM specs and behaviours (`dreamvm check --specs`)

```console
$ dreamvm check --specs
$ dreamvm check --specs --stamp --json path/to/ebin
```

`dreamvm check --specs` walks compiled `.beam` artifacts under project build
directories (or explicit `.beam` paths and `--manifest-path FILE`), skipping
`.git`, `.dreamvm`, `target`, and `node_modules` subdirectories, validates
exported `-spec` / `@spec` annotations and `-behaviour` / `@behaviour`
callback compatibility across modules, reports structured diagnostics or JSON
(`--json`), and optionally stamps verified clean `.beam` files with
`-dreamvm_spec_verified(true)` (`--stamp`).

### Inspect live processes and native memory (`dreamvm top`)

```console
$ dreamvm top --node api@127.0.0.1 --cookie local-dev --sort memory --limit 25
$ dreamvm top --grains --node api@127.0.0.1 --cookie local-dev
$ dreamvm top --native --sort mailbox --json --dump erl_crash.dump.cbor
```

`dreamvm top` renders scheduler run queues, combined VM and tracked native
heap memory totals, and process rows sorted by `reductions`,
`memory`, or `mailbox`. Pass `--native` to restrict rows to native Rust
processes, `--grains` on a live local or `--node` VM to inspect virtual-actor
(`dreamvm::grain` and `:dreamvm_grain`) residency, forwarder stubs, activation
and passivation totals, fast-lane binary snapshot vs. portable ETF restore counts,
active durable reminders, `StaleEpoch` and
quorum-lease kills, and hot grains (offline `--dump` files do not carry grain
host counters), `--node` (with `--cookie`, `--epmd-address`, and `--name`) to
query a live distributed node over Erlang distribution RPC, or `--dump FILE` to
project an offline CBOR snapshot.

### Check native Rust code

```console
$ dreamvm lint crates/my_native_service
$ dreamvm lint --deny-lints crates/my_native_service
$ dreamvm lint --explain DVM-L001
```

By default, lints are advisory. `--deny-lints` makes findings fail the command,
which is useful in CI. `--list` prints the catalog and `--advisory` enables
allow-by-default checks.

## Probe a cluster

`dreamvm cluster` creates a transient hidden node and connects to one or more
peers over Erlang distribution. It does not need a local DREAM daemon.

| Command | Result |
| ------- | ------ |
| `cluster ping PEER` | Print `pong` or `pang`. |
| `cluster nodes PEER` | List nodes visible from the probe connection. |
| `cluster status PEER` | Report connected nodes, hidden nodes, and uptime. |
| `cluster app-status APP PEER` | Report whether an OTP application is running, loaded, or absent. |
| `cluster rpc NODE MODULE FUNCTION` | Make an `rpc:call` and print the returned term. |
| `cluster global-converge N1 N2` | Check global-name convergence between two nodes. |

Probes accept `--name`, `--cookie`, and `--epmd-address`. RPC arguments use
repeatable `--arg TERM` options and currently accept integers, quoted strings,
and atoms. The `MODULE` and `FUNCTION` names must each fit OTP's 255-character
atom limit; invalid names fail as argument errors before DREAM connects.

Reserve a dedicated `--global-name` exclusively for `cluster global-converge`.
Before cleanup calls `global:unregister_name/1`, DREAM rechecks
`global:whereis_name/1` on the registering peer to avoid removing a replacement
already visible at lookup (OTP `global` does not offer atomic
compare-and-unregister across concurrent `global:re_register_name/2` calls). On
convergence, it prints `converged` on stdout and exits `0`. When completed
cross-node observations disagree, it prints `divergent` on stdout and exits `1`.
When the probe cannot complete a valid comparison (for example,
`global:register_name/2` returns `no`, an RPC or transport call fails, or
cleanup fails), it prints nothing on stdout, writes the diagnostic to stderr,
and exits `1`.

```console
$ dreamvm cluster ping api@127.0.0.1 --cookie local-dev
pong

$ dreamvm cluster rpc api@127.0.0.1 erlang system_info \
    --arg schedulers_online --cookie local-dev
```

## Exit status

Argument parsing errors exit with status 2. Commands that mirror Erlang or
Elixir tools preserve their tool-specific status where supported; for example,
`dreamvm erl` exits with status 1 when the VM refuses an emulator `+` flag such
as `+P 1000` or `+t 8191`, as `erl` does. The main
DREAM commands use these additional conventions:

| Command | Status | Meaning |
| ------- | ------ | ------- |
| `run` | 0 | The function returned successfully. |
| `run` | 1 | The function raised an exception or returned no result. |
| `run` | 3 | DREAM could not load the module or export. |
| `run` | 4 | DREAM encountered an internal fault. |
| `cluster ping` | 0 / 1 | The peer answered / could not be reached. |
| `cluster global-converge` | 0 / 1 | Printed `converged` / printed `divergent` or failed as unavailable on stderr. |
| `crashdump` | 0 | The dump was decoded and printed. |
| `crashdump` | 2 | The file could not be read. |
| `crashdump` | 3 | The dump format or schema was invalid. |
