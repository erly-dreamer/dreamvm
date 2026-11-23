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

This crate is the BEAM-file leg of the toolbox. Every tool that
needs to inspect a compiled module -- HCR safety analysis, beam
diff, release introspection, the cluster explorer when it walks a
remote node's loaded modules -- enters through this crate. It sits
at layer 2 alongside `erly-etf` (per ADR 0009 same-layer DAGs
are allowed; the BEAM-format -> ETF dependency is one-way); per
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
  BeamError>` validates the `FOR1 / size / BEAM` header (transparently
  decompressing gzip-wrapped `0x1f 0x8b` `.beam` streams emitted by
  `compile:file/2` with `compressed` via `decompress_beam`, capped at
  `MAX_DECOMPRESSED_BEAM_BYTES` = 64 MiB), walks
  chunks (4-byte ASCII id, big-endian `u32` size, payload, 0..3
  zero-byte pad to 4-byte alignment), and rejects malformed input
  with typed errors (truncation, invalid magic, non-ASCII chunk id,
  chunk size exceeding form size, bad form size, gzip decompression
  failure). Plain IFF inputs borrow directly from the caller's slice;
  `ParsedBeam::is_gzipped()` reports whether the container was
  decompressed from a gzip stream. Trailing bytes after the declared FOR1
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
  (`BeamError::MandatoryChunkMissing { id }`) so callers do not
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
    signal; a caller decides whether to reject. C BEAM rejects
    an obsolete-`Atom`-only file
    (`BEAMFILE_READ_OBSOLETE_ATOM_TABLE` ->
    `PLEASE_RECOMPILE` in `erts/emulator/beam/beam_file.c` /
    `beam_load.c`, confirmed against pinned OTP 29); a caller
    matching that loader rejects on `Latin1Obsolete`.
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
    per module). Version `0` is decoded strictly. For any other
    version, `ParsedBeam::lines()` returns `None`, matching
    `beam_file.c::parse_line_chunk`: OTP accepts the module and
    discards line information without inspecting the unknown
    version's remaining bytes. `chunk(b"Line")` still exposes the
    raw payload to forward-compatible tools.
  - `Attr` -- ETF blob via `erly-etf::decode_term`. Returned as
    a `Term` so callers can structurally match on attribute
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
    `Term` is sufficient for callers that want to walk the
    `docs_v1` record shape today.
  - `LitT` -- `Vec<Term>`. Compression toggle is detected by the
    leading `u32` word: `0` means uncompressed (OTP 28+), nonzero
    is the original-size header for a zlib-deflated payload (OTP
    27 and earlier). Decompression via `flate2`. The literal table
    body is a `u32` count followed by `<<N:32, Term:N/binary>>`
    pairs of ETF-encoded terms.
  - `Recs` -- `Vec<NativeRecordDef { name: Atom, is_exported: bool,
    fields: Vec<NativeRecordField> }>` for OTP 29 native record
    metadata (`decode_recs_chunk`, `ParsedBeam::native_records`,
    `ParsedBeam::native_records_with_literals`). Field defaults
    resolve to `Option<NativeRecordDefault>` (`Inline(Term)` or
    `Literal { index, term }`).
  - `DbgB` -- `Option<BeamDebugInfo>` (also aliased under the `Raw*`
    names `RawDebugInfo`, `RawDebugItem`, `RawFrameSize`,
    `RawVarMapping`, `RawVarName`, `RawVarValue`, `RawCall`,
    `RawAtomOrBinary`) for OTP 28/29 `+beam_debug_info` chunks
    (`decode_dbgb_chunk`, `ParsedBeam::dbgb`,
    `ParsedBeam::dbgb_with_literals`), plus `debug_info_entries`
    (`Vec<DebugInfoEntry>`) matching `code:get_debug_info/1`.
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
  than chunk bytes. Callers wanting a stable file-level module
  identity should use `module_md5`; callers wanting the
  compiler-assigned `vsn` attribute should call `attributes()` and
  extract the `vsn` key from the resulting term.
- **Opaque chunks.** `Code`, `StrT`, `FunT`, `Type`,
  `Meta`, and any unknown chunk id (as well as the raw bytes of
  structurally-decoded chunks) are exposed
  via `chunk(&ChunkId) -> Option<RawChunk<'_>>` (returns the
  4-byte id plus the borrowed payload slice) and
  `chunks() -> Vec<RawChunk<'_>>`. `Code` in particular is bytecode
  and its semantic decode lives in interpreter territory, out
  of scope here. `Type` is out of domain for this
  crate -- its structural decoder belongs in the spec family
  (`erly-spec`, ready v0.1, consumes parsed abstract-code forms
  via `erly-erl-ast` rather than raw `Type` chunk bytes); v0.1
  surfaces the chunk as raw bytes so callers can index the
  position now.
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
- **Modify-and-rewrite (raw chunk substitution).** The verbatim encode
  path re-emits a parsed BEAM unchanged. The modify-and-rewrite companion
  lets a caller substitute one or more chunk payloads before re-emit, so
  a metadata-only rewrite (for example normalizing an absolute build
  path baked into an Elixir fixture's `Dbgi` / `Docs` ETF payload) does
  not require a full structural re-encoder.
  - `pub struct Chunk { pub id: ChunkId, pub data: Vec<u8> }` -- the
    owned write-side chunk. `RawChunk` borrows straight out of parsed
    input (zero-copy fast path); `Chunk` owns its bytes so a caller can
    edit a payload.
  - `ParsedBeam::to_chunks(&self) -> Vec<Chunk>` -- copy every chunk
    into owned storage, detaching the input borrow. Mutation is ordinary
    `Vec<Chunk>` ops (find-and-replace `.data`, `retain`, `push`); there
    is no builder API, because `Vec<Chunk>` is already a good one.
  - `pub fn encode_chunks(chunks: &[Chunk]) -> Result<Vec<u8>,
    EncodeError>` -- re-emit from owned chunks. Shares the per-chunk
    writer and the OTP-mandatory chunk gate with `ParsedBeam::encode`
    over a private accessor trait, so the two paths cannot drift.
  The caller decodes and re-encodes ETF-bearing chunks (`Attr`, `CInf`,
  `Dbgi`, `Docs`, `LitT`) through `erly-etf`; this crate splices the new
  raw bytes. `Attr`, `CInf`, `Dbgi`, and `Docs` are outside
  `beam_lib:md5_chunks/0`, so substituting any of them preserves
  `module_md5`: a metadata-only rewrite does not change module identity.
  Modified files are not expected to byte-match the original.
- **Errors.** `BeamError` covers truncation, bad magic, bad form
  size, non-ASCII chunk id, chunk size exceeding form size, atom
  table missing or structurally malformed (`AtomTableMalformed`),
  index table (`ExpT` / `ImpT` / `LocT`) structurally malformed
  (`IndexTableMalformed`), atom name encoding or length failure
  (`BadAtomConstruction` with
  typed `AtomError` source from `erly-symbols`), mandatory chunk
  missing, malformed version-0 Line chunk, ETF decode failure inside
  an ETF-bearing chunk, structural validation errors in `Recs`
  (`RecsChunk(RecsChunkError)`) and `DbgB`
  (`DbgBChunk(DebugInfoChunkError)`), and `flate2` errors during
  `LitT` or whole-file gzip `BEAM` decompression (error chain
  preserved via `Arc<io::Error>`).
  `EncodeError` covers form-size and chunk-size overflow on encode.
  No `panic!` on user input.

### Executable chunk admission

`ParsedBeam::parse_executable(&[u8]) -> Result<ParsedBeam, BeamError>`
uses the same checked IFF walk as `parse`, then selects the final occurrence
of each chunk before decoding the atom table. Its borrowed chunk index omits
zero-size optional `Attr`, `CInf`, `Line`, `LocT`, `FunT`, `LitT`, `Recs`,
and `Type` entries. It requires `Code`, `ExpT`, and `ImpT`; an absent string
table remains absent so the instruction decoder can validate actual string
references. A modern `AtU8` table supersedes the obsolete `Atom` table,
including in module MD5. Without a modern table, the existing obsolete-table
encoding signal remains available for the executable caller to reject.

This entry follows ERTS `beam_file.c` chunk selection rather than the tooling
projection. `parse`, the free `module_md5_from_chunks`, and their byte-preserving
round-trip contract keep their existing behavior. An executable index is not a
verbatim file image: `chunks()` exposes selected entries, and encoding still
applies the writer's tooling-required chunk gate. No executable caller needs to
re-emit a normalized file before instruction decoding.

## Out of scope

### Out of domain

- **Bytecode execution and opcode-level `Code` chunk decode.**
  This crate reads the `Code` chunk as bytes; interpreting
  opcodes or disassembling bytecode is a different crate's
  domain. `erly-beam-disasm` (ready v0.1) is that crate: it
  depends on this crate's `ParsedBeam` and decodes the `Code`
  chunk's instruction stream into typed opcodes.
- **Encrypted-Dbgi decryption.** The encrypted form is surfaced
  structurally (`DebugInfo::Encrypted`) so callers know it is
  encrypted; key handling is deliberately caller-side. Binding a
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
  down, not on caller demand. This crate stays sans-io, sync,
  and returns data rather than logging.
- **DoS hardening.** Per stewardship trust model, this crate
  trusts user-supplied bytes from the user's own toolchain. We
  inherit erly-etf's iterative, stack-safe decoding and its
  declared-size/count bounds, and cap LitT decompression output
  at 64 MiB to avoid runaway processing on malformed input, but
  do not harden against attacker-tuned inputs. Chunk count is not
  capped: the chunk walk is bounded by the declared form size,
  which is itself validated against the buffer length.
- **Structural decoder for the `Type` chunk.** A different
  crate's domain. The `Type` chunk (OTP 27+, persistent_term
  type info) has a typed shape whose decoder belongs in the spec
  family alongside `erly-spec` (ready v0.1). `erly-spec` consumes
  parsed abstract-code forms via `erly-erl-ast` rather than raw
  `Type` chunk bytes; the chunk's typed decoder would join that
  family, not this crate. This crate does not grow a dependency
  on `erly-spec` (layer rule), and it does not anticipate the
  type shape on `erly-spec`'s behalf. Note: function specs
  (`-spec`) are not a dedicated chunk; they live in abstract code
  inside `Dbgi`, which this crate already decodes into a `Term`
  via the `DebugInfo` enum.

### Deferred (with engineering reason)

- **Structural re-encoding from decoded form.** In-domain; the
  original design intended `AtU8`, `ExpT`, `ImpT`, `LocT`, `Line`,
  and `LitT` to re-encode from their structural representations
  rather than echoing borrowed bytes. The encode path must
  preserve the AtU8 wire form (classic vs OTP 28+ long-form) and
  the LitT compression toggle (OTP 27 compressed vs OTP 28+
  uncompressed) to satisfy the byte-for-byte round-trip contract
  that the existing fixtures enforce; that requires tracking
  per-chunk metadata at parse time (which on-wire form was
  parsed) and inverting that form on encode. Engineering reason:
  this is a well-scoped but non-trivial change (six per-chunk
  encoders plus the wire-form preservation layer), not yet
  budgeted. The current verbatim-bytes path satisfies all existing
  round-trip tests and is the safer baseline. The modify-and-rewrite
  primitive that lands now (raw chunk substitution via `Chunk` /
  `to_chunks` / `encode_chunks`) lets a caller splice new payload bytes
  without a structural encoder: a caller that re-encodes an ETF-bearing
  chunk through `erly-etf` already gets modify-and-rewrite. A
  canonical-form structural re-encoder (rebuilding `AtU8`, `ExpT`,
  `LitT`, etc. from their decoded structs) remains deferred as the
  layer above raw substitution; no current caller needs to rebuild a
  chunk from its decoded form rather than from bytes it produced itself.

### Speculative ergonomics (ship when a caller anchors the shape)

These are sugar layered on an already-complete surface, not
domain-completeness gaps. Per `scope-and-completeness.md`, "no
caller yet" is a valid reason to wait for speculative ergonomics:
the functional surface is complete without them.

- **From-scratch builder ("build a BEAM from scratch").**
  Modify-and-rewrite is now anchored (DREAM normalizes absolute paths
  baked into Elixir fixture `Dbgi` / `Docs` chunks via `to_chunks` /
  `encode_chunks`); that path mutates raw payloads on a parsed value and
  needs no builder. A from-scratch authoring builder remains additive
  convenience for code-generation tools, unanchored until a caller
  surfaces a concrete authoring workload. Pre-1.0, shape is the cheapest
  thing to change; `Vec<Chunk>` already covers modify-and-rewrite, so
  waiting costs nothing.
- **Structural decoder for `Docs` (EEP 48).** The raw `Term`
  exposed by `documentation()` is the complete EEP 48 surface:
  callers can walk the `docs_v1` record (anno, beam_language,
  format, module_doc, metadata, docs entries carrying
  `{kind_name_arity, anno, signature, doc, metadata}` per
  `lib/kernel/include/eep48.hrl`) today. A typed `Documentation`
  wrapper is convenience sugar whose shape (notably the
  `module_doc` / per-entry `doc` map and the `Anno` mapping)
  interacts with `erly-erl-ast`'s `Anno` type; waiting for a
  caller to anchor which fields are accessed lets both surfaces
  settle together.

## Definition of done for v0.1

- IFF container parser with the surface above and typed errors
  for every malformed-input case.
- Re-exports: `DecodeError`, `Term` (from `erly-etf`); `Atom`,
  `AtomError` (from `erly-symbols`). `DebugInfo::Erlang.abstract_code`
  is a `Term`, `BeamError::EtfDecode` sources a `DecodeError`, every
  name in the chunk decoders is an `Atom`, and
  `BeamError::BadAtomConstruction` sources an `AtomError` -- a consumer
  can name all four without a direct dependency on the defining crate.
- Atom table pre-decoded at parse time (`AtU8` preferred, `Atom`
  fallback). Construction goes through `Atom::from_utf8` /
  `Atom::from_latin1` in `erly-symbols` so atom-length and
  encoding errors surface with the existing typed shape.
- Structural decoders for `ExpT`, `ImpT`, `LocT`, `Line`, `Attr`,
  `CInf`, `Dbgi`, `Docs`, `LitT`. All but `Line` have oracle entries
  that assert value-for-value equivalence against `beam_lib` /
  `binary_to_term`; `Line` is exercised by round-trip and real-
  fixture tests (see Test strategy for why `beam_lib` cannot serve
  as its oracle).
- Re-emit encoder (`encode() -> Result<Vec<u8>, EncodeError>`)
  that round-trips the in-scope fixtures byte-for-byte (modulo any
  pad-byte non-canonicalities, which the property tests assert do
  not appear in our committed fixtures). `EncodeError` covers the
  unreachable-in-practice 4 GiB overflow case without panicking.
- Modify-and-rewrite surface: `Chunk { id, data: Vec<u8> }`,
  `ParsedBeam::to_chunks`, and `encode_chunks(&[Chunk])`, sharing the
  per-chunk writer and the mandatory-chunk gate with `ParsedBeam::encode`
  over a private accessor trait. Zero-substitution round-trips identically
  to `encode()`; substituting a chunk payload re-parses with the new bytes
  and leaves every other chunk verbatim; substituting an MD5-insignificant
  chunk (`Dbgi`/`Docs`/`CInf`/`Attr`) preserves `module_md5`.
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
  `elixir_simple.beam` carries a non-empty OTP-28 uncompressed
  `LitT` chunk (two literals), asserted value-for-value against
  `beam_lib`'s `literals` decode in the oracle. The pre-OTP-28
  compressed branch is exercised via the unit-test
  compressed-round-trip helper; a real compressed-`LitT` BEAM is
  deferred -- see Open questions.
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

- Workload: hot in two call sites. (1) Static analysis and HCR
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
    nanoseconds per entry. Index-table entries decode directly
    from validated chunk bytes into the typed result vector,
    without an intermediate triple allocation.
  - Module MD5 streams `FunT` identifying fields and zeroed
    `OldUniq` words into the digest without allocating a
    normalized chunk copy.
- **Benchmarks deferred** -- see Open questions. The
  v0.1 work prioritised correctness (every wire branch
  exercised by tests, every chunk decoder cross-checked against
  `beam_lib`); measurement lands when the benchmark is authored.
  The bullet shapes above describe what the budget *will* assert
  against once `crates/erly-beam-format/benches/parse.rs` lands.

## Test strategy

- **Real fixtures.** BEAMs covering: an Erlang module
  (`test_simple.beam`, OTP 28+ long-form AtU8), an Erlang module
  calling Gleam (`cross_lang_calls_gleam.beam`, mixed Erlang/
  Gleam atoms), an Elixir module (`elixir_simple.beam`, with
  `:elixir_erl` Dbgi, compiled by Elixir 1.19.4 on OTP 28), and
  `otp29_md5_chunks.beam` (OTP 29, exercises `Recs` and `DbgB`
  significant chunk parsing and `module_md5` over a 4-chunk MD5
  significant set). `test_simple.beam` and
  `cross_lang_calls_gleam.beam` are reused from
  `erly-symbols/tests/fixtures/`; `elixir_simple.beam` and
  `otp29_md5_chunks.beam` live under
  `crates/erly-beam-format/tests/fixtures/`.
- **Decode unit tests.** Hand-constructed canonical BEAM bytes
  for the IFF parser's reject cases (truncation, bad magic,
  non-ASCII chunk id, chunk size > form size, missing atom
  table, missing mandatory chunk). One test per error variant,
  asserting the specific typed error.
- **Round-trip property tests.** For every committed real
  fixture: `ParsedBeam::parse(bytes).encode()` byte-equals
  `bytes`. Per the v0.1 DoD this is a fixture-driven property,
  not a freshly-generated arbitrary-BEAM property; arbitrary
  BEAM generation is open-ended and not justified by a current
  caller.
- **Modify-and-rewrite tests** (`tests/rewrite.rs`): zero-substitution
  round-trip against `encode()`; payload substitution re-parses with the
  new bytes and every other chunk unchanged; substituting
  `Dbgi`/`Docs`/`CInf`/`Attr` preserves `module_md5`; and the owned encode
  path enforces the OTP-mandatory chunk gate. Fixtured on
  `elixir_simple.beam`.
- **Differential oracle (ADR 0008).**
  `crates/erly-beam-format/tests/fixtures/beam_oracle.toml`
  pinned by `cargo xtask gen-beam-format-oracle`. Inputs are
  the committed BEAM fixtures; the probe runs `beam_lib:chunks`
  for `atoms`, `labeled_exports`, `imports`, `labeled_locals`, and
  `literals` (structural) plus the raw `"Attr"`, `"CInf"`, `"Dbgi"`,
  and `"Docs"` chunk binaries decoded via `binary_to_term`. The raw
  read matters for two of those: `beam_lib`'s `attributes` name runs
  the term through `attributes/1`, which key-sorts and groups it, and
  its `debug_info` name runs the term through `anno_from_term/1`,
  which rewrites the `erl_abstract_code` form list's location
  annotations. Reading the chunk binary compares our decoder against
  OTP's own ETF decoder over identical bytes instead.
  Test in `tests/beam_oracle.rs` asserts value-for-value equivalence
  for: atom table, exports, imports, locals, attributes, compile_info,
  debug_info (backend dispatch plus payload), literals, chunk-id set,
  module_md5, and documentation.
  `Line` is the one decoder with no oracle entry: `beam_lib` cannot
  decode the chunk at all, because `chunk_name_to_id/2` in
  `lib/stdlib/src/beam_lib.erl` has no clause for `line`. It is
  covered by round-trip and real-fixture tests.
- **ADR 0018 probe tests** (`tests/probe.rs`, 12 tests):
  positive case on a real BEAM fixture; negative cases for six
  other format families (ETF, DETS, disk_log, Gleam cache,
  crashdump, eprof) plus two malformed-BEAM-header cases (wrong
  form magic, wrong type tag); and edge cases for empty input,
  11-byte (one short of minimum), and exact 12-byte magic.
- **Fuzz target.** Deferred to a follow-on item, mirroring
  `erly-etf`. The IFF parser's reject cases are exhaustively
  named in unit tests; `flate2` carries its own fuzzing record;
  ETF fuzzing is `erly-etf`'s concern. A BEAM-shape fuzz
  corpus seeded from the committed fixtures lands when fuzzing
  infrastructure is added to the workspace.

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

1. **Owned `ParsedBeam`.** Speculative ergonomics, not a
   domain-completeness gap. The borrowed-slice `ParsedBeam<'a>`
   is the zero-copy fast path; an owned variant (e.g. for an
   LSP wanting to keep parsed BEAMs across module reloads) is
   additive convenience whose shape is unanchored until a
   caller surfaces a concrete ownership workload. The
   workaround (clone the input bytes and re-parse) always
   works, so functional completeness is not at stake. The
   borrowed-first decision made at skeleton time stands.

2. **Fuzz target.** Deferred (engineering reason: fuzz
   harness and corpus infrastructure not yet in workspace;
   the IFF parser's reject cases are exhaustively covered by
   named unit tests in the interim).

3. **Performance benchmark suite.** Deferred (engineering reason:
   not yet authored; the performance budget is workload-described
   but not measured against a real workload. The framework lists
   "needs a benchmark we have not built" as a valid deferral).
   Criterion target at `crates/erly-beam-format/benches/parse.rs`.

4. **Pre-OTP-28 compressed-`LitT` real fixture.** Deferred
   (engineering reason: requires an OTP-27 toolchain
   regeneration cycle that is not yet justified; the
   compression toggle is covered by the unit-test
   compressed-round-trip helper).

## Notes on design choices

Three load-bearing decisions, surfaced because the alternatives
are tempting:

- **Pre-decoded atom table at parse time, not lazily.** The
  atom table is referenced by every other structural chunk;
  decoding it eagerly is a once-per-BEAM cost that pays for
  itself the moment any other chunk is decoded. Lazy decoding
  would save bytes only when a caller parses a BEAM and
  reads no chunks at all -- not a real workload.
- **Mandatory-chunk gate at parse time.** A BEAM without
  `Code`, `ExpT`, `ImpT`, `StrT`, or an atom table is
  malformed by OTP's own rules. Surfacing that as a typed
  error at parse time means callers cannot accidentally
  treat a stripped or partial BEAM as valid. The cost is one
  extra pass over the chunk index.
- **`Code` and friends as opaque bytes, not parsed.** Bytecode
  decoding would make this crate orders of magnitude larger
  and pull in opcode-table maintenance with every OTP
  release. The toolbox's needs (HCR safety, beam diff,
  cluster introspection, release walking) are all met with
  structural reads of the descriptive chunks plus opaque
  access to `Code`. Disassembly lives in the sibling crate
  `erly-beam-disasm` (ready v0.1).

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
used in tests are reused from `erly-symbols` where they fit and
supplemented with new compiled-on-pinned-toolchain BEAMs where
the existing set does not exercise a needed shape (notably the
OTP-27/OTP-28 `LitT` compression boundary).

### Executable index-table structure

Executable admission validates import and export wire indices without resolving
atom index zero into a symbol. The index must fit the selected atom table;
arities are bounded by ERTS's argument limit and export labels are nonnegative.
This shares the existing index-table reader and does not change tooling table
resolution, which still requires a real name atom.
