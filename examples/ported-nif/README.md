# Run an existing Rustler NIF on DREAM

**Why this matters.** If you already have an Elixir application using Rustler
NIFs, you do not have to rewrite your Elixir wrapper or Rust source to run on
DREAM. DREAM's Rustler 0.37.4 compatibility shim compiles and links the same
Rust crate statically into your assembled executable, with no dynamic `.so`
loading at runtime, while letting the same repository keep building as a
standard `cdylib` on stock OTP.

> **Note on scope:** Alongside teaching the Rustler porting layout, this
> directory also serves as DREAM's comprehensive Rustler compatibility corpus
> (exercising 140+ value, resource, and tracer probes against stock OTP). If
> you are here to see how to wire your own Rustler crate into DREAM, start with
> [`dream.toml`](dream.toml), [`lib/ported_nif/native.ex`](lib/ported_nif/native.ex),
> and the top of [`native/rustler/src/lib.rs`](native/rustler/src/lib.rs).

## File Map

| File | Role | What it contains |
| --- | --- | --- |
| [`lib/ported_nif/native.ex`](lib/ported_nif/native.ex) | **Elixir NIF Wrapper (Start Here)** | Unchanged Elixir `@on_load` wrapper calling `:erlang.load_nif/2` that runs identically on stock OTP and DREAM |
| [`native/rustler/src/lib.rs`](native/rustler/src/lib.rs) | **Rustler NIF Source (Start Here)** | Shared Rustler 0.37.4 implementation compiled as a `cdylib` on OTP and statically linked on DREAM |
| [`dream.toml`](dream.toml) | **DREAM Assembly Manifest** | Declares the Mix application and links the native Rustler crate into one DREAM executable |
| [`lib/ported_nif.ex`](lib/ported_nif.ex) | **Compatibility Probe Suite** | Comprehensive verification corpus (`PortedNif.verify!/0`) run on both stock OTP and DREAM |
| [`mix.exs`](mix.exs), [`native/rustler/Cargo.toml`](native/rustler/Cargo.toml) | **Host / Build Scaffolding** | Ordinary Mix project definition and Rustler Cargo crate manifest |

This project keeps one Rustler 0.37.4 source implementation and Elixir wrapper
for stock OTP and DREAM. The stock build loads a dynamic native library; DREAM
compiles and statically links the same Rust source through its Rustler
compatibility shim.

Run `mise install` first, then build and run the DREAM executable from the
repository root:

```console
cargo run -p dreamvm-cli -- build --manifest examples/ported-nif/dream.toml
examples/ported-nif/dreamvm elixir -e 'Application.ensure_all_started(:ported_nif); IO.inspect(PortedNif.verify!())'
```

`dream.toml` compiles the Elixir app with Mix (using the repository-pinned Mix
toolchain via [`scripts/acceptance-host-mix.sh`](../../scripts/acceptance-host-mix.sh)
at build time) and statically links `native/rustler` into the single
`examples/ported-nif/dreamvm` binary. That binary bundles OTP, Elixir, the
compiled Elixir modules, and the Rustler callbacks, so it runs without loading
a dynamic `.so` at runtime. Meanwhile, `native/rustler/Cargo.toml` keeps its
normal `cdylib` target so stock OTP can still load the same crate unchanged.

To verify that DREAM and stock OTP return identical results across all value,
resource-lifecycle, and custom-tracer probes:

```console
cargo xtask check-rustler-oracle --dream-executable examples/ported-nif/dreamvm
```

To run only the stock OTP side, run `just rustler-oracle`.

DREAM's Rustler shim targets the high-level Rustler 0.37.4 source API; it does
not expose the raw C NIF ABI. See the
[Rustler choice guide](../../docs/guides/rustler-vs-native.md) for supported
capabilities and boundaries.
