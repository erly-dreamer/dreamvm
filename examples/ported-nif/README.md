# Linked Rustler application

This project keeps one Rustler 0.37.4 source implementation and Elixir wrapper
for stock OTP and DREAM. The stock build loads a native library; DREAM links
the same Rust source through its Rustler compatibility shim.

Build the DREAM executable from the repository root:

```console
cargo run -p dreamvm-cli -- build --manifest examples/ported-nif/dream.build.toml
examples/ported-nif/dreamvm elixir -e 'Application.ensure_all_started(:ported_nif); IO.inspect(PortedNif.verify!())'
```

The build manifest uses the ordinary Mix application producer and native-crate
registration. Its explicit compiler tool uses the repository-pinned host Mix
through the existing [acceptance compiler](../../scripts/acceptance-host-mix.sh).
Run `mise install` before building. This compiler selection affects build-time
BEAM generation; the assembled application and paired probes execute on DREAM.
The resulting executable carries OTP, Elixir, the compiled
application and its linked Rust callbacks. It does not load the stock native
library. The Rust crate also retains its `cdylib` output for the stock oracle.

Compare the assembled executable with the retained stock oracle:

```console
cargo xtask check-rustler-oracle --dream-executable examples/ported-nif/dreamvm
```

The command runs the same value, resource-lifecycle and custom-tracer probes
on stock OTP and the assembled executable, comparing exact output. Run only
the retained stock side with `just rustler-oracle`. Its corpus and lifecycle
probes live in [`lib/ported_nif.ex`](lib/ported_nif.ex), the unchanged
wrapper in [`lib/ported_nif/native.ex`](lib/ported_nif/native.ex), and the Rust
implementation in [`native/rustler/src/lib.rs`](native/rustler/src/lib.rs).
Current DREAM qualification uses these same probes; successful assembly alone
does not establish agreement across the supported profile.

This high-level source profile does not provide the general C NIF ABI or
handleless worker access. See the [Rustler choice guide](../../docs/guides/rustler-vs-native.md)
for supported capabilities and boundaries.
