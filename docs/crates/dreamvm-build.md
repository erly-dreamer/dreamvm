# `dreamvm-build`

Layer: 9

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
- `third_party_notices_text`, `write_third_party_notices`, and
  `pack_application_to_dir` (`src/notices.rs`) bundle DREAM's `NOTICE` and
  consolidated `THIRD-PARTY-NOTICES` (covering Erlang/OTP, Elixir, Gleam,
  `jiffy`, and `rustler`/`serde_rustler`) alongside packaged application
  outputs.
- `capture_bundle_snapshot` and `capture_bundle_snapshot_rodata`
  (`src/snapshot.rs`, `SnapshotBuildError`) boot an assembled `RuntimeBundle`
  on `CoreVm` (pre-warming both OTP and Elixir core startup cohorts when
  `RuntimeProfile::Elixir` is selected) up to the `before_listen` barrier,
  capture a `PrevalidatedBootImage`, and emit a `64 B`-aligned Rust `.rodata`
  snapshot source module ready for compilation into an assembled application
  binary.
- `build_bundle_aot_frozen_atoms`, `compile_bundle_aot_objects`,
  `emit_aot_modules_rs`, `emit_aot_modules_rs_with_frozen_atoms`,
  `emit_aot_build_rs`, and `emit_aot_build_rs_with_frozen_atoms`
  (`src/aot.rs`, `AotBuildMode::OpenWorld` and `AotBuildMode::ClosedWorld`)
  synthesize a deterministic `FrozenAtomBase` when boot-snapshot capture is
  disabled (`--no-snapshot`), compile eligible application and hot OTP/Elixir
  core `.beam` modules against the active `FrozenAtomBase` into relocatable `.o`
  native objects, and generate the `build.rs` linker arguments and
  `src/aot_modules.rs` `StaticAotModuleSpec` registration table
  (`#![allow(unsafe_code)]` confined strictly to `aot_modules.rs`).
- `shake_bundle_archives` and `shake_single_beam_deep` (`src/shake.rs`,
  `ShakeMode::Modules` and `ShakeMode::Deep`) build a conservative whole-program
  reachability graph across bundled application and carried runtime archives
  (preserving `.app` `{mod, ...}` callbacks, `.boot` `primLoad` modules,
  `keep_modules` patterns, `-on_load` and NIF modules, Elixir consolidated
  protocol implementations, and full `ImpT` + `AtU8` + `LitT` atom-reference
  closure), prune unreachable `.beam` entries, and in `Deep` mode strip
  non-runtime debug/documentation chunks (`Abst`, `Docs`, `ExDc`, and Erlang or
  non-macro `Dbgi`) and compact unreferenced `LitT` entries while verifying
  every rewritten `FOR1...BEAM` container via `ParsedBeam::parse_executable` and
  `load_beam_module`.
- `synthesize_companion_beam`, `write_companion_stubs_to_ebin`, and
  `pack_application_with_companions` (`src/companion_stubs.rs`) wrap
  `erly_beam::stub_synth` to synthesize deterministic `.beam` companion stubs
  for pure-Rust `#[bif]` modules (`[rust] companion_modules` in `dream.toml`),
  validate them through `dreamvm-core-code`, and register them in `.app`
  manifests.
- `discover_beam_artifacts` and `verify_beam_artifacts` (`src/spec_check.rs`)
  wrap `erly_types_stdlib::beam_check` to perform static cross-module
  `-spec`/`@spec` and `-behaviour`/`@behaviour` verification and stamp clean
  modules with `-dreamvm_spec_verified(true)`.

## Dependencies

- [`dreamvm`](dreamvm.md) (Layer 9), [`dreamvm-core-jit`](dreamvm-core-jit.md)
  (Layer 8, `aot-emit`), [`dreamvm-core-exec`](dreamvm-core-exec.md) (Layer 8),
  [`dreamvm-core-code`](dreamvm-core-code.md) (Layer 6), and
  [`dreamvm-core-word`](dreamvm-core-word.md) (Layer 4) for snapshot capture,
  relocatable `.o` AOT emission, `.beam` structural and lowering validation, and
  application archive limits.
- `erly-beam` (`disasm`), `erly-release`, `erly-syntax` (`elixir_dbgi`),
  `erly-types-stdlib` (`beam-check`), `erly-etf`, `erly-symbols`, `flate2`,
  `sha2`, `thiserror`, and `zip`.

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
