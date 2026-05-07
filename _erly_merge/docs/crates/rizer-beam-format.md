# rizer-beam-format

Status: not started
Layer: 2 (see xtask layer map; depends on `rizer-symbols`, `rizer-etf`)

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
at layer 2 alongside `rizer-etf` (per ADR 0009 same-layer DAGs
are allowed; the BEAM-format -> ETF consumption is one-way); per
ADR 0002 it is sans-io.

## Scope

A `ParsedBeam` value holding a chunk index plus pre-decoded atom
table, plus a small surface of structural decoders for the chunks
that carry typed shape:

- **IFF container.** `ParsedBeam::parse(&[u8]) -> Result<ParsedBeam,
  BeamError>` validates the `FOR1 / size / BEAM` header, walks
  chunks (4-byte ASCII id, big-endian `u32` size, payload, 0..3
  zero-byte pad to 4-byte alignment), and rejects malformed input
  with typed errors (truncation, invalid magic, non-ASCII chunk id,
  chunk size exceeding form size, bad form size). Chunk payloads
  are borrowed slices into the input buffer; the parsed value
  borrows for its lifetime. Trailing bytes after the declared form
  end are silently ignored, matching `beam_lib`'s behaviour --
  some toolchains pad past the form length and rejecting them
  would refuse files that OTP itself accepts.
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
  surfaces it; payload-shape failures (truncation, invalid
  UTF-8, atom too long) collapse to
  `BeamError::AtomTableMalformed` without a source field.
- **Mandatory chunk gate.** OTP declares `Code`, `ExpT`, `ImpT`,
  and `StrT` mandatory. Their absence is a typed error
  (`BeamError::MandatoryChunkMissing { id }`) so consumers do not
  silently process a stripped or malformed BEAM. `AtU8` / `Atom`
  is treated as mandatory in addition, per the atom-table rule
  above.
- **Structural chunk decoders.** Each takes a borrowed payload
  slice plus the atom table and returns a typed value:
  - `AtU8` / `Atom` -- already pre-decoded (above).
  - `ExpT` -- `Vec<Export { name: Atom, arity: u32, label: u32 }>`.
  - `ImpT` -- `Vec<Import { module: Atom, name: Atom, arity: u32 }>`.
  - `LocT` -- `Vec<Local  { name: Atom, arity: u32, label: u32 }>`.
  - `Line` -- `LineTable { version: u32, flags: u32, num_instr: u32,
    files: Vec<&str>, entries: Vec<LineEntry> }` per the OTP
    BEAM line-table v0/v1/v2 layout.
  - `Attr` -- ETF blob via `rizer-etf::decode_term`. Returned as
    a `Term` so consumers can structurally match on attribute
    keys.
  - `CInf` -- ETF blob, same shape.
  - `Dbgi` -- `DebugInfo` enum: `Erlang { abstract_code: Term,
    compile_opts: Term }` for the `erl_abstract_code` backend,
    `Elixir { metadata: Term, specs: Term }` for `:elixir_erl`,
    `Other { backend: String, data: Term }` for unknown backends,
    `Encrypted { mode: String, payload: Vec<u8> }` for the
    encrypted form (1-byte zero marker, 1-byte mode-name length
    `N`, `N` raw UTF-8 bytes of the mode name, ciphertext), and
    `Empty` for `+strip`-built modules. Backend
    selection is structural; we do not call into the named
    backend module.
  - `Docs` -- ETF blob, EEP 48 documentation shape. Returned as
    a `Term`; structural decoding into a typed `Documentation`
    value is in Open questions until a documentation-shaped
    consumer surfaces.
  - `LitT` -- `Vec<Term>`. Compression toggle is detected by the
    leading `u32` word: `0` means uncompressed (OTP 28+), nonzero
    is the original-size header for a zlib-deflated payload (OTP
    27 and earlier). Decompression via `flate2`. The literal table
    body is a `u32` count followed by `<<N:32, Term:N/binary>>`
    pairs of ETF-encoded terms.
- **Opaque chunks.** `Code`, `StrT`, `FunT`, `Type`, `Spec`,
  `Meta`, `Recs`, `DbgB`, and any unknown chunk id are exposed
  as raw borrowed slices via `chunk(&[u8; 4]) -> Option<&[u8]>`
  and `chunks() -> &[(ChunkId, &[u8])]`. `Code` in particular is
  bytecode and its semantic decode lives in interpreter
  territory, out of scope here. Structural decoders for `Type`
  and `Spec` are anticipated when `rizer-spec` lands and are
  named in Open questions; v0.1 surfaces them as raw bytes so
  consumers can index the chunk position now and decode later.
- **Encode entry points.** `ParsedBeam::encode(&self) -> Vec<u8>`
  re-emits a BEAM file from a parsed value. Chunks the parser
  decoded structurally (`AtU8`, `ExpT`, `ImpT`, `LocT`, `Line`,
  `LitT`) re-encode from the structural form; opaque chunks
  re-emit their borrowed bytes verbatim. Padding bytes are zero;
  chunk order is preserved from the original (callers who want
  canonical order rebuild explicitly). Round-trip property:
  parse(bytes) -> encode -> bytes for fixtures whose original
  emitter zeroed the pads (every modern OTP/Elixir/Gleam
  toolchain does).
- **Errors.** `BeamError` covers truncation, bad magic, bad form
  size, non-ASCII chunk id, chunk size exceeding form size, atom
  table missing or malformed, mandatory chunk missing, ETF decode
  failure inside an ETF-bearing chunk, and `flate2` errors during
  `LitT` decompression. No `panic!` on user input.

## Out of scope

- **Bytecode execution and opcode-level `Code` chunk decode.** We
  read the chunk as bytes; the interpreter is not in this toolbox.
  Disassembly is anticipated as a future `rizer-beam-disasm` if a
  consumer demands it; not on the roadmap.
- **Encrypted-Dbgi decryption.** The encrypted form is surfaced
  structurally so consumers know it is encrypted; key handling is
  user-side. Out of scope to bind a crypto backend at this layer.
- **Pre-OTP-20 `Abst` chunk.** OTP 20+ computes abstract code
  from `Dbgi` on demand; `Abst` is legacy and not produced by any
  in-scope toolchain version. We expose it as opaque bytes for
  forensic readers but do not decode it. The supported OTP range
  is 23+ to match the rest of the toolbox.
- **Whole-file gzip wrapper.** OTP's `compile:file/2` accepts a
  `compressed` option that gzip-wraps the BEAM. The decision for
  v0.1 is to require a pre-decompressed input -- callers that
  need transparent gzip wrap us with their own
  `flate2::read::GzDecoder`. Open questions tracks the inversion
  if a real consumer hits this often enough to make the wrap
  irritating.
- **Mutating builder API.** v0.1 ships parse + structural
  decoders + a re-emit encoder. A "build a BEAM from scratch"
  API is anticipated when a code-generation consumer surfaces;
  not on the roadmap.
- **Salsa, async, logging.** Per ADRs 0002 and 0003 a
  `rizer-beam-format-salsa` adapter ships when a consumer
  demands; this crate stays sans-io and `Send + Sync + 'static`.
- **DoS hardening.** Per stewardship trust model, this crate
  trusts user-supplied bytes from the user's own toolchain. We
  cap chunk count and ETF nested-term depth at sensible defaults
  to prevent stack overflow on malformed input; we do not harden
  against attacker-tuned inputs.

## Definition of done for v0.1

- IFF container parser with the surface above and typed errors
  for every malformed-input case.
- Atom table pre-decoded at parse time (`AtU8` preferred, `Atom`
  fallback). Construction goes through `Atom::from_utf8` /
  `Atom::from_latin1` in `rizer-symbols` so atom-length and
  encoding errors surface with the existing typed shape.
- Structural decoders for `ExpT`, `ImpT`, `LocT`, `Line`, `Attr`,
  `CInf`, `Dbgi`, `Docs`, `LitT`. Each tested against a real
  fixture and an oracle entry (see Test strategy).
- Re-emit encoder that round-trips the in-scope fixtures
  byte-for-byte (modulo any pad-byte non-canonicalities, which
  the property tests assert do not appear in our committed
  fixtures; if they did, the encoder would need to preserve
  them and the property would relax to "equivalent IFF").
- Differential oracle (per ADR 0008) at
  `crates/rizer-beam-format/tests/fixtures/beam_oracle.toml`,
  generated by `cargo xtask gen-beam-format-oracle` driving
  `oracles/beam-format/probe.erl`. The probe runs `beam_lib:chunks/2`
  on each curated fixture and captures: the chunk-id list in
  order, the atom table, and per-chunk structural shape for the
  chunks `beam_lib` natively decodes (atoms, exports, imports,
  locals, attributes, compile_info, debug_info, documentation,
  literals, line). Test asserts our decoders produce equivalent
  values.
- Real-fixture tests against committed BEAMs from each in-scope
  language family (Erlang, Elixir, Gleam) plus at least one
  pre-OTP-28 BEAM (compressed `LitT`) and one OTP-28 BEAM
  (uncompressed `LitT`) so both compression branches are
  exercised by realfixture tests, not only the oracle.
- Round-trip property test: parse -> encode -> equals original
  for every fixture in scope.
- Layer 2 entry in `crates/xtask/src/main.rs::layer_map`
  (depends on `rizer-symbols`, `rizer-etf`). All five gates
  green: `cargo build`, `cargo clippy --workspace --all-targets
  -- -D warnings`, `cargo test --workspace`,
  `cargo fmt --check --all`, `cargo xtask check-layers`.
- Public API has no `unsafe`, no panics on user input, no
  `unwrap` in non-test code.
- Scope-doc Status bumped to `v0.1 ready` and the Per-crate
  at-a-glance row in `02-roadmap.md` updated.

## Performance budget

- Workload: hot in two consumers. (1) Static analysis and HCR
  safety: read N modules from a release tarball, walk chunks,
  decode `Dbgi` and `Attr` for every module. Typical N is a few
  thousand modules in a real release; per-module BEAM size
  ranges from a few KB to a few hundred KB. (2) Cluster explorer
  walking loaded modules from a remote node: same shape but
  fetched lazily.
- Budget:
  - IFF container parse (chunk index only, no chunk decode):
    O(microseconds) for a typical BEAM. The walk is one pass
    over the buffer with no allocation beyond the chunk vector.
  - Atom table decode: bounded by atom count. A typical module
    has 50-500 atoms; budget is sub-millisecond, dominated by
    `Arc<str>` allocation per atom.
  - `Dbgi` decode: dominated by ETF decode of the inner term
    plus `flate2` for compressed `LitT`-style payloads. Inherits
    `rizer-etf`'s budget. A 50 KB Dbgi blob decodes in under a
    millisecond.
  - Per-chunk structural decoders (`ExpT`, `ImpT`, `LocT`,
    `Line`): bounded linear in entry count. Hundreds of
    nanoseconds per entry.
- Benchmarks: Criterion target in
  `crates/rizer-beam-format/benches/parse.rs`. Three input
  sizes (small Erlang module, medium Elixir module, large
  release-shaped Erlang module) for parse-only and
  parse-plus-decode-all. Re-run when the parser or any
  structural decoder changes.

## Test strategy

- **Real fixtures.** Committed BEAMs covering: an Erlang module
  (small + idiomatic), an Elixir module (with `:elixir_erl`
  Dbgi), a Gleam module (Erlang-emitted target), a pre-OTP-28
  module (compressed `LitT`), and an OTP-28 module
  (uncompressed `LitT`). Stored under
  `crates/rizer-beam-format/tests/fixtures/`. The
  cross-language Gleam fixture from `rizer-symbols` is reused
  where it fits.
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
  `crates/rizer-beam-format/tests/fixtures/beam_oracle.toml`
  pinned by `cargo xtask gen-beam-format-oracle`. Inputs are
  the committed BEAM fixtures; the probe runs
  `beam_lib:chunks(File, [atoms, exports, imports, locals,
  attributes, compile_info, debug_info, documentation,
  literals, line])` on each and captures the structural
  output. Test in `tests/beam_oracle.rs` asserts our decoders
  produce equivalent values per chunk type. The oracle is the
  proof that our chunk decoders match `beam_lib`; the realfixture
  tests are the proof that we handle real-world variance.
- **Fuzz target.** Deferred to a follow-on item, mirroring
  `rizer-etf`. The IFF parser's reject cases are exhaustively
  named in unit tests; `flate2` carries its own fuzzing record;
  ETF fuzzing is `rizer-etf`'s concern. A BEAM-shape fuzz
  corpus seeded from the committed fixtures lands when an
  application surfaces a parser regression that property
  tests miss.

## Runtime stance

Sans-io. Pure data + parsers. `Send + Sync + 'static` where the
parsed value owns its data; the borrowed-slice `ParsedBeam<'a>`
shape is also exposed for the zero-copy fast path and is bound
to the input buffer's lifetime. Std-only at the public surface
plus `flate2` for compressed `LitT` and `rizer-etf` for ETF
payloads. `flate2` is a default dependency for the same reason
as in `rizer-etf`: real BEAMs from OTP 27 and earlier carry
compressed `LitT`, and a feature flag gating decompression
would split contributors who can read newer BEAMs from those
who cannot.

## Open questions

1. **Owned vs borrowed `ParsedBeam`.** A borrowed
   `ParsedBeam<'a>` is the zero-copy shape and matches how
   `rizer-etf` returns borrowed slices. An owned
   `OwnedParsedBeam` (chunks copied into `Vec<u8>`s) is more
   ergonomic when the source bytes go out of scope. v0.1
   targets the borrowed shape; an owned wrapper lands when a
   consumer demands it. Decision deadline: v0.1 implementation.
2. **Structural decoder for `Docs`.** EEP 48 documentation has
   a known shape (`{Anno, BeamLanguage, Format, ModuleDoc, Metadata,
   Docs}`). A typed `Documentation` value would be more
   ergonomic than a raw `Term` for documentation-shaped
   consumers. v0.1 returns the raw `Term`; a structural
   decoder lands when a documentation-shaped consumer
   surfaces (likely never -- `ex_doc` and `edoc` already
   exist as upstream tools).
3. **Structural decoders for `Type` and `Spec`.** The chunk
   payloads are ETF-encoded type-system data emitted by the
   compiler. v0.1 surfaces them as raw bytes; structural
   decoding is `rizer-spec`'s territory (phase 6). When
   `rizer-spec` lands, it pulls these bytes from
   `rizer-beam-format` and decodes them; this crate does not
   grow a dependency on `rizer-spec` (layer rule).
4. **Whole-file gzip wrapper.** `compile:file/2` with the
   `compressed` option produces a gzip-wrapped BEAM. v0.1
   requires pre-decompressed input. Re-evaluate when a
   consumer hits this often enough that wrapping our entry
   point in `GzDecoder` is annoying.
5. **Fuzz target.** Same shape as `rizer-etf`: deferred until
   a parser regression motivates it.
6. **Bulk-throughput benchmark.** The performance budget above
   is workload-described, not measured. Land Criterion numbers
   alongside the implementing items, document inline.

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
used in tests will be reused from `rizer-symbols` where they
fit and supplemented with new compiled-on-pinned-toolchain
BEAMs where the existing set does not exercise a needed
shape (notably the OTP-27/OTP-28 `LitT` compression boundary).
