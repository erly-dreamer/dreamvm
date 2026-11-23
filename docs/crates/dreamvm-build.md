# `dreamvm-build`

Layer: 8

## Purpose

`dreamvm-build` packages an already-compiled OTP application directory for
embedding in a Rust executable. Its `pack_application` and `pack_core_archive`
functions read `ebin` and optional `priv` trees, validate `.app` metadata and
compiled `.beam` files through [`dreamvm-core-code`](dreamvm-core-code.md), write
the canonical `.dreamvm/index` manifest, and emit a deterministic ZIP archive.

Use this crate as a Cargo build dependency when a Rust-owned executable has its
own `build.rs`. The application chooses how to produce its BEAM files: direct
`erlc`, rebar3, Mix, Gleam, or another build system may all write the input
tree. Runtime code consumes the bytes through
`dreamvm_native::EmbeddedApplication` and `ApplicationBundle` (backed by
`dreamvm_core_code`).

The input is the application subdirectory containing `ebin/<name>.app`, not
necessarily the language project's root. Mix and rebar3 place this shape below
`_build/<profile>/lib/<name>`; Gleam produces the same OTP layout below its
Erlang build directory. Copy symlinked `priv` assets into a regular staging tree
before calling the packer. One call packages one application without following
its `.app` dependency list; a build script packages each application separately
and assembles one runtime `ApplicationBundle`.

For a manifest-driven build, use `dreamvm build` in [`dreamvm-cli`](dreamvm-cli.md),
which orchestrates BEAM project compilation, dependency closure, lockfiles, and
executable generation around this packer.

## Archive and validation contract

- The root contains `ebin/<name>.app`, any compiled `.beam` modules, and
  optional `priv` files. An application with no modules is valid; the `.app`
  resource is always required.
- Only the `ebin` and `priv` trees enter the archive. Source, include, project
  configuration, and other siblings are omitted.
- Inputs must be regular files and directories with UTF-8 paths. Symlinks and
  other special filesystem objects are rejected.
- One archive carries one application identity; a second `ebin/*.app` resource
  is rejected.
- `validate_core_beam_bytes` validates raw and gzipped `.beam` files through
  `dreamvm_core_code::beam_loader::load_beam_module` and enforces
  `MAX_CORE_BEAM_BYTES`.
- Paths, file counts, streaming entry sizes, and aggregate archive sizes are
  bounded by the `dreamvm-core-code` and `core_build` limits, including defense
  against understated ZIP entry headers.
- `.app` name and literal version must match the values passed to
  `pack_application`.
- Output entry ordering, fixed DOS timestamps, Unix permissions, SHA-256 index
  digests, and compression settings (`Stored` or `Deflated`) are deterministic.
- Native shared libraries, object files, and executable port binaries under
  `priv` are rejected rather than packaged as inert files.
- `inspect_core_archive`, `validate_core_archive`, and
  `validate_unique_core_manifests` verify archive integrity and cross-application
  module uniqueness.
- `capture_bundle_snapshot` and `capture_bundle_snapshot_rodata_source`
  (`src/snapshot.rs`, `SnapshotBuildError`) boot an assembled `RuntimeBundle`
  on `dreamvm::Vm` up to the `before_listen` barrier, capture a
  `PrevalidatedBootImage`, and emit a `64 B`-aligned Rust `.rodata` snapshot
  source module ready for compilation into an assembled application binary.

## Dependencies

- [`dreamvm`](dreamvm.md) (Layer 7), [`dreamvm-core-code`](dreamvm-core-code.md)
  (Layer 6), and [`dreamvm-core-word`](dreamvm-core-word.md) (Layer 4) for
  snapshot capture, `.beam` structural and lowering validation, and application
  archive limits.
- `erly-app-resource`, `sha2`, `thiserror`, and `zip`.

## Verification

```console
cargo nextest run -p dreamvm-build
cargo test -p dreamvm-build --doc doc_pages
just gate
```

The `doc_pages` doctest compiles the `rust` blocks in the
[application assembly reference](../reference/rust-sdk/assembly.md).

The checked [embedded rules example](../../examples/embedded-rules/) compiles an
Erlang module in `build.rs`, embeds the archive, and runs a standalone smoke
test without an external OTP installation.
