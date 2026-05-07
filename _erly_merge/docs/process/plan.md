# rizer plan

The rolling-resolution plan. Detail decreases with distance from
*Now*. Past items are pruned; the doc is forward-looking.

Target: <=150 lines. Far-term sections stay short by design --
detail in *Eventually* is a smell.

See `loop.md` for how to update this file.

## Update protocol

- Work moves *out* of *Now* when complete (deleted, not struck
  through).
- Items move *into* *Now* from *Up next* when work begins.
- *Recent discoveries* gets distilled and emptied at each loop
  step. A non-empty discoveries section after a commit means the
  loop was not followed.
- *Eventually* mostly points at the roadmap; do not duplicate
  the roadmap here.

## Now

**Phase 2 item 13: rizer-cookie implementation.**

Items 11 (scope doc) + 12 (skeleton) landed. Item 13 fills in
the body: path resolution, permission check, content
validation, and the unit + permission tests. ADR 0008 oracle
follows in item 14.

- Implement `read_from_path(path: &Path) -> Result<Cookie, CookieError>`:
  open file, fetch `Metadata`, validate file type is regular,
  validate Unix permission bits (`mode & 0o077 == 0`), read
  body, validate against OTP's `check_cookie/check_cookie1`
  rules, construct `Atom::from_utf8(body)`, wrap in `Cookie`.
- Implement `read_default()`: resolve `$HOME` via
  `std::env::var("HOME")`, append `.erlang.cookie`, delegate
  to `read_from_path`. If `$HOME` unset, return
  `CookieError::NotFound` (the XDG fallback is documented as
  v0.2 in scope-doc Open question 2).
- Unit tests: each `check_cookie` reject path against
  hand-built body strings (empty, all-whitespace, single
  printable char, body + newline, body + CRLF, body + space,
  non-printable byte mid-body, length cap edge).
- Permission tests: write a temp cookie file at known modes
  (0o600, 0o644, 0o400, 0o400|0o010), verify acceptance per
  the rule. Skip on Windows.
- Real-fixture happy path: a committed cookie file under
  `crates/rizer-cookie/tests/fixtures/` with known content
  and 0o600 mode. Note: git can't preserve mode bits across
  clones portably; the test sets the mode at runtime before
  reading.
- All five gates green.
- Item 14 (oracle) and item 15 (v0.1 closeout) follow.

Item 8 closed in commits e267070, 46427d3, 39a507a, 468b322.
Item 9 adds the round-trip encoder and the beam_lib-driven oracle.

### Encoder

- Implement `ParsedBeam::encode(&self) -> Vec<u8>`. Re-emit the
  IFF form: `b"FOR1" + size:32 + b"BEAM" + chunks`.
- For each chunk: emit `id + size:32 + payload`, then 0..=3 zero
  pad bytes to 4-byte alignment. Use the borrowed `RawChunk::data`
  slices verbatim; the structural decoders are read-only views,
  not encode sources.
- Round-trip property test: for every committed real-fixture BEAM,
  `parse(bytes).encode()` is byte-equal to `bytes`. The fixtures
  we have (test_simple.beam, cross_lang_calls_gleam.beam) zero
  their pad bytes, so byte-equal is the right invariant.
- Unit test: round-trip a hand-built minimal BEAM through
  parse + encode, byte-equal.

### Differential oracle (ADR 0008)

- `cargo xtask gen-beam-format-oracle` subcommand drives
  `oracles/beam-format/probe.erl` against the curated input set
  in `oracles/beam-format/inputs.toml`. The probe runs
  `beam_lib:chunks/2` for each fixture and captures a structural
  digest: chunk-id list in order, atom-table contents, exports
  list, imports list, locals list, attributes term, compile-info
  term, line-table summary.
- The committed oracle at
  `crates/rizer-beam-format/tests/fixtures/beam_oracle.toml`
  pins the digest. Test in `tests/beam_oracle.rs` parses each
  fixture with our decoder and asserts the structural fields
  match the oracle entry. Differential checking gives us the
  beam_lib cross-reference per ADR 0008.
- Inputs: the existing test_simple.beam and
  cross_lang_calls_gleam.beam fixtures. v0.1 closeout (item 10)
  adds an OTP-27 fixture for the LitT compression branch.
- Mirror the rizer-etf oracle layout: `xtask oracle.rs` already
  has helpers (`load_inputs<T>`, `run_command`, `render_body<T>`,
  `write_oracle_file`); reuse them.

### Item-9 closeout

- All five gates green.
- Round-trip property holds for every fixture.
- Oracle file committed; test asserts on the structural digest;
  no hand-edits, regeneration only via xtask.
- Plan rolls forward to item 10 (v0.1 closeout per the ADR 0005
  v0.1-close checklist).

8a-8c landed in commits e267070, 46427d3, 39a507a. 8d closes
item 8 with the literal table.

- Wire format per `lib/compiler/src/beam_asm.erl::build_literal_chunk/2`:
  ```
  <<MarkerOrSize:32, Body/binary>>
  ```
  - MarkerOrSize == 0: OTP 28+ uncompressed. Body is the literal
    table directly.
  - MarkerOrSize != 0: OTP 27 and earlier. Body is zlib-compressed;
    MarkerOrSize is the original byte size for sanity-checking.
  - The literal table itself: `<<NumLits:32, [<<N:32, Term:N/binary>>]>>`
    where each Term is a term_to_binary-with-prefix blob.
- Add `literals() -> Option<Result<Vec<Term>, BeamError>>` on
  ParsedBeam.
- Use `flate2::read::ZlibDecoder` for the OTP 27 compressed
  branch. Wrap io::Error as `BeamError::Decompress { chunk:
  *b"LitT", message }`.
- After decompression (or directly for uncompressed), walk the
  literal table: read NumLits, then for each entry read N:32 and
  decode the next N bytes via `rizer_etf::decode_with_prefix`.
  ETF errors wrap as `EtfDecode { chunk: *b"LitT", source }`.
- Pre-allocation cap at `num_lits.min(remaining_bytes / 5)` (each
  literal is at least 5 bytes: 4-byte length + 1-byte ETF version).
- Reject paths via UnexpectedTermShape: header truncated,
  num_lits-driven entry walk overruns, individual entry length
  overruns. ETF failures via EtfDecode. Decompression failures
  via Decompress.
- Tests: hand-construct uncompressed and compressed payloads with
  small literal tables. Reject paths for truncation, bad
  decompression, ETF decode failure. Real-fixture test against
  test_simple.beam (which uses OTP 28+ uncompressed form).
- All five gates green.
- Item 9 (encoder + ADR 0008 oracle) follows; item 10 closes v0.1.

Item 8 is split: 8a (ExpT/ImpT/LocT + Attr/CInf/Docs), 8b (Dbgi)
landed in commits e267070 and 46427d3. 8c is `Line`; 8d is `LitT`.

- Wire format header per
  `lib/compiler/src/beam_asm.erl::build_line_table/2`:
  `<<Ver:32, Bits:32, NumLineInstrs:32, NumLines:32, NumFnames:32,
   Lines/binary, Fnames/binary>>`.
  - `Ver` is `0` (current). `Bits` is a flag word
    (`?BEAMFILE_FORCE_LINE_COUNTERS bor ?BEAMFILE_EXECUTABLE_LINE`).
  - `Lines` is `NumLines` line-items emitted by
    `encode_line_items/2`. Each item is `encode(?tag_i, Line)`
    when the `FnameIndex` is unchanged, or `encode(?tag_a, Fname)`
    followed by `encode(?tag_i, Line)` when it changes. Decoder
    accumulates current file_index across the sequence.
  - `Fnames` is `NumFnames` entries each `<<Len:16, Name:Len/binary>>`.
- **Encoding complexity worth flagging up front.** `encode/2`
  in beam_asm.erl emits the BEAM tagged-value encoding with
  three forms:
  1. 1-byte: `(N << 4) | tag` for `N < 16`.
  2. 2-byte: `[((N >> 3) & 0xE0) | tag | 0x08, N & 0xFF]` for
     `16 <= N < 0x800` (2048).
  3. N-byte (`Num >= 2`): `[((Num-2) << 5) | 0x18 | tag, Bytes...]`.
  4. Huge (`Num > 8`): `[0xF8 | tag, encode(tag_u, Num-9), Bytes...]`.
  Tags are bits 2-0 of the first byte (`tag_u`, `tag_i`, `tag_a`).
  The existing `decode_beam_arg_val` helper used for AtU8 atom
  names only implements forms 1 and 2 -- sufficient because
  atom-name lengths are bounded under 256, but **insufficient
  for Line decoding** since line numbers >= 2048 are reachable
  in real source files. Implementer needs to either generalise
  `decode_beam_arg_val` to handle all four forms, or extract a
  full `decode_beam_tag_value(data, pos) -> Option<(tag, value, next_pos)>`
  helper used by both Line and (when generalising) AtU8.
- Add `lines() -> Option<Result<LineTable, BeamError>>` to
  `ParsedBeam`. Line is optional.
- Decoded shape uses the existing `LineTable { version, flags,
  num_instr, files: Vec<String>, entries: Vec<LineEntry> }`
  declared in `chunk.rs`.
- Reject paths via `UnexpectedTermShape { chunk: *b"Line", detail }`
  for: truncated header, `NumLines`-driven entry walk overruns
  payload, `NumFnames`-driven name walk overruns, file-name
  length-prefix exceeds payload, name bytes invalid UTF-8.
- Tests: hand-construct minimal Line chunks exercising the
  1/2/N-byte encoding forms and the file_index accumulator
  transition. One real-fixture test that decodes test_simple.beam's
  Line chunk and verifies a sensible structural shape (entry count
  > 0, files non-empty, every entry's file_index < files.len()).
- All five gates green.
- 8d (LitT compression toggle) follows.

## Eventually

Phases 2-11 of `docs/design/02-roadmap.md`. Detail there, not
here. Pull items into *Soon* as they come into view.

## End state

`rizer` is "as far as we want to take it" when the foundations
have proved solid through real use, the applications worth
building exist (cluster explorer, HCR safety, possibly more),
and the maintenance burden is sustainable. There is no formal
finish line; the maintainer declares done. Until then, the loop
runs.

## Open questions

- **First foundation crate to hit 1.0.** Likely `rizer-etf`
  given its finite scope and that v0.1 is now complete. Confirm
  or revise after `rizer-beam-format` lands and uses `rizer-etf`
  in anger.

Crate-specific open questions (fuzz target, bulk-binary decode
benchmark) live in `docs/crates/rizer-etf.md`.

## Recent discoveries

(empty)
