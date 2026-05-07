# rizer-symbols

Status: not started
Layer: 1 (see xtask layer map)

## What this crate is

The single foundation crate for cross-cutting BEAM identity types.
Atoms, module references, pids, ports, references, and node names
are defined once here and flow through every other crate without
conversion noise. Per ADR 0004 this is the load-bearing decision
that protects the toolbox feel; per ADR 0001 it sits at layer 1
with `std`-only dependencies.

## Scope

Identity types and their construction / conversion helpers:

- **`Atom`** -- a hash-consed Erlang atom. Internal representation is
  validated UTF-8. Two construction paths:
  - `Atom::from_utf8(&[u8]) -> Result<Atom, AtomError>` validates
    bytes claimed as UTF-8 (`ATOM_UTF8_EXT` / `SMALL_ATOM_UTF8_EXT`,
    tags 118 / 119). Invalid UTF-8 is a typed error.
  - `Atom::from_latin1(&[u8]) -> Atom` accepts deprecated latin-1
    bytes (`ATOM_EXT` / `SMALL_ATOM_EXT`, tags 100 / 115) and decodes
    them losslessly into UTF-8 at construction. Infallible: every
    byte in 0..=255 is a valid latin-1 codepoint.
  - `Atom::from_str(&str) -> Atom` for native Rust call sites
    (infallible: a valid `&str` is always valid UTF-8).
  - Length cap of 255 *characters* per OTP, not bytes; UTF-8 makes
    those non-equal. Construction returns `AtomError::TooLong` past
    the cap.
- **`ModuleRef`** -- a cross-language module reference. Enum keyed
  by source language, carrying enough to reconstruct the canonical
  BEAM atom form on demand. Conversion rules per OTP semantics
  and the respective language compilers' atom-emission contracts:
  - Erlang: `foo` <-> `Atom("foo")`. No transformation; the source
    name is the BEAM atom verbatim.
  - Elixir: `["Foo", "Bar"]` <-> `Atom("Elixir.Foo.Bar")`. The
    Elixir compiler prefixes every module atom with the literal
    `"Elixir."`; we keep that prefix as a canonical part rather
    than implicitly stripping it, so `ModuleRef::Elixir` parts
    always start with `"Elixir"`. Bare-alias inputs (`Foo.Bar`)
    normalise to the prefixed form on construction.
  - Gleam: `["mod", "sub"]` <-> `Atom("mod@sub")`. Gleam's
    compiler emits nested module names joined by `@` (a character
    illegal in unquoted Erlang atoms, used precisely so the
    encoding is unambiguous). Single-segment Gleam modules
    (`gleam_stdlib`) round-trip but contain no `@`, so the
    atom -> parts decode is fallible and returns `None` for them;
    callers that already know the language keep the bare name.
- **`Pid`** -- node atom + `id: u32` + `serial: u32` +
  `creation: u32`, the canonical OTP-26 `NEW_PID_EXT` shape
  (tag 88). Producer crates widen narrower legacy encodings
  (`PID_EXT` tag 103) before constructing a `Pid`; this crate
  carries only the canonical form.
- **`Port`** -- node atom + `id: u64` + `creation: u32`, the
  canonical OTP-26 `V4_PORT_EXT` shape (tag 120). Narrower
  encodings (`NEW_PORT_EXT` tag 89) widen at the producer.
- **`Ref`** -- node atom + `creation: u32` + `ids: [u32; 5]` +
  `len: u8` (in `1..=5`), the canonical OTP-26
  `NEWER_REFERENCE_EXT` shape (tag 90) under `DFLAG_V4_NC` (up
  to 5 ID words). Narrower encodings widen at the producer. The
  fixed-size array keeps the type allocation-free.
- **`NodeName`** -- a validated `name@host` string. Stored as
  `Arc<str>` plus the byte position of the `@` so name and host
  are zero-copy slices. Validation: exactly one `@`, non-empty
  name and host, host matches the OTP-permissive rule (any
  printable byte except whitespace and `@`). Returns
  `NodeNameError` on violation.

Public surface beyond the types: `Atom::as_str`, `Atom::as_bytes`,
the typed `AtomError` and `NodeNameError`, the four module
conversion helpers (`elixir_module_to_erlang_atom`,
`erlang_atom_to_elixir_module`, `gleam_module_to_erlang_atom`,
`erlang_atom_to_gleam_module`), and `Display` / `Debug` impls.

OTP versions targeted: OTP 23+, matching the dist-version-6 stance
of `rizer-erldist` (see `02-roadmap.md` phase 3).

## Out of scope

- **Salsa wiring.** Per ADR 0003 a `rizer-symbols-salsa` adapter
  crate ships when a salsa-based consumer demands it. Foundation
  types here are plain `Send + Sync + 'static` data.
- **ETF encode / decode of these types.** `rizer-etf` owns the
  byte <-> term mapping, including widening legacy forms (`PID_EXT`,
  `NEW_PORT_EXT`, `NEW_REFERENCE_EXT`, `ATOM_EXT`,
  `SMALL_ATOM_EXT`) to the canonical wire shapes carried here.
- **Distribution atom-cache references.** `ATOM_CACHE_REF`
  (tag 82) requires connection state; it lives in `rizer-erldist`
  and is dereferenced before an `Atom` reaches here. Construction
  helpers in `rizer-symbols` accept only resolved bytes.
- **Source-language identities** (function names, type names,
  record names, variable names). Those live with the source crate
  that produces them, keyed on `Atom` where they need cross-crate
  equality.
- **File ids and source-position types.** Not yet earned by a
  consumer. Land in a source crate when forced.
- **Logging, async, or any I/O.** Sans-io per ADR 0002 in spirit
  even though this is not a protocol crate.
- **Provenance metadata on identity types** (originating BEAM,
  originating node, lifecycle). When provenance varies, it lives
  in a side-table on the consuming crate keyed on the shared
  identity. ADR 0004 spells this out.

## Definition of done for v0.1

- All seven types (`Atom`, `ModuleRef`, `Pid`, `Port`, `Ref`,
  `NodeName`, plus the `AtomError` / `NodeNameError`) implemented
  with the surface described above.
- All four module conversion helpers implemented with edge-case
  coverage: Elixir bare-alias normalisation, Elixir double-prefix
  rejection, Gleam single-segment fallible decode, Gleam multi-
  segment round-trip, atoms without language markers (`foo`)
  classified as Erlang.
- Round-trip property tests pass for: latin-1 -> Atom -> latin-1
  encode; UTF-8 -> Atom -> UTF-8 by identity; ModuleRef across
  Erlang / Elixir / Gleam encode-decode; Pid / Port / Ref byte
  layout (decoded by hand from a `term_to_binary` capture).
- Real-fixture test interns every atom from a committed real-BEAM
  atom table and verifies count and content.
- Hash + clone benchmark for `Atom` lands as a Criterion target;
  result documented inline in this scope doc once item 3 closes.
- The two open questions below are answered (interner shape; pid
  ergonomics) with an inline note here pointing at the resolution.
- Layer 1 entry in `xtask/src/main.rs::layer_map`. `cargo build`,
  `cargo clippy --workspace --all-targets -- -D warnings`,
  `cargo test --workspace`, `cargo fmt --check --all`, and
  `cargo xtask check-layers` all green.
- Public API has no `unsafe`, no panics on user input (`panic!`
  reserved for invariant violations per stewardship), no `unwrap`
  in non-test code.

## Performance budget

- Workload: hot in every consumer. Atom equality in tight loops
  (chunk readers, callgraph keys, type-lattice keys), atom hashing
  for `HashMap` keys, atom cloning when threading through APIs.
- Budget: clone is `O(1)` and amortizes to a few cycles.
  Equality is identity comparison after intern. Hashing is a
  single `u64`. Construction (intern lookup + insert) is the
  paid path; the budget there is "single-digit microseconds for
  a fresh atom on a warm interner, sub-microsecond for a hit."
- ModuleRef / Pid / Port / Ref / NodeName clone is also `O(1)`
  (each contains an `Atom` plus fixed-size scalars or an
  `Arc<str>`).
- Benchmarks: Criterion target lands with item 3 (Atom + property
  tests). Re-run on changes to the interner.

## Test strategy

- **Real fixtures.** A handful of compiled BEAMs covering the
  three target languages, including at least one cross-language
  cluster (an Erlang module that calls a Gleam module so the atom
  table contains both naming conventions). Bytes committed
  verbatim under `crates/rizer-symbols/tests/fixtures/`. Until
  the workspace `rizer-fixtures` regeneration tool lands per the
  test-infrastructure note in `02-roadmap.md`, fixtures may be
  borrowed from any other source of real BEAM artefacts and
  committed as bytes here.
- **Property tests.** `proptest` targets:
  - latin-1 round-trip: arbitrary `Vec<u8>` of length 0..=255 ->
    `Atom::from_latin1` -> re-encode -> equals original.
  - UTF-8 round-trip: arbitrary `String` -> `Atom::from_utf8` ->
    `as_bytes` -> equals original UTF-8 bytes.
  - ModuleRef round-trip: arbitrary parts vector per language ->
    encode to atom -> decode -> equals normalised input. Pinned
    edge cases include `Elixir.Foo.Bar` and `Foo.Bar` both
    normalising to `["Elixir", "Foo", "Bar"]` (no double-prefix,
    no missing-prefix), and Gleam single-segment vs multi-segment
    decode behaviour.
  - NodeName: well-formed names round-trip; malformed inputs
    (zero / many `@`, empty parts, whitespace) reject.
- **Differential / cross-implementation tests.** Deferred until
  `rizer-etf` lands the OTP harness; the identity types here have
  no on-the-wire representation independent of `rizer-etf`.
- **Fuzz targets.** Not in v0.1. Atom construction is finite
  (length-capped, single decode rule); ModuleRef conversions are
  pure string manipulation. Revisit if a real consumer surfaces
  a parser shape that warrants fuzzing.

## Runtime stance

Sans-io. Pure data + parsers. `Send + Sync + 'static`. No salsa,
no tokio, no async-std, no logging dependency, no `serde` (a
serde adapter crate is acceptable later if a consumer asks; not
in v0.1).

## Open questions

Both are scheduled for resolution during phase 1 implementation
and the answer will be noted inline above when each lands:

1. **Atom interner shape.** Global lock-free interner (one process-
   wide table, atom IDs as `u32`, `Atom` is a `Copy` newtype) versus
   scoped per-database interner (each consumer owns a session, no
   shared global state). Default-leaning: global lock-free with a
   test-only escape hatch for isolation. Decided during item 3.
2. **`Pid` trusted vs untrusted.** Phantom-typed distinction
   between a `Pid` received from a trusted source (live dist
   connection, signed cookie) and one constructed from parts in
   user code, versus a single type with construction discipline.
   Default-leaning: single type; trust is at the source crate
   that produced it. Decided during the rest-of-phase-1 work.

## Notes on design choices

Three load-bearing decisions, surfaced briefly because the
alternatives are tempting:

- **One `Atom` type, not one per source language.** Splitting
  atoms by language forces every cross-language consumer to
  convert at boundaries. The BEAM shares an atom table across
  languages by design; the crate reflects that. Language flavour
  lives on `ModuleRef`, which names a producer; `Atom` is a
  runtime identity.
- **Hash-cons interner, not salsa.** ADR 0003 keeps foundation
  crates reachable from one-off CLIs and REPLs that have no
  incremental-analysis pipeline.
- **Canonical OTP-26 wide forms for `Pid` / `Port` / `Ref`.**
  Once an identity reaches this crate it is in canonical shape;
  consumers never branch on encoding age.
