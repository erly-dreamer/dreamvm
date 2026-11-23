# Configuring DREAM with `dream.toml`

Add unified project, build, profile, and VM runtime configuration to an
existing Mix, Phoenix, Gleam, rebar3, or Cargo repository in one command:

```console
$ dreamvm init
$ dreamvm config effective
```

`dreamvm init` auto-detects `mix.exs`, `gleam.toml`, `rebar.config`,
`native/Cargo.toml`, and root `Cargo.toml`, writes a commented `dream.toml`,
materializes `.cargo/config.toml` SDK patches so `rust-analyzer` and
`cargo check` work immediately, and adds `/dream.local.toml` to `.gitignore`.

## Keep dependencies in their native manifests

`dream.toml` never duplicates crate or Hex dependency lists:

- Rust dependencies, `[workspace.dependencies]`, and `[profile.*]` live in
  `Cargo.toml` and lock in `Cargo.lock`.
- BEAM dependencies live in `mix.exs` (`mix.lock`), `gleam.toml`
  (`manifest.toml`), or `rebar.config` (`rebar.lock`).
- OTP application configuration lives in `config/*.exs` or `sys.config`.
- `dream.toml` `[rust]` configures only how DREAM drives Cargo (`manifest`,
  `packages`, `features`, `cargo_profile`, `build_tool`, `rustflags`).

## Layer profiles, targets, and operator overrides

```toml
[project]
name = "my_app"
runtime = "elixir"
beam = { kind = "mix" }
start_apps = ["my_app"]

[build]
codegen = "jit"
snapshot = true
allocator = "jemalloc"

[logging]
level = "info"
format = "text"

[profiles.prod]
node = { cookie_mode = "fail_if_missing" }
logging = { format = "json" }

[targets.ios.build]
codegen = "aot-only"
allocator = "system"
runtime_features = ["mobile-aot"]
```

- **Profiles (`[profiles.<name>]`):** Selected automatically by subcommand
  (`dev` for `dreamvm dev`, `test` for `dreamvm test`, `prod` for `dreamvm build`
  and `dreamvm daemon`) or overridden with `--profile <name>` / `DREAM_PROFILE`.
- **Targets (`[targets.<target>]`):** Applied automatically whenever `--target`
  or the host triple matches an exact triple (`"aarch64-apple-ios"`) or family
  alias (`ios`, `linux-musl`, `wasm32`, `macos`, `windows`, `unix`).
- **Local developer overrides (`dream.local.toml`):** Gitignored personal
  settings loaded during local `dreamvm dev` and `dreamvm run`, and ignored
  during `dreamvm build` and `--locked` runs.
- **External operator overrides (`DREAM_CONFIG` / `--config`):** Container
  ConfigMaps and service units can supply a runtime file; missing explicit files
  fail immediately rather than falling back silently.

## Validate and inspect winning provenance

Check syntax, bounds, and environment overrides without starting the VM, or
inspect which rung won every setting:

```console
$ dreamvm config check
$ dreamvm config effective --profile prod --target aarch64-apple-ios
$ dreamvm config effective --locked --json
```

## Related reading

- [Unified `dream.toml` configuration reference](../reference/configuration.md)
- [Building and deploying](building-and-deploying.md)
- [`dreamvm` command reference](../reference/dreamvm-cli.md)
