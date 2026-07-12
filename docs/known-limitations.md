# Known limitations

This page lists current user-visible limits, not completed work or old milestone
history. It was last reviewed against OTP 29.0.1 on 2026-07-12.

DREAM is pre-1.0. APIs and packaging may change before the stability gate in
[ADR 0007](decisions/0007-versioning-and-stability.md).

## Availability

- DREAM is built from source. Crates are not published to crates.io and there
  are no supported prebuilt archives.
- The source workspace expects erly at `../erly/` and uses `mise.toml` for the
  tested Rust, Erlang, Elixir, and Gleam toolchains.
- Workspace package versions and project milestone tags are not yet presented
  as one public release stream. Do not infer feature support from the Cargo
  package version alone.

See [Installing DREAM](install.md) for the current supported path.

## BEAM compatibility gaps

### Sub-byte literal matching

The interpreter does not yet execute `i_bs_match_string` for a literal whose
length is not byte-aligned. Other sub-byte construction and matching paths are
implemented. A function clause containing that literal pattern can raise
`UnsupportedInstruction`.

Where practical, match the value as an integer segment instead of a literal
bitstring prefix.

### Native coverage counters

DREAM loads and executes coverage-related line opcodes, but it does not collect
OTP's native per-line coverage counters. The standard `cover` module can use
its form-patching fallback, so application coverage tools may still work. Code
that directly depends on the native `code:get_coverage` path does not receive
native counter data.

### Deep debugger inspection

Debugger attachment, breakpoints, suspension, and resume are available. Deep
inspection of a suspended process's saved registers and stack-frame slots is
not. DREAM does not currently retain the x-register snapshot and executable
line table needed by those debugger operations.

### Allocator detail from `system_info(info)`

`erlang:system_info(info)` returns `badarg`. OTP's result depends on ERTS
allocator carrier and block accounting. DREAM uses Rust allocation machinery
and does not fabricate an incomplete equivalent. The `loaded` and `dist` text
reports are implemented.

### Default regular-expression backend

The default `re` implementation uses the pure-Rust `fancy-regex` backend and
supports common lookaround, backreference, named-group, and conditional forms.
A small PCRE2-specific tail still differs or is rejected. The
`dreamvm-bif-erlang` component has an optional `c-pcre2` backend, but the
top-level CLI does not yet expose a supported feature switch for it.

## Native extension compatibility

DREAM does not implement the general C NIF ABI used by `erlang:load_nif/2`.
This is a deliberate v0.x boundary, not a queued drop-in compatibility layer;
see [ADR 0025](decisions/0025-rust-native-nif-boundary.md).

Common native packages require a DREAM-native implementation or curated Rust/C
backend. Crypto, password hashing, JSON, regex, zlib, and zstd have first-party
surfaces, but that does not imply arbitrary third-party NIF binaries can load.

## Rust interoperability

The Rust SDK is active pre-1.0 work. Important current limits include:

- embedded `Dream` supports a headless single-node profile only;
- the embedded profile does not boot the OTP application controller or Elixir
  applications merely by adding their code paths;
- `Dream::stop` tears down the scheduler and runtime but does not perform a
  graceful supervision-tree shutdown;
- scheduler fibers reject remote pids instead of routing distributed sends and
  calls;
- some eval, import, and process-start errors still render BEAM exception terms
  instead of preserving structured class and reason values;
- every call variant in a typed service currently shares one reply type;
  request-specific replies are not available yet.

The maintainer-level [Rust interop issue register](rust-interop/known-issues.md)
contains the detailed evidence. The public surface remains subject to redesign
before 1.0.

## Upgrades and acceptance

Same-ERTS release handling and code change paths are implemented. Replacing the
emulator across ERTS versions is not supported. The complete three-node
Tokenboard rolling native-code upgrade is also not yet one strict,
uninterrupted release test; see [Rust interop acceptance](rust-interop/09-acceptance.md).

Some acceptance harnesses skip when an external prerequisite is absent. A
strict release mode that treats missing prerequisites as failures remains work.

## Performance

Compatibility and performance are separate questions. Current measurements,
known bottlenecks, and benchmark commands live under [docs/perf](perf/README.md).
Do not use an old milestone ratio or a microbenchmark as a general workload
claim.

## Deliberate non-goals

- General C NIF ABI compatibility.
- Multi-tenant isolation and hostile-tenant sandboxing. DREAM's current trust
  model is single-tenant.
- wxErlang and GUI runtime integration. DREAM targets headless systems.

WASM guests, serverless snapshots, and similar possible future work are parked
ideas, not supported features and not permanent project non-goals.

## Reporting a discrepancy

If DREAM and the pinned OTP release behave differently on the same input, keep
the smallest reproducer and compare both engines. A compatibility issue should
land with a differential test whenever possible. Start with the
[compatibility matrix](beam-compat-matrix.md) and the
[test discipline](stewardship/test-discipline.md).
