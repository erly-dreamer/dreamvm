# Unified `dreamvm.toml` configuration reference

Use `dreamvm.toml` to choose what goes into your executable and how the VM
runs it. If a setting surprises you, `dreamvm config effective` shows its value
and the file, flag, or environment variable that supplied it.

- [Create a manifest](#quick-start) or [inspect the effective settings](#inspection-commands)
- [Find which setting wins](#precedence-ladder)
- Look up [VM and heap limits](#vm-and-limits), [node settings](#node-and-nodetls), or [other configuration keys](#schema-sections)
- [Choose Cargo features](#composable-cargo-features-and-presets) or [look up an environment variable](#recognized-environment-variables)
- [Check validation rules](#validation-rules) or [read a complete manifest](#full-example)

## Quick start

Generate a starter `dreamvm.toml` in any existing Mix, Phoenix, Gleam, rebar3,
or Cargo repository, then inspect the resolved settings:

```console
$ dreamvm init
$ dreamvm config check
$ dreamvm config effective --profile prod
```

`dreamvm init` auto-detects your project layout, writes a commented
manifest, and adds `/dreamvm.local.toml`, `/.dreamvm/`, and `/build/` to
`.gitignore`. If it finds a Cargo project and the CLI includes bundled SDK
source, it also sets up SDK patches in `.cargo/config.toml`. A mixed Elixir
and Rust project can start with this manifest:

```toml
[project]
name = "my_app"
runtime = "elixir"
beam = { kind = "mix" }
start_apps = ["my_app"]

[build]
output = "build/my_app"

[profiles.prod]
node = { cookie_mode = "fail-if-missing" }
logging = { format = "json" }

[[test.sim]]
module = "my_sim"
function = "run_suite"
seeds = 50
nodes = 3
```

For a rebar3 application, set `runtime = "otp"` and
`beam = { kind = "rebar3" }` under `[project]`. This bundles the Erlang/OTP
libraries and uses rebar3 to compile your application.

Declare Rust dependencies in `Cargo.toml` and BEAM dependencies in `mix.exs`,
`gleam.toml`, or `rebar.config`. Use `config/*.exs` or `sys.config` for the
settings your OTP applications read once the VM starts.

For `vm.args` flag support levels and production tuning advice, see
[VM tuning](operations/vm-tuning.md).

<a id="precedence-ladder"></a>
## Discovery and precedence ladder

Name a base project manifest or an external runtime override explicitly with:

- **`--manifest FILE`** (alias `--manifest-path FILE`, or `DREAMVM_MANIFEST=FILE`):
  base project manifest (`dreamvm.toml`) on `run`, `dev`, `test`,
  `check`, `build`, `daemon`, `config check`, and `config effective`. Replaces
  automatic `dreamvm.toml` discovery.
- **`--config FILE`** (or `DREAMVM_CONFIG=FILE`): operator
  runtime override layered **over** `dreamvm.toml` across `run`, `dev`, `test`,
  `check`, `build`, `daemon`, `config check`, `config effective`, and the `erl`
  launcher. Supplying `--config` layers overrides on top of the discovered or
  `--manifest` base file without dropping `dreamvm.toml`.
- On `dreamvm check`, the config-only phase selector is `--only-config` so
  `--config FILE` always means a runtime override path.
- `dreamvm dev` also accepts an optional positional `PATH` for the project
  directory, plus `--profile NAME` and `--locked`. (`dreamvm doctor` checks the
  executable and host prerequisites and does not read a manifest; validate a
  specific file with `dreamvm config check --manifest FILE` or
  `dreamvm daemon --check --config FILE`.)

Workstation project commands (`run` in project mode, `dev`, `test`, `check`,
`build`, `config check`, `config effective`) resolve the base manifest from
`--manifest`, or walk upward from the current working directory for
`dreamvm.toml` (stopping at `.git`), and then layer `--config` / `DREAMVM_CONFIG`
on top. Relative paths inside `dreamvm.toml` resolve relative to the
directory containing `dreamvm.toml`. Production `dreamvm daemon`, single-MFA
`dreamvm run`, and the BEAM toolchain shims (`erl`, `iex`, `mix`, etc.) use
`--manifest` or `./dreamvm.toml` in the current directory (never walking upward)
as their base, then apply `--config` or `DREAMVM_CONFIG`. Unlocked
`dreamvm daemon` invocations apply `./dreamvm.local.toml` when present;
`dreamvm build` and `--locked` invocations ignore `dreamvm.local.toml`.

Every field resolves independently from highest to lowest priority:

| Priority | Source | Provenance tag in `dreamvm config effective` |
| --- | --- | --- |
| 1 | Command-line flags (`--schedulers`, `--log-level`, `--name`, `--codegen`, ...) | `cli` |
| 2 | Recognized environment variables (`DREAMVM_MAX_MEMORY`, `DREAMVM_LOG_LEVEL`, ...) | `env:<VAR>` |
| 3 | External operator runtime file (`--config <FILE>` or `DREAMVM_CONFIG=<FILE>`) | `runtime-file:<PATH>` |
| 4 | Local developer override `dreamvm.local.toml` (loaded in `dev`, `test`, `run`, and unlocked `daemon`; omitted by `dreamvm build` and `--locked`) | `local:dreamvm.local.toml` |
| 5 | Matching `[targets.<triple_or_family>]` in `dreamvm.toml` (exact triple precedes family alias) | `target:<KEY>` |
| 6 | Active `[profiles.<name>]` in `dreamvm.toml` (`--profile` > `DREAMVM_PROFILE` > subcommand default: `dev`, `test`, or `prod`) | `profile:<NAME>` |
| 7 | Base tables in `dreamvm.toml` (`--manifest <FILE>`, `DREAMVM_MANIFEST=<FILE>`, or discovered `dreamvm.toml`) | `base:dreamvm.toml` |
| 8 | Built-in VM defaults | `default` |

If an explicit file flag or `DREAMVM_CONFIG` names a missing path, DREAM
fails with exit status `2` rather than falling back silently. A field absent
from one source takes its value from the next source that sets it.

The logging level also accepts OTP's `kernel.logger_level` from `sys.config` as
a compatibility fallback below `dreamvm.toml` and above the built-in `"notice"`
default.

### OTP application configuration

A launch can name several `sys.config` sources. They are read in this order, and
for each application key the last source that sets it wins:

1. The release's `sys.config`: the file `RELEASE_SYS_CONFIG` names, else
   `releases/<vsn>/sys.config`.
2. `-config FILE` and `-configfd FD` flags, in the order they appear, those in
   `vm.args` first.
3. `--sys-config FILE` options, in order.

The release's file is read once, in the first place, even if a later source
names it again.

`-Application Key Value` flags, such as `-kernel logger_level info`, override
all of them.

A name without the `.config` suffix gets it: `-config app.prod` reads
`app.prod.config`. As in OTP, only a file named `sys.config` or a descriptor can
include other configuration files. Startup stops at the first source that is
missing or malformed.

Configuration can hold secrets, so DREAM reports a mistake by its position or
its kind, without the text. This covers syntax, includes, and the `kernel`
settings `logger`, `logger_level`, `logger_metadata` and `error_logger`. An
option that a logger handler or formatter module refuses itself, such as the
`type` of `logger_std_h`, is reported by OTP, which prints the value.

`-configfd` reads an inherited descriptor to its end and closes it, even when
reading fails. The VM gets the bytes from memory, never from a temporary file.
`dreamvm daemon --check` reads and validates the descriptor too. `dreamvm config
effective` never reads one, so its output leaves out what a descriptor would
set.

## Inspection commands

```console
$ dreamvm init
$ dreamvm config check
$ dreamvm config effective --profile prod --target aarch64-apple-ios
$ dreamvm config effective --locked --json
```

## Schema sections

### `[project]`

| Key | Type | Default | Description |
| --- | --- | --- | --- |
| `name` | string | unset | Application or service name. Also determines default `build/<name>` output path. |
| `runtime` | `"none" \| "minimal" \| "otp" \| "elixir"` | `"otp"` | Bundled runtime tier (`"none"` for Rust-only actor binaries). |
| `entry` | string | unset | Default entry point for zero-argument `dreamvm run`: a call of arity 0 or 1 such as `"my_app:main/0"`, or a Mix task such as `"mix phx.server"`. Only a call is embedded in an assembled executable; see [entry rules](dreamvm-cli.md#run-a-project-or-a-single-beam-function-dreamvm-run). |
| `beam` | table | unset | Single BEAM producer (`{ kind = "mix" \| "gleam" \| "rebar3", project?, manifest?, tool?, profile?, mix_env?, timeout_seconds? }`). Shorthand for a one-element `beam_projects`; a table may not set both. |
| `beam_projects` | array of tables | `[]` | Ordered multi-producer list (`[[project.beam_projects]]`). Across files, profiles, and targets, `beam` and `beam_projects` act as one setting: the highest-precedence table that sets either one supplies the whole producer list, and `beam_projects = []` there means no producers. |
| `applications` | array of tables | `[]` | Pre-built OTP application directories (`[[project.applications]]` with `name`, `path`, optional `version`). |
| `start_apps` | array of strings | `[]` | OTP applications started automatically via `application:ensure_all_started/1` in order after `.boot` finishes; any startup error stops daemon boot before readiness is published. An assembled daemon falls back to its embedded list when no configuration file or `--start` is supplied. |
| `code_paths` | array of paths | `[]` | Extra `ebin` directories, searched in this order. They act as `-pa` directories below the command line's own, so they come before bundled applications, OTP, and `ERL_LIBS`. With `-mode embedded`, an explicit `-path` replaces them, as it does `-pa`. |

For a Mix producer, `mix_env` selects the environment for `dreamvm build`.
The default is `"prod"`.

### `[rust]`

Controls how DREAM invokes Cargo. Putting `dependencies` inside `[rust]` is an
error; `Cargo.toml` and `Cargo.lock` own the Rust dependency graph.

| Key | Type | Default | Description |
| --- | --- | --- | --- |
| `manifest` | path | auto-discovered | Path to `Cargo.toml`. Build discovers `native/Cargo.toml`, `native/*/Cargo.toml`, root `Cargo.toml`, and `crates/*/Cargo.toml`, using Cargo membership for workspaces. |
| `bin` | string | unset | Cargo binary target name when a Rust workspace defines multiple binaries. |
| `packages` | array of strings | `[]` | Optional filter selecting specific Cargo workspace member libraries. |
| `features` | array of strings | `[]` | Passed to Cargo `--features`. |
| `default_features` | boolean | `true` | Passed as `--no-default-features` when `false`. |
| `cargo_profile` | string | `"release"` | Cargo build profile (`"release"` or custom `[profile.<name>]`). |
| `build_tool` | `"cargo" \| "zigbuild" \| "cross"` | `"cargo"` | Cargo driver used by `dreamvm build`. |
| `rustflags` | array of strings | `[]` | Extra compiler arguments, one per entry and never split on spaces (`panic = "abort"` is refused). |
| `companion_modules` | array of strings | unset | Which `#[bif]` modules get a companion `.beam` stub. See below. |

A companion stub lets `code:which/1` and the Elixir, Gleam, and Erlang build
tools find a module whose functions are written in Rust.

| `companion_modules` | `dreamvm mix`, `run`, `test`, and `dev` | `dreamvm build` |
| --- | --- | --- |
| unset | A stub for every public `#[bif]` module the compiled crates register | A stub for each public `#[bif]` module discovered in the Rust sources |
| `[]` | No stubs | No stubs |
| `["shop_native"]` | Only the listed modules; one that no compiled crate registers is an error | Only the listed modules, read from the Rust sources |

Build scans the Rust sources before compiling them, so a BIF behind an
inactive Cargo feature can appear in a stub. Set an explicit module list to
control which modules get stubs, or use `companion_modules = []` to opt out.
The Rust functions work without stubs. Rustler
modules already have an Elixir or Erlang module, so they get no stub unless
you list them. A stub never replaces a real module: a name that belongs to
Erlang/OTP or Elixir, or that the project or a Mix dependency defines, is an
error. For Mix that includes source files that are not compiled yet; a module
that only a macro creates is noticed once its `.beam` exists. Two Rust crates
that register functions in one module are an error with any setting.
With `[]`, a module written in both languages keeps its Elixir or Erlang
functions, except that a Rust function replaces the one with the same name and
arity.

### `[build]`

| Key | Type | Default | Description |
| --- | --- | --- | --- |
| `output` | path | `"build/<project.name>"` | Default output executable path for `dreamvm build` (overridden by `--output`). |
| `codegen` | `"jit" \| "aot" \| "aot-only" \| "aot-closed"` | `"jit"` | Native code generation mode (`"aot-only"` links static AOT objects without Cranelift or `memmap2`; `"aot-closed"` enables closed-world direct calls and disables hot code reload). |
| `snapshot` | boolean | `true` | Embed a validated boot image so the VM can reuse it at startup. |
| `shake` | `"none" \| "modules" \| "deep"` | `"none"` | Whole-program reachability tree-shaking mode. |
| `keep_modules` | array of strings | `[]` | Module patterns retained under `shake != "none"`, beyond what the applications' start callbacks, the `[project] entry` module, and `[project] start_apps` reach. Use it for modules reached only through runtime-built names. |
| `allocator` | `"jemalloc" \| "mimalloc" \| "system"` | `"jemalloc"` | Backing allocator installed in the assembled runner binary. |
| `runtime_features` | array of strings | `["server"]` | Feature preset or list of runtime features to link into the executable. Allocator features (`alloc-jemalloc`, `alloc-mimalloc`) are refused here; choose the allocator with `allocator`. With `codegen = "aot-only"`, the `server` preset is expanded without `jit`. |
| `target` | string | host triple | Default Rust target triple when `--target` is omitted. |

### `[toolchain]`

Optional filesystem runtime roots for non-embedded local development. Overridden
by `DREAMVM_OTP_ROOT` / `DREAMVM_ELIXIR_ROOT` and CLI flags.

| Key | Type | Default | Description |
| --- | --- | --- | --- |
| `otp_root` | path | auto-discovered | Explicit OTP installation root directory. |
| `elixir_root` | path | auto-discovered | Explicit Elixir installation root directory. |

### `[[test.sim]]`

Optional deterministic simulation scenarios executed automatically by
`dreamvm test --sim`. All keys except `module` are optional and overridden by
explicit CLI flags (`--seeds`, `--seed`, `--nodes`, `--schedulers`,
`--max-turns`, `--chaos`).

| Key | Type | Default | Description |
| --- | --- | --- | --- |
| `module` | string | required | Compiled BEAM module containing the simulation entry function. |
| `function` | string | `"sim_entry"` | Zero-arity entry function name inside `module`. |
| `seeds` | integer | CLI default | Number of deterministic seeds to execute. |
| `nodes` | `1..=16` | CLI default | Number of isolated simulated nodes stepped on one OS thread. |
| `schedulers` | integer | CLI default | Virtual schedulers per simulated node. |
| `max_turns` | integer | CLI default | Maximum scheduling turns per seed before reporting a stall. |
| `chaos` | array of strings or comma-separated string | unset | Fault domains to inject (for example `["net", "vfs"]` or `"net,vfs"`). |

### `[dev]`

| Key | Type | Default | Description |
| --- | --- | --- | --- |
| `error_overlay` | boolean | `true` | Loopback browser and terminal error overlay on failed saves. |
| `reload_config` | boolean | `true` | Live `config/*.exs` diffing without full VM restarts. |
| `reload_deps` | boolean | `true` | Background dependency fetch, compile, and live code-server mount. |
| `restart_on_layout_change` | boolean | `true` | Restart automatically when state layout changes incompatibly. |
| `strict_reload_types` | boolean | `false` | Block reload instead of warning on cross-module signature drift. |

### `[vm]` and `[limits]`

Duration fields accept integer seconds or unit-suffixed strings (`"500ms"`,
`"10s"`, `"2m"`, `"1h"`). Byte-size fields accept integer bytes or human unit
strings (`"64KiB"`, `"512MiB"`, `"2GiB"`, `"10MB"`). Both parsers strip
underscores from the numeric part before parsing (`"1_000ms"`, `"2_GiB"`).

- `[vm] async_threads`, `[limits] max_atoms`, and `[limits] max_ports` set the
  running VM's values when the launch has no `+A <N>`, `+t <N>`, or `+Q <N>`
  flag. `async_threads` and `max_ports` also take precedence over inherited
  `ERL_THREAD_POOL_SIZE` and `ERL_MAX_PORTS`.
- `dreamvm daemon` applies `[limits] default_max_heap_words` as the default
  `max_heap_size` for new processes. OTP's `+hmax` is unsupported as a DREAM
  launcher flag. Running code can change the default with
  `erlang:system_flag(max_heap_size, ...)`.
- The daemon takes its drain deadline from `--shutdown-time MS`, then the
  guest flag `-shutdown_time MS`, then an explicit `[vm] shutdown_timeout`.
  With all three unset, it waits indefinitely. `--shutdown-time 0` also waits
  indefinitely, while the guest flag `-shutdown_time 0` starts an immediate
  timer. The service manager sets the hard wall-clock stop timeout.

| Key | Type | Default | Description |
| --- | --- | --- | --- |
| `vm.schedulers` | `1..=1024` | logical CPUs | Normal scheduler thread count (`+S`). Sets total and starts all online; use `+S N:M` in `vm.args` when initial online count differs. |
| `vm.dirty_cpu_schedulers` | `1..=1024` | matches `schedulers` | Dirty CPU scheduler count reported to OTP tools (`+SDcpu`). DREAM has no separate dirty CPU scheduler pool. |
| `vm.dirty_io_schedulers` | `1..=1024` | `10` | Dirty I/O scheduler thread count (`+SDio`). |
| `vm.async_threads` | `1..=1024` | `4` for `dreamvm daemon` | Async worker count (`+A`). An `erl`-compatible launch defaults to `1`. |
| `vm.slice_reductions` | integer `>= 1` or `"cooperative"` | `4000` | Preemption reduction slice budget per scheduler turn (`"cooperative"` disables reduction preemption). |
| `vm.shutdown_timeout` | duration (`"10s"`, `"500ms"`) | `"10s"` in `config effective` | A positive configured value bounds the daemon drain when neither shutdown flag is set. Zero or an omitted setting leaves the drain unbounded. |
| `limits.max_memory` | byte size (`"2GiB"`, `"512MiB"`, or integer) | unlimited (`0`) | Hard origin-accounted memory ceiling across heaps, binaries, ETS, atoms, and code. |
| `limits.max_processes` | `1024..=134217727` | `1048576` | Process table limit (`+P`, rounded up to power of two except at maximum). |
| `limits.max_atoms` | `8192..=2147483647` | `1048576` | Atom table limit (`+t`). |
| `limits.max_ets_tables` | `1..=2147483647` | `65536` | ETS table limit (`+e`). |
| `limits.max_ports` | `1024..=134217727` | `65536` | Port table limit (`+Q`). |
| `limits.default_max_heap_words` | integer | `0` | `dreamvm daemon` applies this `max_heap_size` default to new processes. The unit is words, and `0` disables the limit. |

### `[node]` and `[node.tls]`

Configures Erlang distribution identity, cookies, EPMD discovery, cluster mesh
topology, and TLS/mTLS transport.

| Key | Type | Default | Description |
| --- | --- | --- | --- |
| `node.name` | string | absent (`nonode@nohost`) | Node name (`name@host` or short `name`), supporting `${VAR}` environment interpolation. Overridden by `DREAMVM_NODE`/`RELEASE_NODE`, and on `dreamvm daemon` by `--name NODE` (long names), `--sname NODE` (short names), or the Erlang spelling after `--` (`dreamvm daemon -- -sname NODE`). |
| `node.cookie` | string | absent (`$HOME/.erlang.cookie`) | Distribution cookie, supporting `${VAR}` interpolation. See [cookie precedence](#cookie-precedence) for what overrides it. |
| `node.cookie_file` | path | `$HOME/.erlang.cookie` | Explicit cookie file path, used when nothing above it in [cookie precedence](#cookie-precedence) sets a cookie. An unreadable file is an error. |
| `node.cookie_mode` | `"auto-mint" \| "warn-if-missing" \| "fail-if-missing"` | `"auto-mint"` | Policy when no cookie is configured and the cookie file is absent (see table below; snake_case aliases are also accepted). Overridden by `DREAMVM_COOKIE_MODE`. |
| `node.epmd_mode` | `"auto" \| "embedded" \| "external" \| "private" \| "none"` | `"auto"` | EPMD discovery mode (see table below). Overridden by `--epmd-mode` or `DREAMVM_EPMD_MODE`. |
| `node.epmd` | `"ip:port"` string | `"127.0.0.1:4369"` | Explicit EPMD socket address, parsed as a numeric `SocketAddr` (no DNS lookup; a bare host without port is rejected). Overridden by `--epmd-address`, `DREAMVM_EPMD_ADDRESS`, `DREAMVM_EPMD_PORT`, or `ERL_EPMD_ADDRESS`/`ERL_EPMD_PORT`. `ERL_EPMD_ADDRESS` is a comma-separated list: DREAM uses its first IPv4 or IPv6 address and rejects a list without one. |
| `node.transport` | `"tcp" \| "tls" \| "quic"` | `"tcp"` | `dreamvm daemon` listens on TCP, with TLS when credentials are configured. The manifest accepts `"quic"`. To open a QUIC listener, configure it through the [Rust `NamedVm` API](../guides/distribution/02-tls-quic-and-topologies.md#carry-distribution-over-quic). |
| `node.topology` | `"full-mesh" \| "hub-tier"` | `"full-mesh"` | Cluster connection topology (`hub-tier` keeps `O(N)` worker sockets; snake_case aliases are also accepted). |
| `node.seed_nodes` | array of `"name@host"` strings | `[]` | Peer nodes dialed on boot and reconnected on drop. The node's own name is ignored; order is preserved. |
| `node.net_ticktime` | duration | `"60s"` | Distribution net tick interval. |
| `node.port_range` | `[min, max]` (`[u16; 2]`) | ephemeral | Pins distribution listen ports (`min <= max`; set `[port, port]` for one deterministic port). |
| `node.tls.cert` | path (PEM) | absent | Node certificate chain (PEM). Overridden by `DREAMVM_TLS_CERT`. |
| `node.tls.key` | path (PEM) | absent | Node private key (PEM) matching `cert`. Overridden by `DREAMVM_TLS_KEY`. |
| `node.tls.ca` | path (PEM) | absent | CA bundle (PEM) used to verify peers. Overridden by `DREAMVM_TLS_CA`. |
| `node.tls.verify` | `"mutual" \| "server"` | `"mutual"` (when TLS configured) | TLS verification mode (see below). |

<a id="cookie-precedence"></a>
**Cookie precedence.** The first source that sets a cookie wins, for both
`erlang:get_cookie/0` and the distribution handshake:

| Order | Source | Empty value |
| --- | --- | --- |
| 1 | `--cookie` | The empty cookie (`''`) |
| 2 | `-setcookie` or `-nocookie` in the launch flags (`vm.args`, `ERL_*FLAGS`, or the command line) | `-setcookie ""` is the empty cookie (`''`) |
| 3 | `DREAMVM_COOKIE` | Selects `nocookie`, as `-nocookie` does |
| 4 | `ERL_COOKIE` | Ignored; the search continues |
| 5 | `[node] cookie` | The empty cookie (`''`) |
| 6 | `[node] cookie_file` | |
| 7 | `RELEASE_COOKIE`. `dreamvm erl` and the other `erl`-family commands read it only when they launch a release | Ignored; the search continues |
| 8 | The release's `releases/COOKIE` file | |
| 9 | `.erlang.cookie` in the `-home` directory (`$HOME` by default), then `$XDG_CONFIG_HOME/erlang/.erlang.cookie` (`$HOME/.config` when unset) | |

**Cookie modes (`[node] cookie_mode`):**

| Value | Behavior when no cookie source exists |
| --- | --- |
| `"auto-mint"` | Silently mint or reuse `$HOME/.erlang.cookie`. Default for local development. |
| `"warn-if-missing"` | Log a warning and use the empty authentication cookie; only peers with an empty cookie can connect. |
| `"fail-if-missing"` | Log an error and refuse to start. Recommended for production deployments. |

If other users can access the cookie file, a node named at startup refuses to
start under `"fail-if-missing"`; the other modes log a warning and use the
file's value. OTP's `auth` would refuse that file, so it receives the value as
`-setcookie`, which `init:get_arguments/0` then includes. A node started later
with `net_kernel:start/2` refuses such a file as OTP does.

For `dreamvm daemon --epmd-mode`, choose `auto`, `embedded`, `external`,
`private`, or `none`. The same values apply to `[node] epmd_mode`.

| Value | Behavior |
| --- | --- |
| `auto` | Reuse a reachable EPMD at the configured address, or try to start an embedded one. |
| `embedded` | Start EPMD in the VM on the configured port, listening on all interfaces in the address family (IPv4 or IPv6). |
| `external` | Use a separately managed EPMD at the configured address. |
| `private` | Start EPMD in the VM and bind only the configured address. Use a loopback address for host-local discovery. |
| `none` | Start with `-no_epmd` and skip EPMD registration and lookup. Use a fixed `ERL_DIST_PORT` when peers connect directly. |

**TLS verification (`[node.tls]`):** The `cert`, `key`, and `ca` keys are
all-or-nothing: supplying only a subset (or setting `verify` without all three)
is a parse error rather than a silent fallback to plaintext.

- `"mutual"` (default): both ends present and verify certificates (mTLS). DREAM
  validates the certificate chain and pins each peer certificate's CN/SAN
  identity to the node host claimed during the distribution handshake, so
  another certificate signed by the same CA cannot impersonate that node.
- `"server"`: the initiator verifies the acceptor's certificate and pins its
  CN/SAN identity to the target node host; the acceptor does not require a
  client certificate.

### `[logging]`

| Key | Type | Default | Description |
| --- | --- | --- | --- |
| `level` | string | `"notice"` | Initial threshold for OTP's primary logger, the VM-local Rust backend, and the default host subscriber. Legal values: `emergency`, `alert`, `critical`, `error`, `warning`, `notice`, `info`, `debug`, `all`, `none`. Overridden by `--log-level` and `DREAMVM_LOG_LEVEL`; `kernel.logger_level` in `sys.config` is a fallback below `dreamvm.toml`. Runtime `logger:set_primary_config/2` updates only the BEAM logger. |
| `format` | `"text" \| "json"` | `"text"` | Host subscriber output format (`"json"` emits one JSON object per event). Overridden by `DREAMVM_LOG_FORMAT`. |
| `ring_capacity` | `1..=1048576` | `1024` | Capacity of the in-memory recent-event ring buffer included in CBOR crashdumps. |
| `file` | path | stderr | Routes host logs to an append-or-create file (no ANSI). Overridden by `DREAMVM_LOG_FILE`. An unwritable path logs a warning and falls back to stderr instead of halting startup. |
| `rotate_bytes` | byte size | none | Maximum bytes per log file before rotation (`vm.log` -> `vm.log.1` -> ...). |
| `rotate_files` | positive integer | none | Maximum log files kept, counting the active file: `rotate_files = 3` keeps `vm.log`, `vm.log.1`, and `vm.log.2`, and each rotation deletes the oldest. Archives above a lowered limit are deleted when logging starts. |

**Log rotation policy:** `rotate_bytes` and `rotate_files` are all-or-nothing.
Both must be present and positive to enable rotation; supplying only one or a
zero value fails startup. Omitting both writes to a single unbounded file.

### `[observability]`

| Key | Type | Default | Description |
| --- | --- | --- | --- |
| `health_bind` | `"ip:port"` string | disabled | Enables the HTTP probe listener (`GET /healthz` returns `200` once bound; `GET /readyz` returns `503` during boot, `200` once `start_apps` and distribution readiness complete, and `503` again during shutdown). Parsed as a numeric `SocketAddr` (no DNS lookup). Overridden by `--healthz-addr` and `DREAMVM_HEALTH_BIND`. |
| `crashdump` | table (`[observability.crashdump]`) | enabled (`"both"`) | Crashdump settings (see below). |

<a id="crashdump-table"></a>
#### `[observability.crashdump]`

Controls crashdump generation on fatal VM faults and `SIGUSR1` live dumps:

| Key | Type | Default | Description |
| --- | --- | --- | --- |
| `enabled` | boolean | `true` | Whether a crashdump is written on a fatal fault (matches `erl`). |
| `format` | `"both" \| "cbor" \| "text"` | `"both"` | Output format(s). Overridden by `--crashdump-format` or `DREAMVM_CRASHDUMP_FORMAT`. |
| `path` | path | `erl_crash.dump` in working directory | Output path. Overridden by `ERL_CRASH_DUMP`. |
| `timeout` | duration in whole seconds | unset | Maximum dump write time; `0` turns crashdumps off. Overridden by `ERL_CRASH_DUMP_SECONDS`. |

Crashdump output filenames by `format`:

| Value | Files written |
| --- | --- |
| `"cbor"` | `<path>` (DREAM CBOR snapshot, queryable via `dreamvm inspect crashdump`). |
| `"text"` | `<path>` (OTP-compatible text syntax; honors custom filenames verbatim). |
| `"both"` | Both files side-by-side: `<path>` for OTP text and `<path>.cbor` for the DREAM CBOR snapshot. |

As in `erl`, the `ERL_CRASH_DUMP_BYTES` environment variable caps the OTP text
dump: a dump that would be larger is cut at that many bytes and ends with the
line `=abort:CRASH DUMP SIZE LIMIT REACHED`, which `crashdump_viewer` reports
as a size-limit truncation. `ERL_CRASH_DUMP_BYTES=0` writes no crashdump at
all. The CBOR dump is not affected by that variable. It has a fixed 64 MiB
budget instead: a larger dump is replaced by a summary that records how many
bytes it was over.

See [Operator observability](operations/observability.md#crashdumps) for `jq`
query examples and format details.

### `[profiles.<name>]` and `[targets.<triple_or_family>]`

Any `[profiles.<name>]` or `[targets.<key>]` overlay accepts the scoped tables
`project`, `rust`, `build`, `toolchain` (`otp_root`, `elixir_root`), `dev`,
`vm`, `limits`, `node`, `logging`, `observability`, and `test`. Supported
target family aliases are `ios`, `tvos`, `macos`, `linux-musl`, `linux`,
`windows`, and `unix`.

## Validation rules

Invalid configuration fails fast at parse/validation time (`dreamvm config check`,
`dreamvm check --only-config`, and `dreamvm daemon --check` exit with status `2`):

- An unrecognized configuration key is an error.
- A `[project]` table (including a profile's or target's) cannot set both `beam`
  and `beam_projects`, even `beam_projects = []`.
- `[node]` `port_range` requires `min <= max`; `[node] epmd` must be a valid
  `ip:port` socket address (numeric, no DNS lookup).
- `[node.tls]` requires `cert`, `key`, and `ca` together; `verify` must be
  `"mutual"` or `"server"` and is invalid without the three PEM paths.
- `[node] cookie_mode` must be `"auto-mint"`, `"warn-if-missing"`, or
  `"fail-if-missing"` (snake_case aliases are also accepted).
- `[logging]` rotation requires both `rotate_bytes` and `rotate_files` to be
  positive; `[logging] format` must be `"text"` or `"json"`.
- `[observability.crashdump] format` must be `"both"`, `"cbor"`, or `"text"`;
  `timeout` must be a whole number of seconds (`"500ms"` is rejected).
- `[rust] rustflags` refuses `panic = "abort"`.

## Composable Cargo features and presets

Choose features for the `dreamvm` Rust SDK in `Cargo.toml`. For an assembled
executable, choose runtime features with `[build] runtime_features`.

| Preset or feature | Included capabilities | JIT / executable-memory crates |
| --- | --- | --- |
| `actors` | Pure-Rust local supervised actors, typed mailboxes, links, monitors, timers, and Tokio/thread homes. | Not linked |
| `actors` + `cluster` | Pure-Rust actors plus multi-node Erlang distribution over TCP (add `tls` or `quic` for encrypted transport). | Not linked |
| `beam-core` | Synchronous `.beam` loader, bytecode interpreter, `ScriptSandbox`, and core `erlang`/`lists`/`maps`/`re` BIFs in safe Rust with no C toolchain requirement. ETS tables need the `ets` feature; without it, native ETS operations such as `ets:new/2` raise `undef`. | Not linked |
| `aot` | `beam-core` plus build-time static `.text` AOT object binding. | Not linked (`cranelift-*` and `memmap2` omitted) |
| `jit` | `aot` plus dynamic Cranelift runtime compilation. | Links Cranelift and `memmap2` |
| `beam-std` | `beam-core` + `ets` + `fs` + `net` + `crypto` + `asn1` + `json` + `logging`. | Not linked |
| `mobile-aot` | `beam-std` + `aot` + `tls` for platforms that forbid runtime JIT allocation. | Not linked (`cranelift-*` and `memmap2` omitted) |
| `grains` | Durable virtual actors (`DreamVM.Grain`, `dreamvm_grain`). | Not linked |
| `full` / `server` | Default SDK (`full`) and assembled executable (`server`) presets include `beam-std` + `jit` + `aot` + `fiber` + `ports` + `tls` + `password` + `zstd` + `os-mon` + `rustler-compat` + `cluster`/`distribution` + `grains`. `codegen = "aot-only"` builds `server` without `jit`, keeping `grains`. | Links Cranelift and `memmap2` |

## Recognized environment variables

Most DREAM settings use the `DREAMVM_*` prefix. DREAM also accepts
`ERL_COOKIE` as a [cookie source](#cookie-precedence) and `ERL_DIST_PORT`
to select a fixed distribution port and bypass EPMD. Both are DREAM
extensions. In stock OTP, the corresponding fixed-port flag is
`-erl_epmd_port PORT`.

| Category | Variables |
| --- | --- |
| Config, profile, target | `DREAMVM_MANIFEST`, `DREAMVM_CONFIG`, `DREAMVM_PROFILE`, `DREAMVM_TARGET` |
| VM and limits | `DREAMVM_SCHEDULERS`, `DREAMVM_DIRTY_CPU_SCHEDULERS`, `DREAMVM_DIRTY_IO_SCHEDULERS`, `DREAMVM_ASYNC_THREADS`, `DREAMVM_SLICE_REDUCTIONS`, `DREAMVM_MAX_MEMORY`, `DREAMVM_MAX_PROCESSES`, `DREAMVM_MAX_ATOMS`, `DREAMVM_MAX_ETS_TABLES`, `DREAMVM_MAX_PORTS`, `DREAMVM_STRICT_VM_FLAGS`, `DREAMVM_TIMEOUT_SCALE` |
| Node, distribution, TLS | `DREAMVM_NODE`, `DREAMVM_COOKIE`, `DREAMVM_COOKIE_MODE`, `DREAMVM_EPMD_MODE`, `DREAMVM_EPMD_ADDRESS`, `DREAMVM_EPMD_PORT`, `DREAMVM_TLS_CERT`, `DREAMVM_TLS_KEY`, `DREAMVM_TLS_CA` |
| Logging and observability | `DREAMVM_LOG`, `DREAMVM_LOG_LEVEL`, `DREAMVM_LOG_FORMAT`, `DREAMVM_LOG_FILE`, `DREAMVM_HEALTH_BIND`, `DREAMVM_CRASHDUMP_FORMAT`, `DREAMVM_COMPAT_REPORT` |
| Runtime roots and caches | `DREAMVM_RELEASE_ROOT`, `DREAMVM_OTP_ROOT`, `DREAMVM_ELIXIR_ROOT`, `DREAMVM_BEAM_LIB_DIRS`, `DREAMVM_BOOT_CACHE_DIR`, `DREAMVM_NO_BOOT_CACHE`, `DREAMVM_NO_EVAL_CACHE` |
| Build, dev, and profiling | `DREAMVM_BIN`, `DREAMVM_BUILD_SCRATCH_DIR`, `DREAMVM_BUILD_PACKAGE_CACHE`, `DREAMVM_BUILD_TOOL_CACHE`, `DREAMVM_BUILD_VERBOSE`, `DREAMVM_EMBED_OTP_ARCHIVE`, `DREAMVM_EMBED_OTP_ROOT`, `DREAMVM_EMBED_OTP_ZIP_POLICY`, `DREAMVM_EMBED_ELIXIR_ARCHIVE`, `DREAMVM_EMBED_ELIXIR_ROOT`, `DREAMVM_EMBED_ELIXIR_ZIP_POLICY`, `DREAMVM_DEV`, `DREAMVM_DEV_CRATES_DIR`, `DREAMVM_DEV_GENERATION`, `DREAMVM_JITDUMP`, `DREAMVM_PERF_MAP`, `DREAMVM_BISECT_SCENARIO`, `DREAMVM_BISECT_COMMIT`, `DREAMVM_BISECT_SEED`, `DREAMVM_BISECT_WORKTREE` |
| DREAM distribution extensions | `ERL_DIST_PORT`, `ERL_COOKIE` |
| Upstream OTP / Elixir / Rust | `ERL_FLAGS`, `ERL_AFLAGS`, `ERL_ZFLAGS`, `ERL_OTP29_FLAGS`, `ERL_EPMD_ADDRESS`, `ERL_EPMD_PORT`, `ERL_LIBS`, `ERL_CRASH_DUMP`, `ERL_CRASH_DUMP_SECONDS`, `ERL_CRASH_DUMP_BYTES`, `ERL_INET_ETC_DIR`, `ERL_ROOTDIR`, `ROOTDIR`, `ERL_THREAD_POOL_SIZE`, `ERL_MAX_PORTS`, `ELIXIR_ERL_OPTIONS`, `RELEASE_ROOT`, `RELEASE_VSN`, `RELEASE_NODE`, `RELEASE_COOKIE`, `RELEASE_DISTRIBUTION`, `RELEASE_SYS_CONFIG`, `RELEASE_VM_ARGS`, `RELEASE_BOOT_SCRIPT`, `RELEASE_TMP`, `RELEASE_PROG`, `MIX_ENV`, `HEX_HOME`, `HEART_COMMAND`, `HEART_NO_KILL`, `HEART_KILL_SIGNAL`, `RUN_ERL_DISABLE_FLOWCNTRL`, `RUN_ERL_LOG_GENERATIONS`, `RUN_ERL_LOG_MAXSIZE`, `RUST_LOG`, `RUST_MIN_STACK`, `CARGO_*` |

`dreamvm build` reads only the variables that shape the executable it
assembles: `DREAMVM_MANIFEST`, `DREAMVM_CONFIG`, `DREAMVM_PROFILE`,
`DREAMVM_TARGET`, `DREAMVM_OTP_ROOT`, `DREAMVM_ELIXIR_ROOT`, and the build
variables above.
Runtime settings such as `DREAMVM_SCHEDULERS` apply when the executable runs,
so the build neither reads nor validates them.

An empty environment variable counts as unset, with one exception:
`DREAMVM_COOKIE=""` selects `nocookie`, as `-nocookie` does, and ends the search
for a cookie. `ERL_COOKIE=""` falls through to the next source. For the empty
cookie (`''`), pass `--cookie ""` or `-setcookie ""`.

`dreamvm erl` and the other Erlang and Elixir launchers read their flags in this
order: `vm.args`, `ERL_OTP29_FLAGS`, `ERL_AFLAGS`, the command line,
`ERL_FLAGS`, `ERL_ZFLAGS`. `dreamvm daemon` reads `vm.args` and its trailing `--`
arguments, and ignores the flag variables.

## Full example

This Mix application supplies its compiled `ebin` directories directly. For
a rebar3 application, use the [rebar3 settings](#quick-start) in `[project]`
and omit the Mix code paths.

```toml
[project]
name = "my_app"
runtime = "elixir"
start_apps = ["my_app"]
code_paths = [
  "_build/prod/lib/my_app/ebin",
  "_build/prod/lib/phoenix/ebin",
]

[build]
output = "build/my_app"
codegen = "jit"
snapshot = true
allocator = "jemalloc"

[vm]
schedulers = 4
shutdown_timeout = "30s"

[limits]
max_memory = "2GiB"
max_processes = 1048576

[node]
name = "n1@127.0.0.1"
cookie = "${DREAMVM_COOKIE}"
cookie_mode = "fail-if-missing"
epmd_mode = "external"
epmd = "127.0.0.1:14369"
transport = "tls"
port_range = [9100, 9100]
seed_nodes = ["n2@127.0.0.1", "n3@127.0.0.1"]

[node.tls]
cert = "/etc/dream/n1.pem"
key = "/etc/dream/n1.key"
ca = "/etc/dream/ca.pem"
verify = "mutual"

[logging]
level = "info"
format = "json"
ring_capacity = 4096
file = "/var/log/dream/api.log"
rotate_bytes = "100MiB"
rotate_files = 5

[observability]
health_bind = "0.0.0.0:9090"

[observability.crashdump]
enabled = true
format = "both"
```
