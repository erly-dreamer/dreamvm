# dreamvm-build

Layer: 8

## Purpose

`dreamvm-build` packages an already-compiled OTP application directory for
embedding in a Rust executable. Its `pack_application` function reads `ebin`
and optional `priv` trees, writes the canonical application index, normalizes
ZIP metadata, and checks the result with the same validator used at runtime.

Use this crate as a Cargo build dependency when a Rust-owned executable has its
own `build.rs`. The application chooses how to produce its BEAM files: direct
`erlc`, rebar3, Mix, Gleam, or another build system may all write the input
tree. Runtime code consumes the bytes through
`dreamvm_native::EmbeddedApplication` and `ApplicationBundle`.

For a manifest-driven application or a complete OTP/Elixir runtime, use
`dreamvm build`. The CLI calls this packer after it compiles language projects
and applies runtime-profile dependency checks. This crate deliberately does
not duplicate those project or runtime policies.

## Archive contract

- The root contains `ebin/<name>.app`, compiled modules, and optional `priv`
  files.
- Inputs must be regular files and directories with UTF-8 paths. Symlinks and
  other filesystem objects are rejected.
- Paths, file counts, individual sizes, and aggregate size use the limits in
  `dreamvm-code-server`.
- The `.app` name and literal version must match the values passed to
  `pack_application`.
- Output order, timestamps, modes, and compression settings are deterministic.
- Native libraries and executable port resources are not made runnable by
  packaging them. Their target-aware materialization remains CLI backlog work.

## Verification

Run:

```console
cargo test -p dreamvm-build
just gate
```

The checked [embedded rules example](../../examples/embedded-rules/) compiles
an Erlang module in `build.rs`, embeds the archive, and runs a clean-copy smoke
test with no runtime language installation.
