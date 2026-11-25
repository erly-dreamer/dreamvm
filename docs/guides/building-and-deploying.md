# Building and deploying

`dreamvm build` compiles your BEAM application and Rust crates from unified
`dream.toml` into one self-contained executable linked against the lean
`dreamvm-runner` runtime:

```console
$ dreamvm build --locked --output dist/my_app
$ ./dist/my_app daemon --start my_app
```

The resulting binary carries its selected runtime archives (`minimal`, `otp`, or
`elixir`), packaged OTP applications, linked Rust native services and `#[bif]`
modules, and optional `.rodata` boot snapshot, while omitting workstation-only
dependencies such as `syn`, `proc-macro2`, `ureq`, `dreamvm-build`,
`dreamvm-dev-reload`, and embedded SDK source archives.

## Rust and BEAM build discovery

When `dream.toml` is present at the project root:

1. `[project]` selects `runtime` (`"none"`, `"minimal"`, `"otp"`, or `"elixir"`)
   and any `mix`, `rebar3`, or `gleam` producer (`beam = { kind = "mix" }`).
2. `[rust]` auto-discovers `native/Cargo.toml`, `native/service/Cargo.toml`, or
   `Cargo.toml` and links workspace libraries that depend on `dreamvm`,
   `dreamvm-liveview`, or `rustler` (injecting the safe-Rust `rustler` shim
   automatically when `rustler` is used).
3. `--locked` enforces committed `Cargo.lock` and BEAM lockfiles (`mix.lock`,
   `rebar.lock`, `manifest.toml`) without writing a separate build lockfile.

## Choosing codegen, tree-shaking, and feature presets

Configure `[build]` in `dream.toml` (or per-target `[targets.<t>.build]`, or CLI
flags `--codegen`, `--shake`, and `--snapshot` on `dreamvm build`) to match your
deployment target:

- **Server (`codegen = "jit"`, `runtime_features = ["server"]`):** Tiered
  Cranelift JIT compilation with per-function tier-up and OSR, `jemalloc`,
  Erlang distribution, TLS, ports, and `.rodata` `PrevalidatedBootImage`
  snapshots (`snapshot = true`).
- **AOT and W^X-locked targets (`codegen = "aot-only"`, `runtime_features = ["mobile-aot"]`, `allocator = "system"`):**
  Emits and links static `.text` `.o` objects ahead of time with zero
  `cranelift-*` or `memmap2` crates in the final executable. Use `codegen = "aot"`
  when static AOT should keep the JIT compiler available for dynamically loaded
  code, or `codegen = "aot-closed"` for direct cross-module call relocations
  and pure leaf inlining across a closed module set.
- **Whole-program dead-code elimination (`--shake=modules|deep`):** Prunes
  unreachable `.beam` modules rooted at `[build] keep_modules` (`modules`) and
  strips debug chunks and unused literals (`deep`) before embedding.
- **Rust-only actor services (`[project] runtime = "none"`):** `dreamvm build`
  currently generates the `native-processes` runner capability (`actors` +
  `fiber`) without BEAM bytecode or Cranelift JIT. To omit `fiber` as well,
  depend directly on `dreamvm` with
  `default-features = false, features = ["actors"]` (adding `"cluster"` for
  TCP Erlang distribution).

## Production daemon operation

Run the assembled binary as a supervised node with health probes and structured
JSON logging:

```console
$ DREAM_CONFIG=/etc/my_app/dream.toml \
  DREAM_COOKIE_FILE=/run/secrets/erlang_cookie \
  ./dist/my_app daemon
```

- Set `[observability] health_bind = "0.0.0.0:9090"` (or `DREAM_HEALTH_BIND`) to
  expose `GET /healthz` and `GET /readyz`.
- `SIGTERM` and `SIGINT` drain supervisors within `[vm] shutdown_timeout`
  (default `"10s"`).
- Run `./dist/my_app doctor` inside the deployment image to verify archive
  digests and runtime prerequisites before traffic cutover.

## Related reading

- [Configuring DREAM with `dream.toml`](configuration.md)
- [Unified `dream.toml` configuration reference](../reference/configuration.md)
- [Operations deployment contract](../reference/operations/deployment.md)
