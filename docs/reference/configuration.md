# Unified `dream.toml` configuration reference

`dream.toml` is DREAM's single configuration file for project assembly,
interactive development, environment profiles, target overrides, and VM runtime
settings. Every section rejects unknown keys immediately (`deny_unknown_fields`)
so typos fail before startup or compilation.

**What it does not configure:** Rust crate dependencies belong exclusively in
`Cargo.toml` and `Cargo.lock`, BEAM package dependencies belong in `mix.exs`,
`gleam.toml`, or `rebar.config`, and OTP application environments belong in
`config/*.exs` or `sys.config`. `dream.toml` configures the build and the VM;
`sys.config` configures the OTP applications running on the VM.

For `vm.args` flag support levels and production tuning advice, see
[VM tuning](operations/vm-tuning.md).

## Precedence ladder

Every field resolves independently from highest to lowest priority:

| Rung | Source | Provenance tag in `dreamvm config effective` |
| --- | --- | --- |
| 1 | Command-line flags (`--schedulers`, `--log-level`, `--name`, `--codegen`, ...) | `cli` |
| 2 | Recognized environment variables (`DREAM_MAX_MEMORY`, `DREAM_LOG_LEVEL`, ...) | `env:<VAR>` |
| 3 | External operator runtime file (`--config <FILE>` or `DREAM_CONFIG=<FILE>`) | `runtime-file:<PATH>` |
| 4 | Local developer override `dream.local.toml` (loaded in `dev` and local `run`, never embedded by `dreamvm build` or `--locked`) | `local:dream.local.toml` |
| 5 | Matching `[targets.<triple_or_family>]` in `dream.toml` (exact triple precedes family alias) | `target:<KEY>` |
| 6 | Active `[profiles.<name>]` in `dream.toml` (`--profile` > `DREAM_PROFILE` > subcommand default: `dev`, `test`, or `prod`) | `profile:<NAME>` |
| 7 | Base tables in `dream.toml` | `base:dream.toml` |
| 8 | Built-in VM defaults | `default` |

If `--config` or `DREAM_CONFIG` is explicitly set to a missing path, DREAM fails
with an error rather than falling back silently. A field absent from a higher
rung does not shadow lower rungs or built-in defaults.

The logging level also accepts OTP's `kernel.logger_level` from `sys.config` as
a compatibility fallback below `dream.toml` and above the built-in `"notice"`
default. Relative paths in `dream.toml` are resolved relative to the process
working directory (or the project root for build settings).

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
| `name` | string | unset | Application or service name. |
| `runtime` | `"none" \| "minimal" \| "otp" \| "elixir"` | `"otp"` | Bundled runtime tier (`"none"` for Rust-only actor binaries). |
| `beam` | table | unset | Single BEAM producer (`{ kind = "mix" \| "gleam" \| "rebar3", project?, manifest?, tool?, profile?, timeout_seconds? }`). Mutually exclusive with `beam_projects` and `applications`. |
| `beam_projects` | array of tables | `[]` | Ordered multi-producer list (`[[project.beam_projects]]`). Mutually exclusive with `beam`. |
| `applications` | array of tables | `[]` | Pre-built OTP application directories (`[[project.applications]]` with `name`, `path`, optional `version`). |
| `start_apps` | array of strings | `[]` | OTP applications started automatically via `application:ensure_all_started/1` in order after `.boot` finishes; any startup error stops daemon boot before readiness is published. |
| `code_paths` | array of paths | `[]` | Extra `ebin` directories added to the code path (below `-pa` / `ERL_LIBS` and above `.boot` path entries). |

### `[rust]`

Controls how DREAM invokes Cargo. Putting `dependencies` inside `[rust]` is an
error; `Cargo.toml` and `Cargo.lock` own the Rust dependency graph.

| Key | Type | Default | Description |
| --- | --- | --- | --- |
| `manifest` | path | auto-discovered | Path to `Cargo.toml` (auto-discovers `native/Cargo.toml`, `native/service/Cargo.toml`, or `Cargo.toml`). |
| `packages` | array of strings | `[]` | Optional filter selecting specific Cargo workspace member libraries. |
| `features` | array of strings | `[]` | Passed to Cargo `--features`. |
| `default_features` | boolean | `true` | Passed as `--no-default-features` when `false`. |
| `cargo_profile` | string | `"release"` | Cargo build profile (`"release"` or custom `[profile.<name>]`). |
| `build_tool` | `"cargo" \| "zigbuild" \| "cross"` | `"cargo"` | Cargo driver used by `dreamvm build`. |
| `rustflags` | array of strings | `[]` | Extra `RUSTFLAGS` tokens (`panic = "abort"` is refused). |
| `companion_modules` | array of strings | `[]` | Pure-Rust `#[bif]` module names for `.beam` discovery stubs. |

### `[build]`

| Key | Type | Default | Description |
| --- | --- | --- | --- |
| `codegen` | `"jit" \| "aot" \| "aot-only" \| "aot-closed"` | `"jit"` | Native code generation mode (`"aot-only"` omits Cranelift and `memmap2`; `"aot-closed"` enables closed-world direct calls and disables hot code reload). |
| `snapshot` | boolean | `true` | Emit a `64 B`-aligned `.rodata` `PrevalidatedBootImage` at build time. |
| `shake` | `"none" \| "modules" \| "deep"` | `"none"` | Whole-program reachability tree-shaking mode. |
| `keep_modules` | array of strings | `[]` | Module patterns retained under `shake != "none"`. |
| `allocator` | `"jemalloc" \| "mimalloc" \| "system"` | `"jemalloc"` | Backing allocator installed in the assembled runner binary. |
| `runtime_features` | array of strings | `["server"]` | `dreamvm-runner` Cargo feature preset or feature list. |
| `target` | string | host triple | Default Rust target triple when `--target` is omitted. |

### `[dev]`

| Key | Type | Default | Description |
| --- | --- | --- | --- |
| `error_overlay` | boolean | `true` | Loopback browser and terminal error overlay on failed saves. |
| `reload_config` | boolean | `true` | Live `config/*.exs` diffing without full VM restarts. |
| `reload_deps` | boolean | `true` | Background dependency fetch, compile, and live `CodeServer` mount. |
| `restart_on_layout_change` | boolean | `true` | Restart automatically when state layout changes incompatibly. |
| `strict_reload_types` | boolean | `false` | Block reload instead of warning on cross-module signature drift. |

### `[vm]` and `[limits]`

Duration fields accept integer seconds or unit-suffixed strings (`"500ms"`,
`"10s"`, `"2m"`, `"1h"`). Byte-size fields accept integer bytes or human unit
strings (`"64KiB"`, `"512MiB"`, `"2GiB"`, `"10MB"`).

| Key | Type | Default | Description |
| --- | --- | --- | --- |
| `vm.schedulers` | `1..=1024` | logical CPUs | Normal scheduler thread count (`+S`). Sets total and starts all online; use `+S N:M` in `vm.args` when initial online count differs. |
| `vm.dirty_cpu_schedulers` | `1..=1024` | matches `schedulers` | Dirty CPU scheduler thread count (`+SDcpu`). |
| `vm.dirty_io_schedulers` | `1..=1024` | `10` | Dirty I/O scheduler thread count (`+SDio`). |
| `vm.async_threads` | `1..=1024` | `4` | Tokio worker threads for async Rust process homes (`+A`). |
| `vm.slice_reductions` | integer `>= 1` or `"cooperative"` | `4000` | Preemption reduction slice budget per scheduler turn (`"cooperative"` disables reduction preemption). |
| `vm.shutdown_timeout` | duration (`"10s"`, `"500ms"`) | `"10s"` | Graceful supervisor drain deadline on `SIGTERM` or `SIGINT`. |
| `limits.max_memory` | byte size (`"2GiB"`, `"512MiB"`, or integer) | unlimited (`0`) | Hard origin-accounted memory ceiling across heaps, binaries, ETS, atoms, and code. |
| `limits.max_processes` | `1024..=134217727` | `1048576` | Process table limit (`+P`, rounded up to power of two except at maximum). |
| `limits.max_atoms` | `8192..=2147483647` | `1048576` | Atom table limit (`+t`). |
| `limits.max_ets_tables` | `1..=2147483647` | `65536` | ETS table limit (`+e`). |
| `limits.max_ports` | `1024..=134217727` | `65536` | Port table limit (`+Q`). |
| `limits.default_max_heap_words` | integer | `0` | Default per-actor `max_heap_size` in words (`0` means unbounded). |

### `[node]` and `[node.tls]`

Configures Erlang distribution identity, cookies, EPMD discovery, cluster mesh
topology, and TLS/mTLS transport.

| Key | Type | Default | Description |
| --- | --- | --- | --- |
| `node.name` | string | absent (`nonode@nohost`) | Node name (`name@host` or short `name`), supporting `${VAR}` environment interpolation. Overridden by `--name`/`--sname` or `DREAM_NODE`/`RELEASE_NODE`. |
| `node.cookie` | string | absent (`$HOME/.erlang.cookie`) | Distribution cookie, supporting `${VAR}` interpolation. Overridden by `--cookie` or `DREAM_COOKIE`/`RELEASE_COOKIE`/`ERL_COOKIE`. |
| `node.cookie_file` | path | `$HOME/.erlang.cookie` | Explicit cookie file path overriding the default `$HOME/.erlang.cookie`. |
| `node.cookie_mode` | `"auto_mint" \| "warn_if_missing" \| "fail_if_missing"` | `"auto_mint"` | Policy when no cookie is configured and the cookie file is absent (see table below). Overridden by `DREAM_COOKIE_MODE`. |
| `node.epmd_mode` | `"auto" \| "embedded" \| "external" \| "private" \| "none"` | `"auto"` | EPMD discovery mode (see table below). Overridden by `--epmd-mode` or `DREAM_EPMD_MODE`. |
| `node.epmd` | `"host:port"` string | `"127.0.0.1:4369"` | Explicit EPMD socket address (bare host without port is rejected). Overridden by `--epmd-address`, `DREAM_EPMD_ADDRESS`, or `ERL_EPMD_ADDRESS`/`ERL_EPMD_PORT`. |
| `node.transport` | `"tcp" \| "tls" \| "quic"` | `"tcp"` | Distribution wire transport (`inet_tcp_dist`, `inet_tls_dist`, or `inet_quic_dist`). |
| `node.topology` | `"full_mesh" \| "hub_tier"` | `"full_mesh"` | Cluster connection topology (`hub_tier` keeps `O(N)` worker sockets). |
| `node.seed_nodes` | array of `"name@host"` strings | `[]` | Peer nodes dialed on boot and reconnected on drop. The node's own name is ignored; order is preserved. |
| `node.net_ticktime` | duration | `"60s"` | Distribution net tick interval. |
| `node.port_range` | `[min, max]` (`[u16; 2]`) | ephemeral | Pins distribution listen ports (`min <= max`; set `[port, port]` for one deterministic port). |
| `node.tls.cert` | path (PEM) | absent | Node certificate chain (PEM). |
| `node.tls.key` | path (PEM) | absent | Node private key (PEM) matching `cert`. |
| `node.tls.ca` | path (PEM) | absent | CA bundle (PEM) used to verify peers. |
| `node.tls.verify` | `"mutual" \| "server"` | `"mutual"` (when TLS configured) | TLS verification mode (see below). |

**Cookie modes (`[node] cookie_mode`):**

| Value | Behavior when no cookie source exists |
| --- | --- |
| `"auto_mint"` | Silently mint or reuse `$HOME/.erlang.cookie`. Default for local development. |
| `"warn_if_missing"` | Log a warning and use the empty authentication cookie; only peers with an empty cookie can connect. |
| `"fail_if_missing"` | Log an error and refuse to start. Recommended for production deployments. |

**EPMD modes (`[node] epmd_mode`):**

| Value | Behavior |
| --- | --- |
| `"auto"` | Bind DREAM's embedded EPMD if the configured port is free; otherwise connect to an already-running external EPMD. |
| `"embedded"` | Always bind DREAM's in-process EPMD. |
| `"external"` | Require an already-running external EPMD daemon. |
| `"private"` | Bind an isolated private EPMD instance. |
| `"none"` | Disable EPMD discovery (for fixed-port `ERL_DIST_PORT` or custom discovery). |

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
| `level` | string | `"notice"` | Initial threshold for OTP's primary logger, the VM-local Rust backend, and the default host subscriber. Legal values: `emergency`, `alert`, `critical`, `error`, `warning`, `notice`, `info`, `debug`, `all`, `none`. Overridden by `--log-level` and `DREAM_LOG_LEVEL`; `kernel.logger_level` in `sys.config` is a fallback below `dream.toml`. Runtime `logger:set_primary_config/2` updates only the BEAM logger. |
| `format` | `"text" \| "json"` | `"text"` | Host subscriber output format (`"json"` emits one JSON object per event). Overridden by `DREAM_LOG_FORMAT`. |
| `ring_capacity` | `1..=1048576` | `1024` | Capacity of the in-memory recent-event ring buffer included in CBOR crashdumps. |
| `file` | path | stderr | Routes host logs to an append-or-create file (no ANSI). Overridden by `DREAM_LOG_FILE`. An unwritable path logs a warning and falls back to stderr instead of halting startup. |
| `rotate_bytes` | byte size | none | Maximum bytes per log file before rotation (`vm.log` -> `vm.log.1` -> ...). |
| `rotate_files` | positive integer | none | Maximum rotated log files retained (oldest deleted). |

**Log rotation policy:** `rotate_bytes` and `rotate_files` are all-or-nothing.
Both must be present and positive to enable rotation; supplying only one or a
zero value fails startup. Omitting both writes to a single unbounded file.

### `[observability]`

| Key | Type | Default | Description |
| --- | --- | --- | --- |
| `health_bind` | `"host:port"` string | disabled | Enables the HTTP probe listener (`GET /healthz` returns `200` once bound; `GET /readyz` returns `503` during boot, `200` once `start_apps` and distribution readiness complete, and `503` again during shutdown). Overridden by `--healthz-addr` and `DREAM_HEALTH_BIND`. |
| `flight_ring_events` | `0` or power of two | `65536` | Per-scheduler flight-recorder ring buffer event count (`0` disables recording). |
| `shadow_stack_on_crash` | boolean | `true` | Automatically arm tail-call shadow-stack recording on crash fingerprints. |
| `crashdump` | table (`[observability.crashdump]`) | enabled (`"both"`) | Crashdump settings (see below). |

<a id="crashdump-table"></a>
#### `[observability.crashdump]`

Controls crashdump generation on fatal VM faults and `SIGUSR1` live dumps:

| Key | Type | Default | Description |
| --- | --- | --- | --- |
| `enabled` | boolean | `true` | Whether a crashdump is written on a fatal fault (matches `erl`). |
| `format` | `"both" \| "cbor" \| "text"` | `"both"` | Output format(s). Overridden by `--crashdump-format`. |
| `path` | path | `erl_crash.dump` in working directory | Output path. Overridden by `ERL_CRASH_DUMP`. |
| `timeout` | duration | unset | Maximum dump write time. Overridden by `ERL_CRASH_DUMP_SECONDS`. |

Crashdump output filenames by `format`:

| Value | Files written |
| --- | --- |
| `"cbor"` | `<path>` (DREAM CBOR snapshot, queryable via `dreamvm crashdump`). |
| `"text"` | `erl_crash.dump` in the same directory (OTP-compatible text syntax). |
| `"both"` | Both files side-by-side in the same directory: `<path>` for CBOR and `<dir>/erl_crash.dump` for OTP text. When `<path>` is `erl_crash.dump`, the CBOR file is named `erl_crash.dump.cbor` so the two outputs never overwrite each other. |

See [Operator observability](operations/observability.md#crashdumps) for `jq`
query examples and format details.

### `[profiles.<name>]` and `[targets.<triple_or_family>]`

Any `[profiles.<name>]` or `[targets.<key>]` table accepts the same sections as
the base file (`project`, `rust`, `build`, `dev`, `vm`, `limits`, `node`,
`logging`, `observability`). Supported target family aliases are `ios`, `tvos`,
`macos`, `wasm32`, `linux-musl`, `linux`, `windows`, and `unix`.

## Validation rules

Invalid configuration fails fast at parse/validation time (`dreamvm config check`
and `dreamvm daemon --check` exit with status `2`):

- Unknown keys in any table are rejected (`deny_unknown_fields`).
- `[project]` cannot specify both `beam` and `[[project.applications]]` (or both
  `beam` and `beam_projects`).
- `[node]` `port_range` requires `min <= max`; `[node] epmd` must be a valid
  `host:port` socket address.
- `[node.tls]` requires `cert`, `key`, and `ca` together; `verify` must be
  `"mutual"` or `"server"` and is invalid without the three PEM paths.
- `[node] cookie_mode` must be `"auto_mint"`, `"warn_if_missing"`, or
  `"fail_if_missing"`.
- `[logging]` rotation requires both `rotate_bytes` and `rotate_files` to be
  positive; `[logging] format` must be `"text"` or `"json"`.
- `[observability] flight_ring_events` must be `0` or a power of two;
  `[observability.crashdump] format` must be `"both"`, `"cbor"`, or `"text"`.
- `[rust] rustflags` refuses `panic = "abort"`.

## Composable Cargo features and presets

`dreamvm` and `dreamvm-runner` share composable feature tiers:

| Preset or feature | Included capabilities |
| --- | --- |
| `native-processes` | Actor runtime, mailboxes, links, monitors, timers, and Tokio/thread/service homes with zero BEAM bytecode engine. |
| `beam-core` | `native-processes` plus `.beam` loading, bytecode interpreter, and core `erlang`/`lists`/`maps` BIFs in pure safe Rust. |
| `aot` | `beam-core` plus static `.text` AOT binding (`0` `cranelift-*`, `0` `memmap2`). |
| `jit` | `aot` plus dynamic Cranelift runtime compilation. |
| `beam-std` | `beam-core` + `ets` + `fs` + `net` + `crypto` + `asn1` + `json` + `logging`. |
| `mobile-aot` | `beam-std` + `aot` + `tls` (verified zero `cranelift-*` and zero `memmap2` packages). |
| `server` | Default runner preset: `beam-std` + `jit` + `aot` + `fiber` + `ports` + `tls` + `password` + `zstd` + `os-mon` + `rustler-compat` + `distribution` + `dist-tls`. |

## Recognized environment variables

`DREAM_CONFIG`, `DREAM_PROFILE`, `DREAM_TARGET`, `DREAM_SCHEDULERS`,
`DREAM_DIRTY_CPU_SCHEDULERS`, `DREAM_DIRTY_IO_SCHEDULERS`,
`DREAM_ASYNC_THREADS`, `DREAM_SLICE_REDUCTIONS`, `DREAM_MAX_MEMORY`,
`DREAM_MAX_PROCESSES`, `DREAM_MAX_ATOMS`, `DREAM_MAX_ETS_TABLES`,
`DREAM_MAX_PORTS`, `DREAM_NODE` / `RELEASE_NODE` / `RELEASE_DISTRIBUTION`,
`DREAM_COOKIE` / `RELEASE_COOKIE` / `ERL_COOKIE`, `DREAM_COOKIE_MODE`,
`DREAM_EPMD_MODE`, `DREAM_EPMD_ADDRESS`, `ERL_EPMD_ADDRESS`, `ERL_EPMD_PORT`,
`ERL_DIST_PORT`, `DREAM_LOG_LEVEL`, `DREAM_LOG_FORMAT`, `DREAM_LOG_FILE`,
`DREAM_HEALTH_BIND`, `ERL_CRASH_DUMP`, `ERL_CRASH_DUMP_SECONDS`,
`DREAM_NO_BOOT_CACHE`, and `DREAM_NO_EVAL_CACHE`.

## Full example

```toml
[project]
name = "my_app"
runtime = "elixir"
start_apps = ["my_app"]
code_paths = [
  "_build/prod/lib/my_app/ebin",
  "_build/prod/lib/phoenix/ebin",
]

[vm]
schedulers = 4
shutdown_timeout = "30s"

[limits]
max_memory = "2GiB"
max_processes = 1048576

[node]
name = "n1@127.0.0.1"
cookie = "${DREAM_COOKIE}"
cookie_mode = "fail_if_missing"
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
path = "/var/log/dream/n1.dump"
format = "both"
```
