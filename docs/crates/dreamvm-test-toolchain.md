# dreamvm-test-toolchain

Layer: exempt (test infrastructure; see ADR 0001 and `layer_excluded_crates`)

`dreamvm-test-toolchain` gives workspace tests one way to find and inspect
installed OTP and Elixir toolchains. It exists separately from `dreamvm-test`
so low-level crates such as `dreamvm` can use discovery without creating a
dependency cycle through the public test facade.

`OtpInstallation::discover` checks `DREAM_OTP_ROOT`, then asks the `erl` on
`PATH` for `code:root_dir()`. From the resulting root, tests can resolve an
executable, list application `ebin` directories, or find one named
application. Failures retain the configured root or failed PATH query and tell
the contributor how to provide the pinned toolchain.

`ElixirInstallation::discover` checks `DREAM_ELIXIR_ROOT`, then resolves the
real `elixir` executable on `PATH` and walks from `<root>/bin/elixir` to the
installation root. Tests can list the installation's application `ebin`
directories without starting the Elixir runtime or assuming a mise layout or
contributor home directory.

The crate does not select an OTP version. `mise.toml` remains the reference
version, fixture and oracle provenance record that version, and release
preflight verifies it before required toolchain-backed coverage runs. An
explicit `DREAM_OTP_ROOT` is still useful for targeted compatibility work.

This is test infrastructure and is excluded from the production layer graph.
It does not compile source, generate fixtures, launch DREAM, or silently skip
tests. The consuming test decides whether an unavailable external tool is an
optional local prerequisite or a release failure.

Run its focused checks with:

```console
cargo test -p dreamvm-test-toolchain
RUSTDOCFLAGS="-D warnings" cargo doc -p dreamvm-test-toolchain --no-deps
```
