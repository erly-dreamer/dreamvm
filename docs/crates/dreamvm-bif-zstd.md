# dreamvm-bif-zstd

Layer: 6 (see `crates/xtask/src/check_layers.rs`)

## What this crate is

`dreamvm-bif-zstd` implements the 24 private `-nifs([...])` primitives behind
OTP's `zstd` stdlib module (`init_compress_nif`, `compress_stream_nif`,
`set_compress_parameter_nif`, `create_cdict_nif`, `get_frame_header_nif`, and
siblings) on `dreamvm-core-bif` (`src/core_bifs.rs`).

Loaded OTP `zstd.beam` bytecode drives all high-level orchestration
(`context/1,2`, `stream/2`, `flush/1`, `finish/2`, `compress/1,2`,
`decompress/1,2`, `dict/2,3`, `get_dict_id/1`, `get_frame_header/1`).
`dreamvm-core-code` intercepts `zstd:on_load/0`'s `erlang:load_nif/2` call so
`zstd.beam` commits cleanly without loading a C `.so` (ADR 0025), and local
calls to `-nifs` stubs dispatch to `CoreBifRegistration` entries (`is_public:
false`).

## Surface

- **One-shot and streaming codecs**: `compress_stream_nif` and
  `decompress_stream_nif` borrow input binaries zero-copy via `TurnRead` /
  `BinView` (`0` intermediate `.to_vec()` allocations) and process bounded
  output chunks (`ZSTD_CStreamOutSize`, ~128 KiB) per call while `zstd.beam`'s
  `codec_loop` yields under normal BEAM reduction accounting.
- **Stateful contexts and dictionaries**: `CompressCtx`, `DecompressCtx`,
  `CDict`, and `DDict` live in `SharedColdResourceTable` (`HDR_COLD_HANDLE`
  magic references) and enforce OTP's creator-process ownership check
  (`error:not_on_controlling_process` on cross-process access, `badarg` on
  use-after-close).
- **Parameters and frame introspection**: all `compress_parameters()`
  (`windowLog`, `strategy`, LDM, frame flags), `windowLogMax`, `get_dict_id`,
  and `get_frame_header`.

`erlang:term_to_binary(T, [{compressed, zstd}])` is an ERTS External Term Format
surface handled outside `zstd.beam`.

## Backend (ADR 0021 necessary-FFI)

`src/backend.rs` wraps `libzstd` through `zstd::zstd_safe` (`experimental`
feature for streaming, dictionary, and frame-header APIs). Because `zstd_safe`
does not expose a safe wrapper for `ZSTD_getFrameHeader`, `Cargo.toml` sets
`unsafe_code = "deny"` and opens a single audited `#[allow(unsafe_code)]`
function (`get_frame_header` in `src/backend.rs`) over a read-only byte slice
with zero pointer aliasing or retained state. `src/core_bifs.rs` carries
`#![forbid(unsafe_code)]`.

## `get_parameter/2` fidelity (OTP 29 oracle-verified)

Parameter reads use tracked set-values layered over OTP 29's fresh-context
defaults (`compressionLevel = 3`, logs/LDM = `0`, `strategy = default`,
`windowLogMax = 27`), preserving two OTP 29 behaviors:

- **Boolean flags read back as `false`** (`checksumFlag`, `contentSizeFlag`,
  `dictIDFlag`, `enableLongDistanceMatching`), even after being set `true`,
  because OTP's `get_compress_parameter_nif` tests `ZSTD_CCtx_getParameter`'s
  `0` return status rather than the output integer. See
  [upstream-issues.md](../process/upstream-issues.md#otp-zstd-boolean-parameter-readback).
- Reading an unset integer parameter returns its tracked default before
  libzstd's lazy clamping.

## Differential testing (ADR 0008)

Because compressed zstd frames vary across libzstd versions and pledge settings,
differential tests verify cross-implementation round-trip and frame/parameter
introspection against pinned OTP 29.0.5 (`wave4_peripheral_bifs_otp29` in
`dreamvm-core-jit` and `zstd_diff` in `dreamvm-test`). The committed
`tests/oracles/zstd_oracle.toml` records OTP frames, parameters, and dictionary
IDs via `cargo xtask gen-zstd-oracle`.

## Dependencies

- `dreamvm-core-word` (layer 4), `dreamvm-core-heap` (layer 5), and
  `dreamvm-core-bif` (layer 5): term representation, cold resource handles, and
  `CoreBifRegistration`.
- `dreamvm-resources` (layer 5): resource lifecycle support.
- `zstd` (`experimental` feature) and `inventory`.

## Verification

```bash
mise exec -- cargo nextest run -p dreamvm-bif-zstd
```
