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

The input is the application subdirectory containing `ebin/<name>.app`, not
necessarily the language project's root. Mix and rebar3 commonly place this
shape below `_build/<profile>/lib/<name>`; Gleam produces the same OTP layout
below its Erlang build directory. Some producers represent `priv` with a
symlink. Copy that content into a regular staging tree before calling the
packer. A direct `erlc` build can create the complete shape in Cargo's
`OUT_DIR`.

One call packages one application. It does not follow the applications named
in the `.app` dependency list. A hand-written build script packages every
application separately and constructs one runtime `ApplicationBundle` from
the resulting archives.

This crate does not build OTP or Elixir runtime archives. A Rust embedder
selects those separately through `RuntimeBundle`. For a manifest-driven build,
use `dreamvm build`; the CLI calls this packer after it compiles language
projects, discovers application output, and applies runtime-profile dependency
checks. The crate deliberately does not duplicate those project or runtime
policies.

## Archive contract

- The root contains `ebin/<name>.app`, any compiled modules, and optional
  `priv` files. An application with no modules is valid; the `.app` resource is
  still required.
- Only the `ebin` and `priv` trees enter the archive. Source, include, project
  configuration, and other siblings are left out.
- Inputs must be regular files and directories with UTF-8 paths. Symlinks and
  other filesystem objects are rejected.
- One archive has one application identity. Another `ebin/*.app` resource is a
  conflict rather than an implicit dependency.
- Paths, file counts, individual sizes, and aggregate size use the limits in
  `dreamvm-code-server`.
- The `.app` name and literal version must match the values passed to
  `pack_application`.
- Output order, timestamps, modes, and compression settings are deterministic.
- Native libraries, object files, and executable port resources are rejected
  rather than packaged as inert files. Their target-aware materialization
  remains assembly backlog work.
- The crate has no Cargo features and does not invoke compiler tools. Those are
  chosen and run by the application's build script.

## Verification

Run:

```console
cargo test -p dreamvm-build
just gate
```

The checked [embedded rules example](../../examples/embedded-rules/) compiles
an Erlang module in `build.rs`, embeds the archive, and runs a clean-copy smoke
test with no runtime language installation.

## Core-code re-hosted surface (`core_build`)

`dreamvm_build::core_build` provides the zero-legacy-spine application archive
packer and `.beam` validator backed directly by `dreamvm-core-code` (Layer 6),
`dreamvm-core-word` (Layer 4), and `erly-app-resource`:

- `validate_core_beam_bytes` validates raw or gzip `.beam` containers through
  `dreamvm_core_code::beam_loader::load_beam_module` and enforces
  `MAX_CORE_BEAM_BYTES`.
- `pack_core_archive` and `pack_core_archive_with_compression` emit
  deterministic `Stored` (default) or `Deflated` ZIP archives with `.dreamvm/index`
  manifests, SHA-256 entry digests, `.app` identity checks, per-module `.beam`
  validation, and duplicate module-name collision rejection without depending on
  `dreamvm-code-server`.
- `inspect_core_archive`, `validate_core_archive`, and
  `validate_unique_core_manifests` verify bounded archive limits, streaming entry
  caps against lying headers, strict canonical ZIP and index entry ordering,
  digests, `.beam` payloads, and cross-application module uniqueness.
- `core_build_beam_header_probe` exports a register-returned header probe with
  zero `sret` spills and zero bounds panics.
