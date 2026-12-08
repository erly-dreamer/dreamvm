# DREAM Rustler 0.37.4 Compatibility Oracle

This acceptance suite verifies DREAM's statically linked Rustler 0.37.4
compatibility shim against stock Erlang/OTP using one shared Elixir wrapper and
Rustler crate.

It exercises 140+ normal-scheduler, dirty-CPU, dirty-I/O, Serde, custom-tracer,
and resource-lifecycle probes on both engines and compares their exact binary
and process-lifecycle outputs. For a developer walkthrough on migrating an
application's Rustler NIFs to DREAM, read
[Migrating Rustler NIFs](../../docs/guides/polyglot/07-migrating-rustler-nifs.md).

## Layout

| File | Role | What it contains |
| --- | --- | --- |
| [`lib/ported_nif/native.ex`](lib/ported_nif/native.ex) | **Elixir NIF Wrapper** | Unchanged `@on_load` wrapper calling `:erlang.load_nif/2` on both stock OTP and DREAM |
| [`native/rustler/src/lib.rs`](native/rustler/src/lib.rs) | **Rustler NIF Source** | Shared Rustler 0.37.4 probe library compiled as a `cdylib` on OTP and statically linked on DREAM |
| [`lib/ported_nif.ex`](lib/ported_nif.ex) | **Compatibility Probe Suite** | Verification corpus (`PortedNif.verify!/0` and lifecycle/tracer probes) run on both engines |
| [`dreamvm.toml`](dreamvm.toml) | **DREAM Assembly Manifest** | Compiles the Mix project and links `native/rustler` into a standalone executable |
| [`mix.exs`](mix.exs), [`native/rustler/Cargo.toml`](native/rustler/Cargo.toml) | **Host / Build Manifests** | Mix project definition and locked Rustler 0.37.4 crate manifest |

## Run

Install the pinned toolchains with `mise install`. To run only the stock OTP
side of the oracle:

```console
just rustler-oracle
```

To assemble the standalone DREAM executable and compare every value,
resource-lifecycle, and custom-tracer probe against stock OTP:

```console
cargo run -p dreamvm-cli -- build --manifest acceptance/rustler_oracle/dreamvm.toml
cargo xtask check-rustler-oracle --dream-executable acceptance/rustler_oracle/dreamvm
```

`dreamvm.toml` compiles the Elixir wrapper with Mix via
[`scripts/acceptance-host-mix.sh`](../../scripts/acceptance-host-mix.sh) and
statically links `native/rustler` into `acceptance/rustler_oracle/dreamvm`
without loading a dynamic `.so` at runtime.

DREAM's Rustler shim targets the high-level Rustler 0.37.4 source API rather
than the raw C NIF ABI; see the
[Rustler shim ledger](../../docs/reference/rustler-shim-ledger.md) and
[Migrating Rustler NIFs](../../docs/guides/polyglot/07-migrating-rustler-nifs.md) for the exact
compatibility contract.
