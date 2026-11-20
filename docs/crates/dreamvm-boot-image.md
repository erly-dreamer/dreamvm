# `dreamvm-boot-image`

Layer: 7

## Purpose

`dreamvm-boot-image` owns the deterministic, versioned `CoreBootImage` envelope
(`DREAMCBI`) and source-archive identity types (`ArchiveSha256`, `SourceRole`,
`SourceRoot`, `SourceEntryPath`, `SourceModuleLocator`, and `SourceDescriptor`)
for pre-validated `.beam` module sets paired with an exact embedded runtime
archive.

The crate is synchronous, bounded, `#![forbid(unsafe_code)]`, and sans-I/O.
Production `RuntimeBundle` profiles load raw `.beam` entries directly through
[`dreamvm-core-code`](dreamvm-core-code.md); see
[Boot archives and startup](../design/boot-startup.md) and the
[quiet-host closeout](../perf/runs/boot-image-cold-start-2026-07-22.md) for why
pre-attached boot images remain detached in the default CLI.

## Contract and envelope format

`core_boot_image` and `identity` provide value-owned types and fallible
operations for:

- `CoreBootImage` (`MAGIC = b"DREAMCBI"`), with explicit little-endian header
  versioning, endianness, pointer-width, numeric schema dimensions
  (`CoreSchemaVersions`), toolchain/schema SHA-256 identity
  (`compute_core_toolchain_sha256`), and exact OTP release string;
- normalized `OtpRuntime` and `ElixirRuntime` source descriptors ordered
  canonically by role, virtual root, and compressed-archive `ArchiveSha256`;
- `CoreBootModuleInput::from_beam_bytes`, which validates and lowers `.beam`
  bytes via `dreamvm_core_code::beam_loader::load_beam_module` and records the
  module name, OTP MD5, `on_load` presence, instruction count, export count,
  raw `.beam` SHA-256, and lowered `CodeModule` digest;
- `encode_core_boot_image`, `decode_core_boot_image`, `CoreBootImage::build`,
  and `CoreBootImage::decode`, enforcing explicit `MAX_CORE_BOOT_*` count and
  byte bounds before allocation and verifying whole-body plus per-module SHA-256
  digests;
- `verify_core_boot_applicability` and `CoreBootImage::select_source_module`,
  distinguishing structural corruption (`CoreBootFormatError`) from clean
  applicability or source-digest mismatches (`CoreApplicabilityRejection` and
  `CoreModuleRejection`) that fall back to raw `.beam` loading; and
- `CoreSelectedModule::materialize_code_module`, loading and verifying a
  `CodeModule` against the checksum-covered directory entry.

Archive entry paths enforce nonempty relative UTF-8 paths with `/` separators
and reject leading or trailing slashes, backslashes, and `.` or `..` segments.
Directory entries are strictly sorted and payload slices are contiguous without
gaps, overlaps, or trailing bytes.

## Ownership boundaries

| Concern | Owner |
| --- | --- |
| Envelope encoding, bounded decoding, digests, and applicability checks | `dreamvm-boot-image` |
| `.beam` parsing, bytecode lowering, and `CodeModule` representation | [`dreamvm-core-code`](dreamvm-core-code.md) |
| Runtime `CodePath`, embedded ZIP archives, and `CodeServer` generations | [`dreamvm-core-code`](dreamvm-core-code.md) |
| CLI archive packing and executable assembly | [`dreamvm-cli`](dreamvm-cli.md) and [`dreamvm-build`](dreamvm-build.md) |

## Dependencies

- [`dreamvm-core-code`](dreamvm-core-code.md) (Layer 6) and
  [`dreamvm-core-word`](dreamvm-core-word.md) (Layer 4).
- `sha2` and `thiserror` (`dreamvm-test-fixtures` in dev-dependencies).

## Verification

Golden permutation tests (`canonical_permutations_match_golden_and_lookup_is_bounded`),
corruption and truncation checks, schema/endianness/OTP mismatch rejections, and
real `.beam` round-trip materialization tests run in:

```console
cargo nextest run -p dreamvm-boot-image
just gate
```
