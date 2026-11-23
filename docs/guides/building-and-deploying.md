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
   `Cargo.toml` and links workspace libraries that depend on `dreamvm-native`,
   `dreamvm-liveview`, or `rustler` (injecting the safe-Rust `rustler` shim
   automatically when `rustler` is used).
3. `--locked` enforces committed `Cargo.lock` and BEAM lockfiles (`mix.lock`,
   `rebar.lock`, `manifest.toml`) without writing a separate build lockfile.

## Choosing codegen and feature presets

Configure `[build]` in `dream.toml` (or per-target `[targets.<t>.build]`) to
match your deployment environment:

- **Server (`codegen = "jit"`, `runtime_features = ["server"]`):** Tiered
  Cranelift JIT compilation, `jemalloc`, Erlang distribution, TLS, ports, and
  `.rodata` boot snapshots.
- **iOS, tvOS, and W^X-locked sandboxes (`codegen = "aot-only"`, `runtime_features = ["mobile-aot"]`, `allocator = "system"`):**
  Static `.text` AOT execution with zero `cranelift-*` or `memmap2` crates in
  the binary.
- **Rust-only actor services (`[project] runtime = "none"`):** Links only
  `native-processes` (`~1.5 MiB` stripped) with zero BEAM bytecode footprint.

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
