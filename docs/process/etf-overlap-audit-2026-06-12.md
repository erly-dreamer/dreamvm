# dreamvm-etf vs erly-etf overlap audit

Date: 2026-06-12
Author: agent-slot-4 (research-only pass; no code changed)

## Context

`docs/process/backlog.md` carries this note under "Crates to audit":

> dreamvm-etf vs erly-etf overlap. DREAM ships `dreamvm-etf` alongside the
> `erly-etf` it consumes. Why both? Research thread: walk dreamvm-etf exports
> and decide per-symbol: upstream / DREAM-side / merge into dreamvm-distribution.
> Not blocking v0.6 but worth a clean-up pass when other distribution work
> touches it.

ADR 0004 policy: identity + format primitives live once in erly; DREAM wraps
but does not fork.

---

## Surface comparison

### erly-etf public API (`/home/devuser/projects/erly/crates/erly-etf/src/lib.rs`)

Wire codec layer (layer 2, erly workspace):

```
// Wire codec
decode_with_prefix(&[u8]) -> Result<erly_etf::Term, DecodeError>
decode_term(&[u8]) -> Result<(erly_etf::Term, &[u8]), DecodeError>
decode_term_resolving_cache_refs(&[u8], &[Atom]) -> Result<(erly_etf::Term, &[u8]), DecodeError>
encode_term(&erly_etf::Term, &mut Vec<u8>)
encode_with_prefix(&erly_etf::Term) -> Vec<u8>

// Format probe
probe(&[u8]) -> bool

// Error
DecodeError (enum, ~22 variants)

// Term type
Term (enum: SmallInteger, Integer, BigInt, Float, Atom, Tuple, Nil, List,
      Binary, BitBinary, Map, NativeRecord, Pid, Port, Reference, Export, NewFun)
BigInt { sign: Sign, digits: Vec<u8> }
EtfFloat (newtype f64, bit-equal Eq/Hash, TryFrom<f64>)
BitBinary (bytes + bits_in_last_byte, validated constructor)
Sign (Positive | Negative)
Export { module: Atom, function: Atom, arity: u8 }
NewFun { size, arity, uniq, index, module, old_index, old_uniq, pid, free_vars }
NativeRecord { module, name, is_exported, fields }
NonFiniteFloatError
InvalidBitCountError

// Diagnostic / extraction helpers (term_shape.rs)
TermDescription (enum)
describe_term(&Term) -> TermDescription
term_to_u64(&Term) -> Option<u64>
term_to_i64(&Term) -> Option<i64>
etf_map_get_atom_strict(&[(Term,Term)], &str) -> Result<Option<Atom>, TermDescription>
expect_atom(&Term) -> Result<Atom, TermDescription>
expect_bool(&Term) -> Result<bool, TermDescription>
expect_nonneg_integer(&Term) -> Result<u64, TermDescription>
expect_list_ref(&Term) -> Result<&[Term], TermDescription>
expect_tuple_ref(&Term, usize) -> Result<&[Term], TermDescription>
expect_pid(&Term) -> Result<Pid, TermDescription>
decode_string(&Term) -> Result<String, TermDescription>
```

### dreamvm-etf public API (`crates/dreamvm-etf/src/lib.rs`)

Bridge + codec layer (layer 5, DREAM workspace):

```
// DREAM-Term <-> erly-etf::Term conversion
dream_to_etf(&dreamvm_term::Term, &AtomTable) -> Result<erly_etf::Term, EtfError>
dream_to_etf_unindexed(&dreamvm_term::Term) -> Result<erly_etf::Term, EtfError>
etf_to_dream(&erly_etf::Term, &AtomTable) -> Result<dreamvm_term::Term, EtfError>
etf_to_dream_unindexed(&erly_etf::Term) -> Result<dreamvm_term::Term, EtfError>

// 131-prefixed external-format codec (wraps conversion + erly-etf encode/decode)
term_to_binary(&dreamvm_term::Term) -> Result<Vec<u8>, EtfError>
binary_to_term(&[u8]) -> Result<dreamvm_term::Term, EtfError>
binary_to_term_with_opts(&[u8], bool, &AtomTable, DecodeLimits) -> Result<dreamvm_term::Term, EtfError>

// Atom prescan / intern (safe-mode BIF support)
prescan_atoms_safe(&[u8], &AtomTable) -> Result<(), EtfError>
intern_atoms(&[u8], &AtomTable) -> Result<(), EtfError>

// Limits struct
DecodeLimits { max_depth: u32, max_size_bytes: usize }

// Error
EtfError (enum: UnsupportedTermShape, Decode(erly_etf::DecodeError),
          AtomTableCapExceeded, SafeAtomRejected { name },
          DepthLimitExceeded { depth, max }, SizeLimitExceeded { size, max })
```

---

## Consumers of dreamvm-etf in the workspace

Confirmed by `grep -r "dreamvm_etf::" --include="*.rs"`:

| Consumer | What it uses |
|---|---|
| `dreamvm-bif-erlang` (layer 6) | `term_to_binary`, `binary_to_term`, `binary_to_term_with_opts`, `intern_atoms`, `DecodeLimits`, `dream_to_etf_unindexed` (for io_format) |
| `dreamvm-distribution` (layer 8) | `etf_to_dream`, `dream_to_etf`, `etf_to_dream` (router), `EtfError` |
| `dreamvm-interp` (layer ~7) | `etf_to_dream` (literal table lowering) |
| `dreamvm-sched` (layer ~9) | `dream_to_etf`, `etf_to_dream` (application/boot controllers) |
| `dreamvm-config` (layer ~9) | `etf_to_dream`, `EtfError` |
| `dreamvm-ets` (layer ~7) | `term_to_binary`, `binary_to_term` (ETS BIF tests) |

The layering is the raison d'etre: `dreamvm-bif-erlang` is at layer 6 and
cannot depend upward on `dreamvm-distribution` (layer 8). `dreamvm-etf` at
layer 5 is the single shared home that both can reach.

---

## Per-symbol disposition table

| Symbol | What it does | erly-etf equivalent? | Classification | Rationale |
|---|---|---|---|---|
| `dream_to_etf` | Convert `dreamvm_term::Term` -> `erly_etf::Term` (table-aware, for dist) | None | DREAM-SIDE JUSTIFIED | Bridges two distinct type systems: `dreamvm_term::Term` carries DREAM-specific variants (`Repr::HamtMap`, `Repr::NonValue`, `Repr::MatchContext`, `Repr::Resource`, `Repr::BigInt` via `num_bigint`). erly-etf has no knowledge of these; the conversion is inherently DREAM-internal. |
| `dream_to_etf_unindexed` | Same conversion, table-free path | None | DREAM-SIDE JUSTIFIED | Needed so `io_format.rs` and the `term_to_binary` codec path can run without an `AtomTable` in scope. The two-path design is a DREAM-specific layering consequence. |
| `etf_to_dream` | Convert `erly_etf::Term` -> `dreamvm_term::Term` (table-aware, interns atoms) | None | DREAM-SIDE JUSTIFIED | Same justification as `dream_to_etf`. Atom interning into the node `AtomTable` (with `AtomTableCapExceeded` detection) is a DREAM runtime concern; erly-etf rightly has no node-table concept. |
| `etf_to_dream_unindexed` | Same conversion, table-free, for `binary_to_term` BIF path | None | DREAM-SIDE JUSTIFIED | Table-free path for the `BifFn` shim. DREAM-specific. |
| `term_to_binary` | `dreamvm_term::Term` -> 131-prefixed ETF bytes | `encode_with_prefix(&erly_etf::Term)` exists, but takes `erly_etf::Term` not `dreamvm_term::Term` | DREAM-SIDE JUSTIFIED | This is a thin composition of `dream_to_etf_unindexed` + `erly_etf::encode_with_prefix`. It is DREAM-specific glue, not a fork of the wire codec. The wire emission is 100% delegated to erly-etf. |
| `binary_to_term` | 131-prefixed ETF bytes -> `dreamvm_term::Term` with trailing-bytes tolerance | `decode_with_prefix` exists but rejects trailing bytes (`TrailingBytes` error); no `dreamvm_term::Term` output | DREAM-SIDE JUSTIFIED | OTP `binary_to_term/1` silently ignores trailing bytes; erly-etf's `decode_with_prefix` fails on them. DREAM's version wraps `erly_etf::decode_term` and discards the tail. Also outputs `dreamvm_term::Term` not `erly_etf::Term`. Not a fork of wire logic. |
| `binary_to_term_with_opts` | Same as above + safe-mode prescan + depth/size limits | None | DREAM-SIDE JUSTIFIED | Implements `erlang:binary_to_term/2` BIF semantics. Depends on `prescan_atoms_safe` and `DecodeLimits` which are DREAM-specific. |
| `prescan_atoms_safe` | Single-pass byte walk over raw ETF payload rejecting unknown atoms | None | DREAM-SIDE JUSTIFIED | Implements OTP's `ERTS_DIST_EXT_BTT_SAFE` check (`erts_atom_get` lookup-only). Requires `&AtomTable` (DREAM-side node table). This is BEAM BIF semantics glue, not a generic ETF primitive. A note below discusses the `[safe] + COMPRESSED` gap. |
| `intern_atoms` | Single-pass byte walk interning every atom name into the node table | None | DREAM-SIDE JUSTIFIED | Implements OTP's non-safe decode `erts_atom_put` behaviour so that a non-safe `binary_to_term/1` followed by a safe decode of the same atom succeeds. Requires `&AtomTable`. DREAM-specific. |
| `DecodeLimits` | `{ max_depth: u32, max_size_bytes: usize }` | None | DREAM-SIDE JUSTIFIED | DREAM-specific tunable caps for `binary_to_term/2` options `{max_term_depth, N}` and `{max_term_size, M}`. erly-etf has a fixed internal `DEPTH_CAP = 1024` that is not surfaced as a public per-call parameter. |
| `EtfError` | Error enum with DREAM-specific variants: `UnsupportedTermShape`, `Decode(erly_etf::DecodeError)`, `AtomTableCapExceeded`, `SafeAtomRejected`, `DepthLimitExceeded`, `SizeLimitExceeded` | `erly_etf::DecodeError` is wrapped in the `Decode` variant | DREAM-SIDE JUSTIFIED | `UnsupportedTermShape` (for DREAM-side variants with no ETF analogue), `AtomTableCapExceeded` (node-table flooding protection), `SafeAtomRejected` (BIF [safe] mode), `DepthLimitExceeded`, `SizeLimitExceeded` are all DREAM-specific. The `Decode` variant wraps erly's error rather than duplicating it. No fork. |

**Totals:** 11 DREAM-SIDE JUSTIFIED, 0 DUPLICATE, 0 SHOULD-MERGE, 0 SHOULD-UPSTREAM.

---

## ADR 0004 policy violations

None found.

ADR 0004 says: identity types live once in `erly-symbols`; DREAM wraps in
`dreamvm-term` but does not fork. The overlap question is whether `dreamvm-etf`
forks any *generic ETF logic* from `erly-etf`.

It does not. The wire codec (tag constants, byte layout, encode/decode of every
ETF tag) is entirely owned by `erly-etf`. `dreamvm-etf` calls
`erly_etf::encode_with_prefix`, `erly_etf::decode_term`, and
`erly_etf::decode_with_prefix` and never reimplements any of that logic.

The atom prescan (`walk_atoms` / `prescan_atoms_safe` / `intern_atoms` in
`crates/dreamvm-etf/src/codec.rs`) is the one place where `dreamvm-etf`
navigates raw ETF bytes directly, using its own tag constant table. This *looks*
like a duplication of erly-etf internals but is not a policy violation:

- erly-etf intentionally does not expose this operation. The safe-atom check
  requires a `dreamvm_atom_table::AtomTable` (a DREAM runtime type) and runs a
  pre-decode pass for BIF [safe] semantics -- concerns that have no place at
  erly's layer-2 format crate.
- The tag constants in `codec.rs` are numeric literals from the OTP ETF spec
  (`erts/emulator/beam/external.h`), not copied from erly-etf internals (they
  are `pub(crate)` constants in erly-etf's `decode.rs` / `encode.rs` anyway).
  Using the same spec values is not forking.
- The scope doc for `dreamvm-etf` (`docs/crates/dreamvm-etf.md`) notes that
  the `[safe] + COMPRESSED_EXT` gap is a tracked residual that *would* need an
  `erly-etf` decompress helper to close -- that is an active recognition that
  erly-etf should own the COMPRESSED framing and DREAM should not duplicate it.

---

## Overall disposition

**Keep `dreamvm-etf` as a thin, justified bridge. No retirement or merge action
warranted.**

The crate exists to solve a concrete layering problem: `dreamvm-bif-erlang`
(layer 6) and `dreamvm-distribution` (layer 8) both need `dreamvm_term::Term`
<-> ETF conversion, but bif-erlang cannot depend upward on distribution.
`dreamvm-etf` at layer 5 is the correct home. This is documented in
`crates/dreamvm-etf/src/lib.rs` lines 1-16 and in the scope doc.

Every public symbol is DREAM-side justified: either it bridges two distinct type
systems (`dreamvm_term::Term` <-> `erly_etf::Term`) or it implements
BEAM BIF semantics that depend on the DREAM node atom table (`[safe]`, limits,
`intern_atoms`). None of the wire codec logic is duplicated from erly-etf.

The crate is already lean: four source files, no extraneous public surface, and
the scope doc explicitly marks the `[safe] + COMPRESSED` residual as needing an
`erly-etf` helper rather than a local workaround.

---

## Hyrum's Law / erly-etf 1.0 risk

The backlog note calls out Hyrum's Law: erly-etf is an erly 1.0 candidate and
DREAM's wrappers should be clean before it freezes.

Current state is good:

- `dreamvm-etf` depends on `erly-etf`'s public API only (`encode_with_prefix`,
  `decode_term`, `erly_etf::Term` variants, `erly_etf::DecodeError`). It does
  not use any `pub(crate)` internals.
- `EtfError::Decode` wraps `erly_etf::DecodeError` via `#[from]`; a change to
  `DecodeError`'s variant set would surface as a compile error (good: forces
  explicit update, not silent mismatch).
- The one boundary worth watching: `EtfError::Decode(erly_etf::DecodeError::Truncated)`
  is used as a proxy error in `intern_atoms` and the prescan (two call sites in
  `codec.rs` lines ~174 and ~222). If erly-etf adds a more specific truncation
  variant, those two call sites should be updated to the more specific one.
  Low risk, easy to fix.

No API freeze concerns beyond the two `Truncated` call sites above.

---

## DREAM-internal overlap note: `prescan` byte-walking vs. erly-etf's decoder

`codec.rs` contains a `term_byte_width` function and a `walk_atoms` function
that navigate raw ETF bytes. A reader could ask: "should erly-etf expose a byte
walker?" The answer documented in `docs/crates/dreamvm-etf.md` (Out of scope,
`[safe] + COMPRESSED` residual) is: for the COMPRESSED path, yes -- DREAM's
prescan conservatively rejects COMPRESSED payloads because it cannot decompress
them internally. Closing that gap needs an `erly-etf` decompress helper.

That is a backlog-tracked improvement, not a current violation. The current
conservative reject-COMPRESSED behaviour is BEAM-compatible for the typical
`[safe]` callers (real-world `[safe]` decoders do not send compressed payloads).

---

## Follow-up refactor warranted?

No immediate refactor needed. The crate is already a clean justified bridge.

One small follow-up is worth noting when someone is already in this area:

- The `COMPRESSED_EXT` gap in the [safe] prescan. When it matters enough to
  close, the fix is to add a `decompress_etf_payload(&[u8]) -> Result<Vec<u8>,
  DecodeError>` helper in erly-etf (or expose the existing `flate2` inflate
  path) and call it from `dreamvm-etf`'s prescan before scanning the inflated
  bytes. Estimated size: 10-20 lines in erly-etf + 5-10 lines in `codec.rs`.
  Already tracked in the project backlog.

No ADR is needed; no crate boundary changes are needed; no symbols move.

---

## Self-audit checklist

- [x] Read both surfaces in full (erly-etf `src/lib.rs`, `src/term.rs`,
  `src/decode.rs` header, `src/encode.rs` header, `src/probe.rs`,
  `src/term_shape.rs`, `src/error.rs`; dreamvm-etf `src/lib.rs`, `src/conv.rs`,
  `src/codec.rs`, `src/error.rs`).
- [x] Read both scope docs (`docs/crates/dreamvm-etf.md`,
  `/home/devuser/projects/erly/docs/crates/erly-etf.md`).
- [x] Verified every consumer of `dreamvm_etf::` in the workspace.
- [x] Every classification is backed by reading the actual code, not by name
  inference.
- [x] No refactor manufactured: the conclusion ("clean bridge, no action") is
  supported by the evidence, not by a desire to avoid work.
- [x] Uncertainties: none material. The COMPRESSED prescan gap is documented
  and already tracked.
