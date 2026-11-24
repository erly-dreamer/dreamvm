# Unified `dream.toml` configuration reference

`dream.toml` is DREAM's single configuration file for project assembly,
interactive development, environment profiles, target overrides, and VM runtime
settings. Every section rejects unknown keys immediately so typos fail before
startup or compilation.

Rust crate dependencies belong exclusively in `Cargo.toml` and `Cargo.lock`,
BEAM dependencies belong in `mix.exs`, `gleam.toml`, or `rebar.config`, and OTP
application environments belong in `config/*.exs` or `sys.config`.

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
with an error rather than falling back silently.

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
| `beam` | table | unset | Single BEAM producer (`{ kind = "mix" \| "gleam" \| "rebar3", project?, manifest?, tool?, profile?, timeout_seconds? }`). |
| `beam_projects` | array of tables | `[]` | Ordered multi-producer list (`[[project.beam_projects]]`). Mutually exclusive with `beam`. |
| `applications` | array of tables | `[]` | Pre-built OTP application directories (`[[project.applications]]` with `name`, `path`, optional `version`). |
| `start_apps` | array of strings | `[]` | OTP applications started automatically on boot. |
| `code_paths` | array of paths | `[]` | Extra `ebin` directories prepended to the code path. |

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
| `codegen` | `"jit" \| "aot" \| "aot-only" \| "aot-closed"` | `"jit"` | Native code generation mode (`"aot-only"` omits Cranelift and `memmap2`). |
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

| Key | Type | Default | Description |
| --- | --- | --- | --- |
| `vm.schedulers` | `1..=1024` | logical CPUs | Normal scheduler thread count (`+S`). |
| `vm.dirty_cpu_schedulers` | `1..=1024` | matches `schedulers` | Dirty CPU scheduler thread count (`+SDcpu`). |
| `vm.dirty_io_schedulers` | `1..=1024` | `10` | Dirty I/O scheduler thread count (`+SDio`). |
| `vm.async_threads` | `1..=1024` | `4` | Tokio worker threads for async Rust process homes. |
| `vm.slice_reductions` | integer `>= 1` or `"cooperative"` | `4000` | Preemption reduction slice budget per scheduler turn (`"cooperative"` disables reduction preemption). |
| `vm.shutdown_timeout` | duration (`"10s"`, `"500ms"`) | `"10s"` | Graceful supervisor drain deadline on `SIGTERM` or `SIGINT`. |
| `limits.max_memory` | byte size (`"2GiB"`, `"512MiB"`, or integer) | unlimited | Hard origin-accounted memory ceiling across heaps, binaries, ETS, atoms, and code. |
| `limits.max_processes` | integer | `1048576` | Process table limit (`+P`). |
| `limits.max_atoms` | integer | `1048576` | Atom table limit (`+t`). |
| `limits.max_ets_tables` | integer | `65536` | ETS table limit (`+e`). |
| `limits.max_ports` | integer | `65536` | Port table limit (`+Q`). |
| `limits.default_max_heap_words` | integer | `0` | Default per-actor `max_heap_size` in words (`0` means unbounded). |

### `[node]`, `[logging]`, and `[observability]`

- `[node]`: `name` and `cookie` (supporting `${VAR}` environment interpolation),
  `cookie_file`, `cookie_mode` (`"auto_mint" | "warn_if_missing" | "fail_if_missing"`),
  `epmd_mode` (`"auto" | "embedded" | "external" | "private" | "none"`), `epmd`,
  `transport` (`"tcp" | "tls" | "quic"`), `topology` (`"full_mesh" | "hub_tier"`),
  `seed_nodes`, `net_ticktime`, `port_range = [min, max]`, and `[node.tls]`
  (`cert`, `key`, `ca`, `verify = "mutual" | "server"`).
- `[logging]`: `level`, `format` (`"text" | "json"`), `ring_capacity`, `file`,
  `rotate_bytes` (human byte size or integer), and `rotate_files`.
- `[observability]`: `health_bind` (enabling `GET /healthz` and `GET /readyz`),
  power-of-two `flight_ring_events`, `shadow_stack_on_crash`, and
  `crashdump = { enabled, format = "both" | "cbor" | "text", path?, timeout? }`.

### `[profiles.<name>]` and `[targets.<triple_or_family>]`

Any `[profiles.<name>]` or `[targets.<key>]` table accepts the same sections as
the base file (`project`, `rust`, `build`, `dev`, `vm`, `limits`, `node`,
`logging`, `observability`). Supported target family aliases are `ios`, `tvos`,
`macos`, `wasm32`, `linux-musl`, `linux`, `windows`, and `unix`.

## Composable Cargo features and presets

`dreamvm`, `dreamvm-runner`, and `dreamvm-native` share composable feature tiers:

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
`DREAM_COOKIE` / `RELEASE_COOKIE`, `DREAM_COOKIE_MODE`, `DREAM_EPMD_MODE`,
`DREAM_EPMD_ADDRESS`, `ERL_DIST_PORT`, `DREAM_LOG_LEVEL`, `DREAM_LOG_FORMAT`,
`DREAM_LOG_FILE`, `DREAM_HEALTH_BIND`, `ERL_CRASH_DUMP`,
`ERL_CRASH_DUMP_SECONDS`, `DREAM_NO_BOOT_CACHE`, and `DREAM_NO_EVAL_CACHE`.
