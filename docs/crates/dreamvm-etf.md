# dreamvm-etf

Status: ready
Milestone: v0.4 (B.5)
Layer: 5 (see `crates/xtask/src/main.rs::layer_map`)

## What this crate is

The single home for DREAM-term <-> Erlang external-term-format (ETF)
conversion, plus the `term_to_binary` / `binary_to_term` codec built on top of
it.

`erly-etf` (layer 2) owns the ETF wire encode/decode against `erly_etf::Term`.
`dreamvm-etf` owns the bridge between `erly_etf::Term` and DREAM's in-VM
`dreamvm_term::Term`, and the 131-version-prefixed external-format codec the
`erlang:` BIFs and the distribution layer both need.

## Why it exists (the layering it resolves)

The DREAM-Term <-> `erly_etf::Term` conversion (`dream_to_etf` / `etf_to_dream`)
used to live in `dreamvm-distribution::term_conv` at layer 8. That blocked
`erlang:term_to_binary/1,2` and `binary_to_term/1,2` -- the BIFs live in
`dreamvm-bif-erlang` at layer 6 and cannot depend upward on layer 8. The BIFs
were simply missing as a result, which blocks Phoenix (ETS storage of arbitrary
terms, distributed RPC, serialised state all route through these BIFs).

`dreamvm-etf` sits at layer 5, below both consumers:

- `dreamvm-bif-erlang` (layer 6) -- the four codec BIFs.
- `dreamvm-distribution` (layer 8) -- its `term_conv` module now delegates here
  and maps the error type, so its call sites and tests are unchanged.

## Layer and dependencies

Layer 5. Dependencies:

- `erly-etf` (layer 2) -- the wire codec and `erly_etf::Term`.
- `dreamvm-term` (layer 4) -- the in-VM `Term` / `Repr` / `AtomIndex`.
- `dreamvm-atom-table` (layer 5, same-layer DAG) -- atom interning for the
  table-aware decode path.

The same-layer dependency on `dreamvm-atom-table` is acyclic (nothing at layer 5
depends back on `dreamvm-etf`), which the erly-equivalent same-layer-DAG rule
permits.

## Surface

- `dream_to_etf(&Term, &AtomTable) -> Result<EtfTerm, EtfError>` and
  `etf_to_dream(&EtfTerm, &AtomTable) -> Result<Term, EtfError>` -- the
  canonical table-aware conversion. The distribution layer uses these; the
  `&AtomTable` decode path interns atoms into the node atom table.
- `term_to_binary(&Term) -> Result<Vec<u8>, EtfError>` and
  `binary_to_term(&[u8]) -> Result<Term, EtfError>` -- the 131-prefixed
  external-format codec, built on table-free conversions (see below).
- `EtfError` -- `UnsupportedTermShape { reason }` for shapes with no analogue,
  `Decode(erly_etf::DecodeError)` for malformed bytes.

## Atom handling: table-aware vs table-free

A `dreamvm_term::AtomIndex` carries its canonical `erly_symbols::Atom` directly
(ADR 0004); atom equality, ordering, and MFA dispatch all key off that canonical
`Atom`, never the packed table index. This gives two correct decode strategies:

- **Table-aware** (`etf_to_dream`): interns each decoded atom name into a node
  `AtomTable`, so the resulting index resolves via `AtomTable::by_index`. The
  distribution layer needs this (decoded atoms land in mailboxes).
- **Table-free** (used internally by `binary_to_term`): builds atoms via
  `AtomIndex::pack(a, 0, 0)` straight from the canonical identity. This is what
  lets the codec run inside `dreamvm-bif-erlang`'s plain `BifFn` shim, which has
  no `AtomTable` in scope. The decoded atom is identity-equal to a
  table-interned one; only `by_index` lookup is meaningless for it, which the
  BIF path never uses.

Encoding never needs a table either way: the atom name is read from
`idx.atom()`. `dream_to_etf` keeps the `&AtomTable` parameter purely for API
symmetry and to leave the distribution call sites untouched.

## Carried-over correctness invariants

- **DRIFT-1 fix**: `Repr::Int` in `0..=255` encodes as `EtfTerm::SmallInteger`
  (SMALL_INTEGER_EXT, tag 97), not `Integer` (INTEGER_EXT, tag 98). OTP source:
  `erts/emulator/beam/external.c` SMALL_DEF (`if ((Uint)val < 256)`). Values
  outside that range stay INTEGER_EXT (sint32) or fall through to the bignum
  encoding.
- **NativeRecord defensive arm**: `EtfTerm::NativeRecord` (erly's OTP-29 native
  record extension, tag 67 RECORD_EXT) is a defensive `UnsupportedTermShape`
  error on decode -- DREAM does not consume native records.

## Maps (additive over the old distribution copy)

The distribution copy rejected maps (`UnsupportedTermShape`) at v0.3 because no
control-message payload carried them. `dreamvm-etf` converts maps in both
directions: `term_to_binary` of arbitrary terms (Phoenix's headline use) needs
them, and OTP treats maps as distributable. Decode normalises map pairs into
term-sorted key order with last-write-wins on duplicate keys, the DREAM map
invariant (mirrors `dreamvm-bif-maps::make_map_from_unsorted`, reimplemented
locally because that helper is at layer 6). OTP source:
`erts/emulator/beam/external.c` MAP_EXT arms and `erl_map.c`
`flatmap_from_validated_list`. No distribution test asserted the old reject
behaviour, so this is a strictly additive widening.

## BIF semantics (`dreamvm-bif-erlang`, B.5)

The four BIFs are thin option-parsers over this crate:

- `term_to_binary/1` -> a binary in the 131-prefixed external format.
- `term_to_binary/2` -> accepts `{minor_version, V}` (`V` in `0..=2`, default 1)
  and `compressed` / `{compressed, L}` (`L` in `0..=9`). Options are validated
  (badarg on anything unsupported, out-of-range value, or improper list) but do
  not change the emitted bytes: **compression is deferred**. DREAM always emits
  uncompressed output, which OTP's `binary_to_term` decodes regardless of
  whether `compressed` was requested -- a size-only divergence, documented here
  and tracked as a follow-up.
- `binary_to_term/1` -> the decoded term; malformed / truncated bytes (including
  a bad version prefix) raise `badarg`.
- `binary_to_term/2` -> accepts `[safe]` (and `[]`); any other option is
  `badarg`. The `safe` restriction is **parsed but not enforced** (BEAM-parity
  gap); rejecting terms that create new atoms or external funs/refs is a v0.6-IN
  BEAM-compat item (the `[safe]` flag is a BEAM correctness feature, not
  multi-tenant infrastructure).

OTP source of truth: `erts/emulator/beam/external.c` `term_to_binary_1` /
`term_to_binary_2` (option loop) and `binary_to_term_1` / `binary_to_term_2`
(`am_safe`).

## Differential oracle (ADR 0008)

The wire format itself is owned and oracle-tested by `erly-etf`
(`crates/erly-etf/tests/fixtures/etf_oracle.toml`). `dreamvm-etf` adds no new
wire bytes; it bridges representations and round-trips through erly-etf's
prefixed codec. Coverage here is round-trip equivalence (encode -> decode
preserves the term) across every supported shape, the 131-prefix assertion, and
malformed-bytes -> error. The byte-level tag-selection golden assertions live in
`dreamvm-distribution::tests::etf_cross_version_roundtrip`, which exercises this
crate's conversion through the delegating wrapper.

## Scope boundaries

- Wire encode/decode of `erly_etf::Term` -> owned by `erly-etf`, not duplicated
  here.
- Real zlib compression for `term_to_binary/2 [compressed]` -> v0.6-IN
  (BEAM parity); the BIF accepts the option and emits uncompressed.
- `safe` enforcement for `binary_to_term/2` -> v0.6-IN (BEAM parity);
  see the BIF semantics section above.
- Shapes with no DREAM analogue (`BitBinary`, `Export`, `NewFun`,
  `AtomCacheRef`, inbound `Port`, `NativeRecord`) -> `UnsupportedTermShape`.
- **Port serialization** (post-v0.4 residual). `Repr::Port` returns
  `UnsupportedTermShape` from `conv.rs`; `term_to_binary` cannot emit the
  OTP `V4_PORT_EXT` (tag 120) form. The Pid+Ref roundtrip is wired and
  tested (NEW_PID_EXT / NEWER_REFERENCE_EXT); the Port roundtrip test is
  `#[ignore]`'d. v0.6-IN (BEAM parity; trigger: `dreamvm-port` wire
  integration).
