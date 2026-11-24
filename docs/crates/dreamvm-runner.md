# `dreamvm-runner`

Layer: 9

## Responsibility

`dreamvm-runner` is the lean deployed runtime entrypoint for assembled DREAM
executables and runtime command dispatch. It executes `run_assembled(...)` for
binaries produced by `dreamvm build` and hosts the shared runtime command
surfaces consumed by [`dreamvm-cli`](dreamvm-cli.md) without pulling
workstation authoring dependencies (`syn`, `proc-macro2`, `ureq`, `tar`, `zip`,
`dreamvm-build`, `dreamvm-dev-reload`, or embedded SDK source archives) into
user-built executables.

## Owns

- Deployed executable entrypoints (`run_assembled`, `run`, `run_with_bundle`,
  `run_with_snapshot`, `compiled_runtime_bundle`, `register_build_info`,
  `register_static_aot_modules`, `register_static_aot_frozen_atoms`, and
  `__snapshot_rt` re-exports).
- Runtime and operational subcommands (`RunnerCommand`):
  - `run` (single-module BEAM execution and prevalidated `.rodata` boot snapshot
    restoration).
  - `config check` and `config effective` over unified `dream.toml`,
    `[profiles.<name>]`, `[targets.<target>]`, `dream.local.toml`,
    `DREAM_CONFIG`, `DREAM_PROFILE`, and environment overrides.
  - `daemon` (production supervisor/OTP release boot, `vm.args` and `dream.toml`
    merge, OS signal drain, and `/healthz` + `/readyz` HTTP probes).
  - Compatibility launchers (`erl`, `erlc`, `escript`, `ct_run`, `dialyzer`,
    `typer`, `elixir`, `elixirc`, `iex`, `mix`, plus `argv[0]` tool dispatch).
  - Diagnostics and operations (`doctor`, `cluster`, `crashdump`,
    `inspect rustler-compatibility`, and `link`).
- Tiered native backend selection (`src/core_engine.rs`) and runtime
  preemption slice configuration (`--slice-reductions <N|cooperative>`): Cranelift
  runtime JIT plus static `.text` AOT binding under feature `jit`, static `.text`
  AOT-only binding (`0` Cranelift, `0` `memmap2`) under feature `aot`, and pure
  safe-Rust bytecode interpretation under `beam-core`.
- Automatic private (`0700`) `PrevalidatedBootImage` boot caching
  (`src/daemon_cmd/boot_cache.rs`, bounded to 8 `.snap` files, `DREAM_NO_BOOT_CACHE=1`
  opt-out), content-addressed single-`-e` Elixir expression caching
  (`src/daemon_cmd/eval_cache.rs`, bounded to 128 `.beam` entries, `DREAM_NO_EVAL_CACHE=1`
  opt-out), and cold-miss parallel module prewarming for standard CLI invocations.
- Optional binary-level global allocator installation (`alloc-jemalloc` and
  `alloc-mimalloc`) over `dreamvm-core-heap` origin accounting.
- Optional workstation dev-mode hook registration (`DevModeHooks`) so
  `dreamvm-cli` can attach live hot-reload hooks without coupling deployed
  binaries to `dreamvm-dev-reload`.

## Does Not Own

- Workstation authoring and build orchestration (`init`, `new`, `build`, `dev`,
  `lint`, `debug`, `mcp`, `test`), owned by [`dreamvm-cli`](dreamvm-cli.md) and
  [`dreamvm-build`](dreamvm-build.md).
- Configuration schema parsing and 8-rung precedence resolution, owned by
  [`dreamvm-config`](dreamvm-config.md).
- Core virtual machine execution, scheduling, and subsystem wiring, owned by
  [`dreamvm`](dreamvm.md) and [`dreamvm-node`](dreamvm-node.md).
- Native JIT/AOT code generation and static `.text` entry wrappers, owned by
  [`dreamvm-core-jit`](dreamvm-core-jit.md).

## Feature Presets

`dreamvm-runner` mirrors the composable feature matrix of [`dreamvm`](dreamvm.md):

- `native-processes`, `beam-core`, `aot`, `jit`, `fiber`
- Granular subsystem flags (`ets`, `fs`, `net`, `ports`, `crypto`, `asn1`,
  `tls`, `password`, `json`, `zstd`, `os-mon`, `rustler-compat`, `logging`,
  `distribution`, `dist-tls`, `dist-quic`, `c-openssl`, `c-pcre2`, `c-backends`)
- Target presets (`beam-std`, `mobile-aot`, `server`)
- Binary-only backing allocators (`alloc-jemalloc`, `alloc-mimalloc`) and
  compile-time archive embeds (`embedded-otp`, `embedded-elixir`)
