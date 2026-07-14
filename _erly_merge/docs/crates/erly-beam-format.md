# erly-beam-format

Status: ready
Release: v0.1
Layer: 2 (see xtask layer map; depends on `erly-symbols`, `erly-etf`)

## What this crate is

The BEAM file reader and writer. Takes the bytes of a `.beam` file
and produces a typed `ParsedBeam` indexed by chunk id, with
structural decoders for the chunks the toolbox needs and raw
borrowed-slice access for the ones it does not. The IFF container
is the EA IFF 1985 form whose layout is documented in OTP's
`lib/stdlib/src/beam_lib.erl` and `lib/compiler/src/beam_asm.erl`;
we implement against those references directly.

This crate is the BEAM-file leg of the toolbox. Every consumer that
needs to inspect a compiled module -- HCR safety analysis, beam
diff, release introspection, the cluster explorer when it walks a
remote node's loaded modules -- enters through this crate. It sits
at layer 2 alongside `erly-etf` (per ADR 0009 same-layer DAGs
are allowed; the BEAM-format -> ETF consumption is one-way); per
ADR 0002 it is sans-io.

## Scope

A `ParsedBeam` value holding a chunk index plus pre-decoded atom
table, plus a small surface of structural decoders for the chunks
that carry typed shape.

**Format probe (ADR 0018).** `pub fn probe(bytes: &[u8]) -> bool`
checks `bytes[0..4] == b"FOR1"` AND `bytes[8..12] == b"BEAM"`,
length-guarded (minimum 12 bytes). Byte-level; never allocates;
reuses the same two-field guard as `ParsedBeam::parse` step 1.

- **IFF container.** `ParsedBeam::parse(&[u8]) -> Result<ParsedBeam,
  BeamError>` validates the `FOR1 / size / BEAM` header, walks
  chunks (4-byte ASCII id, big-endian `u32` size, payload, 0..3
  zero-byte pad to 4-byte alignment), and rejects malformed input
  with typed errors (truncation, invalid magic, non-ASCII chunk id,
  chunk size exceeding form size, bad form size). Chunk payloads
  are borrowed slices into the input buffer; the parsed value
  borrows for its lifetime. Trailing bytes after the declared FOR1
  form size are silently ignored. This is the IFF-spec-correct
  behaviour but diverges from `beam_lib:scan_beam2` which reads
  chunks until EOF regardless of the declared form size
  (`lib/stdlib/src/beam_lib.erl:959-963` binds `_Size` and
  `scan_beam` continues per `file:pread` until eof). In practice
  well-formed OTP-compiled BEAMs have no trailing bytes; the
  divergence affects only malformed or padded inputs which the
  trust model treats as out of scope.
- **Atom table.** The `AtU8` chunk (UTF-8 atoms, modern) is
  pre-decoded into a `Vec<Atom>` keyed by 1-based index at parse
  time, since every other chunk that names atoms references them
  by index. Two on-wire layouts coexist:
  - **Classic form** (OTP 27 and earlier, or OTP 28+ compiled
    with `no_long_atoms`): leading 32-bit unsigned count, then
    `<<Len:8, Name:Len/binary>>` per atom.
  - **Long-form** (OTP 28+ default): the 32-bit count word is
    *negative* when interpreted as `i32`; the absolute value is
    the atom count, and each name length uses BEAM's
    variable-length tag-u encoding from `decode_arg_val/1` in
    `lib/stdlib/src/beam_lib.erl`. The encoding lifts the per-
    atom-name length cap above 255 bytes for atoms that need
    UTF-8 expansion. Reference:
    `lib/compiler/src/beam_asm.erl::build_atom_table/2`.

  Legacy `Atom` chunk (latin-1 atoms, classic form only) is
  accepted as a fallback and decoded via `Atom::from_latin1`.
  If neither chunk is present, parsing fails -- atoms are
  mandatory in any real BEAM. `BeamError::AtomTableMissing`
  surfaces it; structural failures (truncation, bad length
  fields, bounds overflow) collapse to
  `BeamError::AtomTableMalformed`. Atom-construction failures
  (invalid UTF-8, name too long) surface as
  `BeamError::BadAtomConstruction { chunk, source: AtomError }`
  with a typed `AtomError` source from `erly-symbols`.
- **Mandatory chunk gate.** OTP declares `Code`, `ExpT`, `ImpT`,
  and `StrT` mandatory. Their absence is a typed error
  (`BeamError::MandatoryChunkMissing { id }`) so consumers do not
  silently process a stripped or malformed BEAM. `AtU8` / `Atom`
  is treated as mandatory in addition, per the atom-table rule
  above.
- **Structural chunk decoders.** Each takes a borrowed payload
  slice plus the atom table and returns a typed value:
  - `AtU8` / `Atom` -- already pre-decoded (above).
    `atom_encoding()` reports which variant supplied the table:
    `AtomEncoding::Utf8` for the modern `AtU8` chunk,
    `AtomEncoding::Latin1Obsolete` for the legacy latin-1 `Atom`
    chunk (OTP 20-or-earlier). erly decodes both and stays
    mechanism-not-policy -- it surfaces the variant as a typed
    signal; a consumer decides whether to reject. C BEAM rejects
    an obsolete-`Atom`-only file
    (`BEAMFILE_READ_OBSOLETE_ATOM_TABLE` ->
    `PLEASE_RECOMPILE` in `erts/emulator/beam/beam_file.c` /
    `beam_load.c`, confirmed against pinned OTP 29); the consumer
    loader matches that by rejecting on `Latin1Obsolete`.
  - `ExpT` -- `Vec<Export { name: Atom, arity: u32, label: u32 }>`.
  - `ImpT` -- `Vec<Import { module: Atom, name: Atom, arity: u32 }>`.
  - `LocT` -- `Vec<Local  { name: Atom, arity: u32, label: u32 }>`.
  - `Line` -- `LineTable { version: u32, flags: u32, num_instr: u32,
    files: Vec<String>, entries: Vec<LineEntry> }` per the OTP
    BEAM line-table layout (see `build_line_table/2` in
    `lib/compiler/src/beam_asm.erl`). File names are owned
    `String`s rather than borrowed slices because the underlying
    bytes need to be UTF-8 validated and a `&str` borrow into the
    chunk payload would expose any latin1-fallback decoding to
    callers; the cost is bounded by `NumFnames` (typically 1-4
    per module).
  - `Attr` -- ETF blob via `erly-etf::decode_term`. Returned as
    a `Term` so consumers can structurally match on attribute
    keys.
  - `CInf` -- ETF blob, same shape.
  - `Dbgi` -- `DebugInfo` enum: `Erlang { abstract_code: Term,
    compile_opts: Term }` for the `erl_abstract_code` backend,
    `Elixir { version: Atom, metadata: Term, specs: Term }` for
    `:elixir_erl` (version atom stored; currently `:elixir_v1`
    for all live Elixir releases; unrecognised version atoms fall
    through to `Other` for forward compatibility),
    `Other { backend: Atom, data: Term }` for unknown backends,
    `Encrypted { mode: String, payload: Vec<u8> }` for the
    encrypted form (1-byte zero marker, 1-byte mode-name length
    `N`, `N` raw UTF-8 bytes of the mode name, ciphertext), and
    `Empty` for `+strip`-built modules. Backend
    selection is structural; we do not call into the named
    backend module.
  - `Docs` -- ETF blob, EEP 48 documentation shape. Returned as
    a `Term`; structural decoding into a typed `Documentation`
    value is deferred (see Out of scope / Deferred). The raw
    `Term` is sufficient for consumers that want to walk the
    `docs_v1` record shape today.
  - `LitT` -- `Vec<Term>`. Compression toggle is detected by the
    leading `u32` word: `0` means uncompressed (OTP 28+), nonzero
    is the original-size header for a zlib-deflated payload (OTP
    27 and earlier). Decompression via `flate2`. The literal table
    body is a `u32` count followed by `<<N:32, Term:N/binary>>`
    pairs of ETF-encoded terms.
- **Module identity digest.** `ParsedBeam::module_md5(&self) ->
  [u8; 16]` computes the module's MD5 identity per `beam_lib:md5/1`
  and `code:module_md5/1`. The digest covers the raw payload bytes of
  a fixed list of "significant" chunks present in the file (absent
  chunks silently skipped), in declaration order:
  `Atom`, `AtU8`, `Code`, `StrT`, `ImpT`, `ExpT`, `FunT`, `LitT`,
  `Meta`, `Recs`, `DbgB` (source: `beam_lib:md5_chunks/0`, OTP 29,
  `lib/stdlib/src/beam_lib.erl:1385`).
  The `FunT` chunk is fed with the `OldUniq` field zeroed in each entry
  (mirroring `beam_lib:filter_funtab/1`); modern OTP compiles with
  zeros there already, but old BEAMs on disk may not.
  The free function `module_md5_from_chunks(chunks: &[RawChunk<'_>]) ->
  [u8; 16]` is also exported for callers that hold a raw chunk slice
  without a full `ParsedBeam`.

  `vsn` (the MD5 stored in the `Attr` chunk under the `vsn` key) is
  **not** the same value: `vsn` is computed by the compiler from
  abstract-code essentials (post-compile filtered forms) before the
  BEAM file is written, and digests source-derived structure rather
  than chunk bytes. Consumers wanting a stable file-level module
  identity should use `module_md5`; consumers wanting the
  compiler-assigned `vsn` attribute should call `attributes()` and
  extract the `vsn` key from the resulting term.
- **Opaque chunks.** `Code`, `StrT`, `FunT`, `Type`,
  `Meta`, `Recs`, `DbgB`, and any unknown chunk id are exposed
  via `chunk(&ChunkId) -> Option<&RawChunk<'a>>` (returns the
  4-byte id plus the borrowed payload slice) and
  `chunks() -> &[RawChunk<'a>]`. `Code` in particular is bytecode
  and its semantic decode lives in interpreter territory, out
  of scope here. `Type` is out of domain for this
  crate -- its structural decoder belongs in `erly-spec`
  (phase 6), which pulls the raw bytes from this crate and
  decodes them; v0.1 surfaces them as raw bytes so consumers
  can index the chunk position now and decode in `erly-spec`
  when it lands.
- **Encode entry points.** `ParsedBeam::encode(&self) ->
  Result<Vec<u8>, EncodeError>` re-emits a BEAM file from a
  parsed value. All chunks re-emit their borrowed bytes
  (structural re-encoding from decoded form is deferred -- see
  Deferred entries). Padding bytes are written as zero,
  overwriting any non-zero pad in the source; chunk order is
  preserved from the original (callers who want canonical order
  rebuild explicitly). Returns `EncodeError::FormSizeOverflow` or
  `EncodeError::ChunkSizeOverflow` if any size exceeds the 4 GiB
  `u32::MAX` IFF limit; these conditions cannot arise for any BEAM
  file that OTP itself emits. Round-trip property: `parse(bytes).
  encode()? == bytes` for fixtures whose original emitter zeroed
  the pads (every modern OTP/Elixir/Gleam toolchain does).
- **Errors.** `BeamError` covers truncation, bad magic, bad form
  size, non-ASCII chunk id, chunk size exceeding form size, atom
  table missing or structurally malformed (`AtomTableMalformed`),
  atom name encoding or length failure (`BadAtomConstruction` with
  typed `AtomError` source from `erly-symbols`), mandatory chunk
  missing, unsupported Line chunk version, ETF decode failure inside
  an ETF-bearing chunk, and `flate2` errors during `LitT`
  decompression (error chain preserved via `Arc<io::Error>`).
  `EncodeError` covers form-size and chunk-size overflow on encode.
  No `panic!` on user input.

## Out of scope

### Out of domain

- **Bytecode execution and opcode-level `Code` chunk decode.**
  This crate reads the `Code` chunk as bytes; interpreting
  opcodes or disassembling bytecode is different-crate territory.
  A focused `erly-beam-disasm` crate is the right home if and
  when that work is warranted.
- **Encrypted-Dbgi decryption.** The encrypted form is surfaced
  structurally (`DebugInfo::Encrypted`) so consumers know it is
  encrypted; key handling is deliberately user-side. Binding a
  crypto backend at the format-reader layer would make this crate
  responsible for key management, which is not its concern.
- **Pre-OTP-20 `Abst` chunk.** OTP 20+ computes abstract code
  from `Dbgi` on demand; `Abst` is legacy and not produced by any
  in-scope toolchain version (supported range is OTP 23+). We
  expose it as opaque bytes for forensic readers but do not decode
  it. Decoding is not in-domain for the supported OTP range.
- **Salsa, async, logging.** Sans-io per ADR 0002; no async
  runtime. A `erly-beam-format-salsa` adapter crate is a focused
  crate with clear shape and purpose for incremental-computation
  integration per ADR 0003; it ships when its scope doc is nailed
  down, not on consumer demand. This crate stays sans-io, sync,
  and returns data rather than logging.
- **DoS hardening.** Per stewardship trust model, this crate
  trusts user-supplied bytes from the user's own toolchain. We
  cap ETF nested-term depth (via `erly-etf`) and LitT
  decompression output (64 MiB hard cap) to avoid runaway
  processing on malformed input, but do not harden against
  attacker-tuned inputs. Chunk count is not capped: the chunk
  walk is bounded by the declared form size, which is itself
  validated against the buffer length.
- **Structural decoders for `Type` and `Spec` chunks.** A
  different crate's domain. `erly-spec` (phase 6) is the
  right home: it pulls the raw chunk bytes from this crate's
  `RawChunk` accessors and produces typed `TypeDecl` /
  `SpecDecl` values. This crate does not grow a dependency on
  `erly-spec` (layer rule), and it does not anticipate the
  spec types' shape on `erly-spec`'s behalf.

### Deferred (with engineering reason)

- **Mutating builder API ("build a BEAM from scratch").**
  In-domain for code-generation consumers; deferred because the
  builder shape interacts with the borrowed-vs-owned `ParsedBeam`
  design decision (open question 1). Attempting to define the
  builder API before the ownership shape is settled would likely
  require breaking changes when the ownership shape lands.
- **Structural decoder for `Docs` (EEP 48).** In-domain for
  this crate -- a docs-coverage checker, docs migrator, or
  language server reading the EEP 48 storage format would
  expect a typed `Documentation` value (matching the
  `docs_v1` record at `lib/kernel/include/eep48.hrl`: anno,
  beam_language, format, module_doc, metadata, docs entries
  carrying `{kind_name_arity, anno, signature, doc, metadata}`
  per entry). Engineering reason for deferral: the typed
  surface for the `module_doc` / per-entry `doc` map shape
  (`#{DocLanguage := DocValue} | none | hidden`) and the
  `Anno`-from-EEP-48 mapping interact with `erly-erl-ast`'s
  `Anno` decisions; designing both surfaces together is honest
  pre-implementation work. The raw `Term` is exposed today so
  consumers can walk the shape without waiting. Lands when
  the typed surface is designed; not gated on a named
  consumer.
- **Whole-file gzip wrapper.** In-domain; `compile:file/2`'s
  `compressed` option gzip-wraps the BEAM. Deferred because a
  transparent `GzDecoder` wrapper at the `parse` entry point
  would require a gzip-wrapped real fixture to validate correct
  decode, and no such fixture is yet in the suite. Pre-decompressed
  input is the current contract; callers wrap with
  `flate2::read::GzDecoder` themselves.
- **Structural re-encoding from decoded form.** In-domain; the
  scope doc intended `AtU8`, `ExpT`, `ImpT`, `LocT`, `Line`, and
  `LitT` to re-encode from their structural representations rather
  than echoing borrowed bytes. Deferred: the encode path must
  preserve the AtU8 wire form (classic vs OTP 28+ long-form) and
  the LitT compression toggle (OTP 27 compressed vs OTP 28+
  uncompressed) to satisfy the byte-for-byte round-trip contract
  that the existing fixtures enforce. Implementing structural
  re-encoding correctly requires tracking per-chunk metadata at
  parse time (which on-wire form was parsed) and inverting that
  form on encode. That is a well-scoped but non-trivial change;
  the current verbatim-bytes path satisfies all existing round-trip
  tests and is the safer baseline while the ownership shape (open
  question 1) is still open.

## Definition of done for v0.1

- IFF container parser with the surface above and typed errors
  for every malformed-input case.
- Atom table pre-decoded at parse time (`AtU8` preferred, `Atom`
  fallback). Construction goes through `Atom::from_utf8` /
  `Atom::from_latin1` in `erly-symbols` so atom-length and
  encoding errors surface with the existing typed shape.
- Structural decoders for `ExpT`, `ImpT`, `LocT`, `Line`, `Attr`,
  `CInf`, `Dbgi`, `Docs`, `LitT`. Each tested against a real
  fixture and an oracle entry (see Test strategy).
- Re-emit encoder (`encode() -> Result<Vec<u8>, EncodeError>`)
  that round-trips the in-scope fixtures byte-for-byte (modulo any
  pad-byte non-canonicalities, which the property tests assert do
  not appear in our committed fixtures). `EncodeError` covers the
  unreachable-in-practice 4 GiB overflow case without panicking.
- Differential oracle (per ADR 0008) at
  `crates/erly-beam-format/tests/fixtures/beam_oracle.toml`,
  generated by `cargo xtask gen-beam-format-oracle` driving
  `oracles/beam-format/probe.erl`. The probe runs `beam_lib:chunks/2`
  on each curated fixture and captures: the chunk-id list in
  order, the atom table, and per-chunk structural shape for the
  chunks `beam_lib` natively decodes (atoms, exports, imports,
  locals, attributes, compile_info, debug_info, documentation,
  literals, line). Test asserts our decoders produce equivalent
  values.
- Real-fixture tests against committed BEAMs covering Erlang
  (`test_simple.beam`), Erlang-calling-Gleam
  (`cross_lang_calls_gleam.beam`), and a standalone Elixir BEAM
  (`elixir_simple.beam`, compiled by Elixir 1.19.4 on OTP 28,
  exercising `DebugInfo::Elixir` with the `:elixir_erl` backend).
  The OTP-28 uncompressed `LitT` branch is exercised via the
  unit-test compressed-round-trip helper plus the realfixture
  parses. A pre-OTP-28 compressed-`LitT` BEAM is deferred -- see
  Open questions.
- Round-trip property test: parse -> encode -> equals original
  for every fixture in scope.
- Layer 2 entry in `crates/xtask/src/main.rs::layer_map`
  (depends on `erly-symbols`, `erly-etf`). All five gates
  green: `cargo build`, `cargo clippy --workspace --all-targets
  -- -D warnings`, `cargo test --workspace`,
  `cargo fmt --check --all`, `cargo xtask check-layers`.
- Public API has no `unsafe`, no panics on user input; `unwrap`
  / `expect` permitted only on values bounds-checked by a preceding
  guard (length-check, range-check, or match arm).
- Scope-doc Status `ready`, Release `v0.1` and the Per-crate
  at-a-glance row in `02-roadmap.md` updated.

## Performance budget

- Workload: hot in two consumers. (1) Static analysis and HCR
  safety: read N modules from a release tarball, walk chunks,
  decode `Dbgi` and `Attr` for every module. Typical N is a few
  thousand modules in a real release; per-module BEAM size
  ranges from a few KB to a few hundred KB. (2) Cluster explorer
  walking loaded modules from a remote node: same shape but
  fetched lazily.
- Budget (workload-described, not yet measured):
  - IFF container parse (chunk index only, no chunk decode):
    O(microseconds) for a typical BEAM. The walk is one pass
    over the buffer with no allocation beyond the chunk vector.
  - Atom table decode: bounded by atom count. A typical module
    has 50-500 atoms; budget is sub-millisecond, dominated by
    `Arc<str>` allocation per atom.
  - `Dbgi` decode: dominated by ETF decode of the inner term
    plus `flate2` for compressed `LitT`-style payloads. Inherits
    `erly-etf`'s budget. A 50 KB Dbgi blob decodes in under a
    millisecond.
  - Per-chunk structural decoders (`ExpT`, `ImpT`, `LocT`,
    `Line`): bounded linear in entry count. Hundreds of
    nanoseconds per entry.
- **Benchmarks deferred** -- see Open questions. The
  v0.1 work prioritised correctness (every wire branch
  exercised by tests, every chunk decoder cross-checked against
  `beam_lib`); measurement comes when a consumer surfaces a
  workload the budget needs to be defended against. The bullet
  shapes above describe what the budget *will* assert against
  once `crates/erly-beam-format/benches/parse.rs` lands.

## Test strategy

- **Real fixtures.** Committed BEAMs covering: an Erlang module
  (small + idiomatic), an Elixir module (with `:elixir_erl`
  Dbgi), a Gleam module (Erlang-emitted target), an OTP-28
  module (uncompressed `LitT`), and `otp29_md5_chunks.beam`
  (OTP 29, exercises `Recs` and `DbgB` significant chunk
  parsing and `module_md5` over a 4-chunk MD5 significant
  set). Stored under `crates/erly-beam-format/tests/fixtures/`.
  The cross-language Gleam fixture from `erly-symbols` is
  reused where it fits.
- **Decode unit tests.** Hand-constructed canonical BEAM bytes
  for the IFF parser's reject cases (truncation, bad magic,
  non-ASCII chunk id, chunk size > form size, missing atom
  table, missing mandatory chunk). One test per error variant,
  asserting the specific typed error.
- **Round-trip property tests.** For every committed real
  fixture: `ParsedBeam::parse(bytes).encode()` byte-equals
  `bytes`. Per the v0.1 DoD this is a fixture-driven property,
  not a freshly-generated arbitrary-BEAM property; arbitrary
  BEAM generation is open-ended and not earned by a consumer
  yet.
- **Differential oracle (ADR 0008).**
  `crates/erly-beam-format/tests/fixtures/beam_oracle.toml`
  pinned by `cargo xtask gen-beam-format-oracle`. Inputs are
  the committed BEAM fixtures; the probe runs
  `beam_lib:chunks(File, [atoms, exports, imports, locals,
  attributes, compile_info, debug_info, documentation,
  literals, line])` on each and captures the structural
  output. Test in `tests/beam_oracle.rs` asserts our decoders
  produce equivalent values per chunk type. The oracle is the
  proof that our chunk decoders match `beam_lib`; the realfixture
  tests are the proof that we handle real-world variance.
- **ADR 0018 probe tests** (`tests/probe.rs`, 12 tests):
  positive case on a real BEAM fixture; negative cases for 9
  other format families (ETF, DETS, disk_log, Gleam cache,
  crashdump, eprof, cover_data, bloom_filter, appup); and an
  empty-input edge case.
- **Fuzz target.** Deferred to a follow-on item, mirroring
  `erly-etf`. The IFF parser's reject cases are exhaustively
  named in unit tests; `flate2` carries its own fuzzing record;
  ETF fuzzing is `erly-etf`'s concern. A BEAM-shape fuzz
  corpus seeded from the committed fixtures lands when an
  application surfaces a parser regression that property
  tests miss.

## Runtime stance

Sans-io. Pure data + parsers. `Send + Sync + 'static` where the
parsed value owns its data; the borrowed-slice `ParsedBeam<'a>`
shape is also exposed for the zero-copy fast path and is bound
to the input buffer's lifetime. Std-only at the public surface
plus `flate2` for compressed `LitT` and `erly-etf` for ETF
payloads. `flate2` is a default dependency for the same reason
as in `erly-etf`: real BEAMs from OTP 27 and earlier carry
compressed `LitT`, and a feature flag gating decompression
would split contributors who can read newer BEAMs from those
who cannot.

## Open questions

1. **Owned `ParsedBeam`.** Deferred (engineering reason:
   borrowed-first design choice; the owned wrapper is additive
   once a consumer profile clarifies the ownership shape -- e.g.
   an LSP or IDE wanting to keep parsed BEAMs across module
   reloads). The borrowed-vs-owned decision made at skeleton time
   stands; this is the concrete engineering blocker for the
   structural re-encode deferred entry as well.

2. **Whole-file gzip wrapper.** Classified as Deferred in the
   Out of scope section above. Engineering reason: requires a
   gzip-wrapped real fixture to validate transparent decode.

3. **Fuzz target.** Deferred (engineering reason: fuzz
   harness and corpus infrastructure not yet in workspace;
   the IFF parser's reject cases are exhaustively covered by
   named unit tests in the interim).

4. **Performance benchmark suite.** Deferred (engineering reason:
   not yet authored; the performance budget is workload-described
   but not measured against a real consumer workload. Lands
   alongside the next change that touches the parser hot path or
   when a consumer surfaces a regression). Criterion target at
   `crates/erly-beam-format/benches/parse.rs`.

5. **Pre-OTP-28 compressed-`LitT` real fixture.** Deferred
   (engineering reason: requires an OTP-27 toolchain
   regeneration cycle that is not yet justified; the
   compression toggle is covered by the unit-test
   compressed-round-trip helper).

6. **Non-trivial-literals real fixture.** Deferred (engineering
   reason: the fixtures committed so far (`test_simple.beam`,
   `cross_lang_calls_gleam.beam`, `elixir_simple.beam`) do not
   exercise a non-empty `LitT`; adding a fixture with
   compile-time literals requires a dedicated Erlang or Elixir
   module compiled on the pinned toolchain).

## Notes on design choices

Three load-bearing decisions, surfaced because the alternatives
are tempting:

- **Pre-decoded atom table at parse time, not lazily.** The
  atom table is referenced by every other structural chunk;
  decoding it eagerly is a once-per-BEAM cost that pays for
  itself the moment any other chunk is decoded. Lazy decoding
  would save bytes only when a consumer parses a BEAM and
  reads no chunks at all -- not a real workload.
- **Mandatory-chunk gate at parse time.** A BEAM without
  `Code`, `ExpT`, `ImpT`, `StrT`, or an atom table is
  malformed by OTP's own rules. Surfacing that as a typed
  error at parse time means consumers cannot accidentally
  treat a stripped or partial BEAM as valid. The cost is one
  extra pass over the chunk index.
- **`Code` and friends as opaque bytes, not parsed.** Bytecode
  decoding would make this crate orders of magnitude larger
  and pull in opcode-table maintenance with every OTP
  release. The toolbox's needs (HCR safety, beam diff,
  cluster introspection, release walking) are all met with
  structural reads of the descriptive chunks plus opaque
  access to `Code`. Disassembly lands as a separate crate
  if and when forced.

## Notes on shape

The public API is designed against
`lib/stdlib/src/beam_lib.erl` and `lib/compiler/src/beam_asm.erl`
in the OTP source tree as canonical references. The IFF
container layout, mandatory-chunk list, atom-table chunk
preference (`AtU8` over legacy `Atom`), and `LitT` compression
toggle (zero-word-marker for OTP 28+, nonzero-original-size
for OTP 27 and earlier) all come from those files directly.
The typed `ParsedBeam` surface, chunk decoder shapes, and the
`DebugInfo` enum are this crate's choices. Real BEAM fixtures
used in tests will be reused from `erly-symbols` where they
fit and supplemented with new compiled-on-pinned-toolchain
BEAMs where the existing set does not exercise a needed
shape (notably the OTP-27/OTP-28 `LitT` compression boundary).
