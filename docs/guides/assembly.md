# Application assembly

`dreamvm build` compiles your BEAM applications and Rust crates from unified
`dream.toml` into one self-contained executable linked against the lean
`dreamvm-runner` runtime:

```console
$ dreamvm build --locked --output dist/my_app
$ ./dist/my_app daemon --start my_app
```

The resulting binary carries its selected runtime archives (`none`, `minimal`,
`otp`, or `elixir`), packaged OTP applications (including `priv` assets),
linked Rust native services, `#[bif]` modules, supported Rustler crates, and an
optional `.rodata` boot snapshot, while omitting workstation-only build tooling
such as `syn`, `proc-macro2`, `ureq`, `dreamvm-build`, `dreamvm-dev-reload`,
and embedded SDK source archives.

For every schema field, precedence rung, and Cargo feature preset, see the
[unified `dream.toml` configuration reference](../reference/configuration.md)
and [Building a mixed application](../reference/rust-sdk/assembly.md).

## Describe the application in `dream.toml`

Run `dreamvm init` in an existing Mix, rebar3, Gleam, or Cargo repository to
generate a starter `dream.toml`, or write one directly at the project root:

```toml
[project]
name = "my_app"
runtime = "otp"
beam = { kind = "rebar3" }
start_apps = ["my_app"]

[build]
codegen = "jit"
snapshot = true
allocator = "jemalloc"
```

How `dreamvm build` resolves a `dream.toml` project:

1. **`[project]`** selects `runtime` (`"none"`, `"minimal"`, `"otp"`, or
   `"elixir"`), a single BEAM producer (`beam = { kind = "mix" | "rebar3" | "gleam" }`)
   or multiple producers (`[[project.beam_projects]]`), and any pre-built OTP
   application trees (`[[project.applications]]` with `name`, `path`, and
   optional `version`).
2. **`[rust]`** auto-discovers `native/Cargo.toml`, `native/service/Cargo.toml`,
   or root `Cargo.toml` (unless `manifest` is set explicitly) and links
   workspace library crates that depend on `dreamvm`, `dreamvm-liveview`, or
   `rustler`. When a crate depends on `rustler`, DREAM automatically patches in
   its safe-Rust Rustler compatibility shim; the BEAM wrapper's `load_nif/2`
   call activates those linked callbacks for its exact loaded module version.
   List pure-Rust `#[bif]` module names under `[rust] companion_modules` to
   synthesize discoverable `.beam` stubs.
3. **`--locked`** enforces committed `Cargo.lock` and BEAM lockfiles
   (`mix.lock`, `rebar.lock`, `manifest.toml`) in CI so builds stay
   reproducible.
4. **`--eject DIR`** writes out the generated Cargo workspace for inspection or
   building on a separate build host with plain Cargo.

To package an already-built OTP application without running a BEAM build tool,
declare `[[project.applications]]` pointing at a directory containing `ebin`
and optional `priv` files:

```toml
[[project.applications]]
name = "my_app"
version = "1.0.0"
path = "path/to/my_app"
```

## Choose codegen, tree-shaking, and feature presets

Configure `[build]` in `dream.toml` (or per-target `[targets.<t>.build]`, or
CLI flags `--codegen`, `--shake`, and `--snapshot` on `dreamvm build`) to match
your deployment target:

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
- **Rust-only actor services (`[project] runtime = "none"`):** Generates the
  `native-processes` runner capability (`actors` + `fiber`) without BEAM
  bytecode or Cranelift JIT. To omit `fiber` as well, depend directly on
  `dreamvm` with `default-features = false, features = ["actors"]` (adding
  `"cluster"` for TCP Erlang distribution).

## Run and inspect the assembled binary

Run the assembled binary as a supervised daemon with health probes and
structured JSON logging:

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

## Worked examples

- [Phoenix acceptance application](../../acceptance/phoenix_app/): full
  BEAM-only Phoenix assembly with HTTP, LiveView, Channels, PubSub, Presence,
  and cluster tests.
- [Rustler NIF oracle](../../acceptance/rustler_oracle/): unified `dream.toml` assembling a
  Mix application with a statically linked Rustler crate.
- [Embedded rules](../../examples/embedded-rules/): Rust host embedding Erlang
  modules and linking a `#[bif]` helper.

## Related reading

- [Configuring DREAM with `dream.toml`](configuration.md)
- [Unified `dream.toml` configuration reference](../reference/configuration.md)
- [Building a mixed application (SDK reference)](../reference/rust-sdk/assembly.md)
- [Deployment](deployment.md) and
  [Operations deployment contract](../reference/operations/deployment.md)
