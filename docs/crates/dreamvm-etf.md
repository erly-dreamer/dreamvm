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

## Scope

- The `dreamvm_term::Term` <-> `erly_etf::Term` conversion, both table-aware
  (interning) and table-free, for every shape with a DREAM analogue.
- The `term_to_binary` / `binary_to_term` / `binary_to_term_with_opts`
  codec (131-prefix handling, trailing-byte tolerance, `[safe]` prescan, depth
  and size limits) that backs the four `erlang:` ETF BIFs and the distribution
  term-conv wrapper.
- The typed `EtfError` surface for unsupported shapes and malformed bytes.

The concrete API and `EtfError` variants are enumerated under *Surface*; the
BIF behaviour this backs is under *BIF semantics*.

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
- `erly-symbols` -- the canonical identity types (`Atom`, `Pid`, `Port`, `Ref`)
  the conversion reads and rebuilds (ADR 0004).
- `dreamvm-term` (layer 4) -- the in-VM `Term` / `Repr` / `AtomIndex` /
  `FunClosure`.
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
- `binary_to_term_with_opts(&[u8], safe, &AtomTable, DecodeLimits) ->
  Result<Term, EtfError>` -- the `binary_to_term/2` form: safe-mode atom
  prescan plus depth / size limits.
- `binary_to_term_used(&[u8]) -> Result<(Term, usize), EtfError>` -- the
  `binary_to_term/2` `used` form: returns the decoded term and the count of
  input bytes consumed (version byte + term body, excluding trailing bytes).
  For a COMPRESSED_EXT payload the count is the *compressed* outer length, not
  the decompressed size, matching OTP's `ERTS_DIST_EXT_BTT_USED`.
- `prescan_atoms_safe(&[u8], &AtomTable)` and `DecodeLimits` -- the safe-mode
  prescan and the limit knobs, re-exported for the BIF layer.

## Map key ordering (BEAM-compat boundary)

OTP's NON-deterministic map encoding emits keys in *internal hash order*
(atom-id order for atom keys, HAMT-hash order for >32-entry maps) -- not term
order, not insertion order, and not reproducible across node restarts. Under
`term_to_binary(M, [deterministic])` OTP emits canonical *term order* instead
(`external.c` `enc_term` MAP_DEF sorts under `DFLAG_DETERMINISTIC`).

DREAM always emits term-sorted map keys (the `dreamvm-term` map invariant), so
its `term_to_binary` output is byte-identical to OTP's `[deterministic]` form
for every map, and DREAM's `deterministic` option is a validated no-op. DREAM
does NOT replicate OTP's non-deterministic hash order: byte-matching it would
require forking OTP's atom-id and HAMT hash functions, whose output is
runtime-dependent and unspecified. This is a permanent, principled boundary, not
a deferred gap -- the term-sorted form is the only portable/specified ordering
and round-trips through any decoder. Pinned by
`tests/term_to_binary_otp_golden.rs` and `tests/term_to_binary_map_order.rs`
against OTP-29.0.1 golden bytes.
- `EtfError` -- six variants: `UnsupportedTermShape { reason }` (shapes with no
  analogue), `Decode(erly_etf::DecodeError)` (malformed bytes),
  `AtomTableCapExceeded` (intern cap hit on the dist path), `SafeAtomRejected
  { name }` ([safe] saw a novel atom), `DepthLimitExceeded { depth, max }`, and
  `SizeLimitExceeded { size, max }`.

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
- **NativeRecord (RECORD_EXT, tag 67)**: a DREAM native record round-trips
  `ReprView::NativeRecord` <-> `EtfTerm::NativeRecord`. Encode maps the
  canonical `AtomIndex` module / name / field-name atoms and the
  definition-ordered field values into `erly-etf`'s `write_native_record`
  (tag, `u32` field count, `is_exported` byte, module atom, name atom,
  field-name atoms, values -- all definition order, `external.c` `enc_term`
  RECORD_DEF arm). Decode rebuilds the self-describing instance from the wire
  bytes alone (no loaded definition needed, `external.c:5236`). Pinned by a
  conv round-trip test plus the interp `term_to_binary` byte-match against
  OTP 29.0.1 (`dreamvm-interp/tests/native_records_cross_module.rs`).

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

The four BIFs are thin option-parsers over this crate's `term_to_binary` /
`binary_to_term` / `binary_to_term_with_opts` surface:

- `term_to_binary/1` -> a binary in the 131-prefixed external format.
- `term_to_binary/2` -> accepts `{minor_version, V}` (`V` in `0..=2`, default 1)
  and `compressed` / `{compressed, L}` (`L` in `0..=9`). Options are validated
  (badarg on anything unsupported, out-of-range value, or improper list). Real
  zlib compression is wired in `dreamvm-bif-erlang` (`term_to_binary.rs`): when
  `compressed` is requested and profitable, the BIF frames the output as
  `131 | COMPRESSED_EXT(80) | u32 uncompressed-len | deflated`, falling back to
  the uncompressed form when compression does not shrink the payload (matching
  OTP). The raw-bytes builder here (`codec::term_to_binary`) always emits
  uncompressed; compression is a BIF-layer concern, not part of this crate's
  surface.
- `binary_to_term/1` -> the decoded term; malformed / truncated bytes (including
  a bad version prefix) raise `badarg`. Trailing bytes after the first complete
  term are silently ignored, matching OTP.
- `binary_to_term/2` -> accepts `[safe]`, `{max_term_depth, N}`, and
  `{max_term_size, M}` (`[]` / no options behaves like `binary_to_term/1`); any
  other option is `badarg`. `safe` is **enforced**: a prescan over the raw ETF
  bytes rejects (`SafeAtomRejected`) any atom, including atoms inside compressed
  payloads, funs, and reference / pid / port node names, that is not already in
  the node atom table, mirroring OTP's `erts_atom_get` (lookup-only) under
  `ERTS_DIST_EXT_BTT_SAFE`. The depth and size caps are DREAM-specific knobs
  (OTP's analogues are the implicit C-stack bound and the 32 MB COMPRESSED_EXT
  guard).

OTP source of truth: `erts/emulator/beam/external.c` `term_to_binary_1` /
`term_to_binary_2` (option loop) and `binary_to_term_1` / `binary_to_term_2`
(`am_safe`, `binary2term_prepare` for the decompress-first pipeline).

## Differential oracle (ADR 0008)

The wire format itself is owned and oracle-tested by `erly-etf`
(`crates/erly-etf/tests/fixtures/etf_oracle.toml`). `dreamvm-etf` adds no new
wire bytes; it bridges representations and round-trips through erly-etf's
prefixed codec. The crate's own unit tests cover round-trip equivalence
(encode -> decode preserves the term) for the shapes it converts, the 131-prefix
assertion, malformed-bytes -> error, the safe-mode prescan (including atoms
nested inside funs and pid node names), and the depth / size limits.

For the BEAM-visible shapes whose wire bytes this crate selects -- fun encoding
in particular -- the tests bake in OTP-29.0.1 golden byte vectors verified
against the pinned OTP (`round_trip_external_fun` asserts the exact EXPORT_EXT
bytes `term_to_binary(fun erlang:length/1)` produces; the NEW_FUN_EXT and
EXPORT_EXT bytes were also fed back through OTP's `binary_to_term` to confirm
OTP accepts DREAM's output). Cross-version tag-selection golden assertions also
ride `dreamvm-distribution::tests::etf_cross_version_roundtrip`, which exercises
this crate's conversion through the delegating wrapper.

## Supported shapes

`Export` (EXPORT_EXT, external `fun M:F/A`) and `NewFun` (NEW_FUN_EXT, local
closures) decode to `Repr::Fun`, and `Repr::Fun` encodes back. External funs
always encode (module / function / arity suffice). A local closure needs its
16-byte MD5 `uniq` (`FunClosure.new_uniq`) and creator pid
(`FunClosure.creator`) to emit a faithful NEW_FUN_EXT; a closure missing either
is an `UnsupportedTermShape` error rather than a fabricated term. The
ETF-decoded fun carries `fun_label = u32::MAX` (resolve-at-call sentinel) like
the loader's literal-table lowering.

`Port` round-trips via `Repr::Port` <-> `EtfTerm::Port` as V4_PORT_EXT
(tag 120); erly-etf widens the legacy NEW_PORT_EXT (tag 89) to the V4 shape on
decode. Encode, decode, and the full `term_to_binary` / `binary_to_term`
round-trip are wired and tested.

## Out of scope

### Out of domain

- Wire encode/decode of `erly_etf::Term` -- owned by `erly-etf` (layer 2), not
  duplicated here. This crate bridges `erly_etf::Term` <-> `dreamvm_term::Term`
  and prefixes/decodes the 131 version byte; the byte-level tag emission is
  erly's.
- Shapes DREAM cannot represent as a term -- `UnsupportedTermShape`:
  the internal sentinels `NonValue` / `MatchContext` (never serialisable) and
  `Resource` (OTP: not distributable). (`BitBinary` and `NativeRecord` are both
  supported -- BIT_BINARY_EXT tag 77 and RECORD_EXT tag 67 respectively.)

## Definition of done

- `dream_to_etf` / `etf_to_dream` and the `term_to_binary` / `binary_to_term`
  codec convert every shape with a DREAM analogue (nil, integers, floats, atoms,
  pids, ports, refs, tuples, proper/improper lists, binaries, maps, bigints,
  funs) losslessly and emit the OTP-canonical wire tags for each.
- `binary_to_term_with_opts` enforces `[safe]` (atom prescan), depth, and size
  limits.
- Shapes with no analogue surface as a typed `EtfError`, never a panic.
- The fun-encoding wire bytes are pinned to OTP-29.0.1 golden vectors.

## Performance budget

No standalone benchmark target. The crate is a thin allocating bridge over
`erly-etf`'s codec; its cost is dominated by erly-etf's encode/decode (which
carries the wire-format benchmark) plus one term-tree walk per direction. The
safe prescan and depth/size checks are single linear passes over the raw bytes,
bounded by payload length. No hot-path claim is made here; if ETF conversion
ever shows on a profile, the benchmark lives with the wire codec in `erly-etf`.

## Test strategy

Constructed-input round-trip tests for every converted shape (the conversion is
DREAM-internal plumbing over erly-etf's already-oracle-tested wire codec, so
constructed terms are the right granularity). Fun encoding additionally pins
OTP-29.0.1 golden byte vectors (`round_trip_external_fun`) verified by feeding
DREAM's output back through OTP's `binary_to_term`. The safe prescan, depth, and
size limits have direct behavioural tests, including atoms nested inside funs and
pid node names. A fuzz target (`fuzz/decode_etf.rs`) enforces the resilience
guarantee that malformed bytes never panic.

## Runtime stance

Sans-io and synchronous. Pure term-tree transforms and byte-slice scans; no
tokio, no I/O, no blocking. Runs inside the plain `BifFn` shim (no atom table in
scope) on the table-free path and on the scheduler thread without yielding.
