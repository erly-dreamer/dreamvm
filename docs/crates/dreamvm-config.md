# dreamvm-config

Layer: 7 (see `crates/xtask/src/check_layers.rs::layer_map`)

## Purpose

`dreamvm-config` parses, validates, and folds the configuration used to build,
develop, and start a DREAM VM. It owns:

- unified `dream.toml` (`UnifiedDreamToml`), `[profiles.<name>]`,
  `[targets.<triple_or_family>]`, local `dream.local.toml`, external
  `--config` / `DREAM_CONFIG`, environment variables, CLI overrides, and
  `vm.args` compatibility flags;
- deterministic 8-rung precedence resolution (`resolve_unified` /
  `load_and_resolve_unified`) with per-field winning provenance (`ConfigRung`)
  plus table and JSON formatters for `dreamvm config {check,effective}`;
- manifest auto-detection and starter `dream.toml` generation
  (`detect_project_layout`, `generate_starter_dream_toml`,
  `init_dream_toml_in_dir`) for `dreamvm init`;
- `sys.config` and `.app` environment tuple collection for OTP's
  `application_controller`;
- `PINNED_OTP_VERSION`, `PINNED_ERTS_VERSION`, `pinned_otp_version()`,
  `pinned_erts_version()`, and `compiled_emulator_type()` shared by CLI banners,
  launcher emulation checks, and break-menu output.

Release registry (`$ROOT/releases/RELEASES`) reading and atomic writing are
delegated directly to `erly-release` and re-exported here without a duplicate
parser.

## Unified `dream.toml` and 8-rung precedence

`UnifiedDreamToml::parse` uses `#[serde(deny_unknown_fields)]` across every
section so typos and misplaced keys fail immediately:

- `[project]`: `name`, `runtime = "none" | "minimal" | "otp" | "elixir"`,
  `beam = { kind = "mix" | "gleam" | "rebar3", project?, manifest?, tool?, profile?, timeout_seconds? }`,
  `[[project.beam_projects]]`, or `[[project.applications]]` (`name`, `path`,
  optional `version`), `start_apps`, `code_paths`;
- `[rust]`: strictly Cargo invocation controls (`manifest`, `packages`,
  `features`, `default_features`, `cargo_profile`,
  `build_tool = "cargo" | "zigbuild" | "cross"`, `rustflags`,
  `companion_modules`). Rust crate dependencies belong exclusively in
  `Cargo.toml` and `Cargo.lock`;
- `[build]`: `codegen = "jit" | "aot" | "aot-only" | "aot-closed"`, `snapshot`,
  `shake = "none" | "modules" | "deep"`, `keep_modules`,
  `allocator = "jemalloc" | "mimalloc" | "system"`, `runtime_features`, `target`;
- `[dev]`: `error_overlay`, `reload_config`, `reload_deps`,
  `restart_on_layout_change`, `strict_reload_types`;
- `[vm]`: `schedulers`, `dirty_cpu_schedulers`, `dirty_io_schedulers`,
  `async_threads`, `slice_reductions` (`SlicePolicyConfig`: positive integer
  `>= 1` or `"cooperative"`, also overridable via `DREAM_SLICE_REDUCTIONS` and
  `--slice-reductions`), `shutdown_timeout` (human duration `"10s"`, `"500ms"`);
- `[limits]`: `max_memory` (human byte units `"2GiB"`, `"50MiB"` or integer
  bytes), `max_processes`, `max_atoms`, `max_ets_tables`, `max_ports`,
  `default_max_heap_words`;
- `[node]` and `[node.tls]`: `name` and `cookie` (with `${VAR}` env expansion),
  `cookie_file`, `cookie_mode`,
  `epmd_mode = "auto" | "embedded" | "external" | "private" | "none"`, `epmd`,
  `transport = "tcp" | "tls" | "quic"`, `topology = "full_mesh" | "hub_tier"`,
  `seed_nodes`, `net_ticktime`, `port_range = [min, max]`, and `[node.tls]`
  `cert`/`key`/`ca`/`verify`;
- `[logging]`: `level`, `format`, `ring_capacity`, `file`, `rotate_bytes`
  (human byte units or integer), `rotate_files`;
- `[observability]`: `health_bind`, power-of-two `flight_ring_events`,
  `shadow_stack_on_crash`, `crashdump = { enabled, format, path, timeout }`;
- `[profiles.<name>]` and `[targets.<triple_or_family>]` overlays (matching
  both exact triples such as `"aarch64-apple-ios"` and family aliases `ios`,
  `tvos`, `macos`, `wasm32`, `linux-musl`, `linux`, `windows`, `unix`).

Each field resolves independently in this 8-rung order:

1. CLI flags (`ConfigRung::Cli`);
2. recognized environment variables (`ConfigRung::Env`);
3. external operator runtime file (`--config` or `DREAM_CONFIG`, failing loudly
   if explicitly configured and missing);
4. local `dream.local.toml` (loaded in `dev` / `run`, never in `build` or
   `--locked`);
5. matching `[targets.<target>]` tables (exact triple beating family alias);
6. active `[profiles.<name>]` table (`--profile` > `DREAM_PROFILE` > subcommand
   default `dev` / `test` / `prod`);
7. base `dream.toml` tables;
8. built-in VM defaults.

Legacy 4-rung `DreamToml` + `resolve` remain exported alongside `unified` until
all CLI subcommands cut over in the Wave E integration step, with
`ResolvedDreamConfig::to_vm_config` bridging directly to `VmConfig`.

## OTP launcher compatibility and application environment

`CliOverrides::from_vm_args`, `parse_vm_flags_checked`, `bare_name_host_part`,
and `node_name_contradicts_domain` preserve OTP's `erl` / `vm.args` semantics:

- `-sname` beats `-name` when both appear, matching OTP;
- dotted explicit hosts force `NodeNameMode::Long` when no flag form was
  selected, while contradicting `-sname` over a dotted host is flagged via
  `node_name_contradicts_domain`;
- `+P`, `+Q`, `+zdbbl`, `+zdntgc`, and `+SDio` are range-checked against the
  pinned OTP rather than silently clamped;
- `collect_env_tuples_from_sys_config` and `collect_env_tuples_from_app`
  prepare `{{env, App, Key}, Value}` tuples for `ac_tab`, owned at runtime by
  OTP's `application_controller`.

## Boundaries

This crate does not own:

- code-path search or module loading (`dreamvm-code-server`);
- boot-script interpretation (`dreamvm-code-server` / `erly-release`);
- application-controller lifecycle or runtime `AppEnv` storage;
- scheduler, ETS, logging, crashdump, distribution, or health-listener runtime
  services.

## Dependencies

- `erly-release` (`config`, `app_resource`, `RELEASES`) and `erly-etf`
  (`consult`) parse OTP formats and `RELEASES` registries;
- `erly-etf` and `erly-symbols` carry parsed values and canonical atoms;
- `serde`, `toml`, and `thiserror` provide the `dream.toml` schema and typed
  errors.

No async runtime is used.

## Tests

Unit and doc tests cover all 8 precedence rungs, profile and target-family
layering, human byte/duration parsing, `[rust]` unknown-key rejection, loud
errors on missing `DREAM_CONFIG`, `dream.local.toml` exclusion in `build` /
`--locked` modes, effective table/JSON formatting, `dreamvm init` manifest
detection, and OTP `vm.args` flag validation.
