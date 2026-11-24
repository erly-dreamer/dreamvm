# `dreamvm-embedded-bundles`

Layer: 6 (depends only on `dreamvm-core-code`).

## Purpose

`dreamvm-embedded-bundles` packs and serves DREAM's immutable build-time OTP
and Elixir runtime archives and exports the workspace `mise.toml` toolchain
pins.

Keeping the large `.rodata` archives in a Layer 6 leaf crate whose sole
workspace dependency is [`dreamvm-core-code`](dreamvm-core-code.md) isolates
them from higher-layer crates. Editing the actor runtime, bytecode interpreter,
JIT, BIF families, host runtime, or CLI never triggers recompilation of the
embedded OTP and Elixir ZIP archives.

## Scope

- **Build-time archive packing (`build.rs`, `build_support.rs`).**
  - `embedded-otp`: packs the pinned OTP `lib/*/ebin`, `include`, `priv`
    (excluding native shared libraries), `proper_ext`, `releases/*/`,
    `bin/*.boot`, `erts-<vsn>/bin/inet_gethost`, and attribution files into
    `$OUT_DIR/embedded_otp.zip` plus its 32-byte raw SHA-256 sidecar. By
    default the 202 `no_dot_erlang.script` boot BEAM modules are stored
    uncompressed (`boot-beams-stored`) and all remaining entries are deflated;
    `DREAM_EMBED_OTP_ZIP_POLICY=deflated` selects the compact all-deflated
    opt-out.
  - `embedded-elixir`: packs the pinned Elixir stdlib
    (`lib/{elixir,eex,ex_unit,iex,logger,mix}`) plus the compiled
    `DreamVm`, `DreamVm.Grain`, `DreamVm.Native`, and `DreamVm.Sim` wrapper
    `.beam` modules from `sources/dreamvm_elixir.ex` into
    `$OUT_DIR/embedded_elixir.zip` plus its SHA-256 sidecar.
  - **Prepacked archive forwarding.** `DREAM_EMBED_OTP_ARCHIVE` and
    `DREAM_EMBED_ELIXIR_ARCHIVE` validate and copy already-packed archives
    verbatim so `dreamvm build` outputs remain hermetic without consulting
    ambient host installations.
  - **Version guard and incremental caching.** Verifies discovered roots
    (`DREAM_EMBED_OTP_ROOT` / `DREAM_OTP_ROOT` / `erl`, and
    `DREAM_EMBED_ELIXIR_ROOT` / `DREAM_ELIXIR_ROOT` / `elixir` on `PATH`)
    against `mise.toml` and short-circuits repacking via a `.stamp` keyed by
    build-script source hash, root, version, license mtime, and ZIP policy.
    Stamp hits also reuse the cached OTP ZIP policy metadata and SHA-256
    sidecars with write-if-changed semantics so unchanged archives never re-read
    blobs or bump sidecar modification timestamps.
  - **Deterministic frozen atom table emission (`frozen_atoms.bin`).** When
    `embedded-otp` (and optionally `embedded-elixir`) is active, `build.rs`
    scans every `.beam` entry's `AtU8`/`Atom` chunk across the packed ZIP
    archives in sorted archive-entry order, deduplicates them above
    `BOOTSTRAP_ATOMS` (`1..=48`), and emits `$OUT_DIR/frozen_atoms.bin` via
    `FrozenAtomBase` with `.stamp` SHA-256 caching (`frozen_atoms.stamp`).
- **Process-wide cached archive and frozen-atom handles (`src/lib.rs`).**
  - Re-exports `EmbeddedArchive` from `dreamvm-core-code` and `FrozenAtomBase`
    from `dreamvm-core-word`.
  - Exports `SUPPORTED_OTP_RELEASE`, `MISE_PIN_REBAR`, `MISE_PIN_GLEAM`, and
    the `OTP_ZIP_*` build metadata constants.
  - Exposes `embedded_otp_zip()`, `embedded_elixir_zip()`, `embedded_otp()`,
    `embedded_elixir()`, `embedded_frozen_atoms()`, and
    `embedded_frozen_atoms_arc()`. Both the archive constructors and the frozen
    atom base cache their parsed handles inside `std::sync::OnceLock` so
    repeated VM boots share one ZIP central directory and one `FrozenAtomBase`
    in `O(1)`.

## Cargo features

- `default`: `[]` (empty by default so SDK consumers and examples never pull
  embedded archives unless explicitly requested).
- `embedded-otp`: embed the pinned OTP runtime archive.
- `embedded-elixir`: embed the pinned Elixir stdlib archive (implies
  `embedded-otp`).

## Out of scope

### Out of domain

- **Archive ZIP reader, `CodePath`, and `RuntimeBundle` validation.** Owned by
  [`dreamvm-core-code`](dreamvm-core-code.md).
- **Workspace source bundling (`embedded_source.zip`) for `dreamvm build`.**
  Owned by [`dreamvm-cli`](dreamvm-cli.md), which is its sole consumer.
- **Application boot policy and CLI subcommands.** Owned by
  [`dreamvm-host-runtime`](dreamvm-host-runtime.md) and
  [`dreamvm-cli`](dreamvm-cli.md).

## Runtime stance

`#![forbid(unsafe_code)]`, `#![warn(missing_docs)]`. Synchronous, read-only
access to compile-time static slices wrapped in `OnceLock`-cached
`EmbeddedArchive` handles.

## Verification

- Unit tests in `src/lib.rs` verify `SUPPORTED_OTP_RELEASE`, default-off
  behavior, SHA-256 sidecar consistency, and `OnceLock` handle identity across
  repeated calls.
- `tests/build_archive_policy.rs` verifies deterministic packing,
  `boot-beams-stored` vs `deflated` policy classification, prepacked archive
  validation, mismatch rejection, and (under `embedded-otp`) the real build
  script artifact policy and stored-entry count.

```sh
cargo nextest run -p dreamvm-embedded-bundles
cargo nextest run -p dreamvm-embedded-bundles --all-features
```
