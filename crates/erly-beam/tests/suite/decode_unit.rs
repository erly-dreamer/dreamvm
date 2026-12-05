//! IFF container parser unit tests.
//!
//! Hand-constructed canonical bytes via the `build_beam` helper cover
//! both directions: the reject cases (one per error path, asserting the
//! specific error variant via pattern matching) and the positive parse
//! cases (chunks and atoms decoded as declared). Mirrors the erly-etf
//! decode_unit.rs style.

use erly_beam::{
    AtomEncoding, AtomError, BeamError, Chunk, DebugInfo, EncodeError, LineEntry, LineFile,
    ParsedBeam, encode_chunks,
};
use erly_etf::DecodeError;

// ---------------------------------------------------------------------------
// BEAM builder helper
// ---------------------------------------------------------------------------
//
// Builds a well-formed BEAM form from a list of (id, payload) pairs.
//
// Layout produced:
//   b"FOR1" <form_size:32be> b"BEAM" [chunks...]
//
// Each chunk:
//   <id:4> <size:32be> <payload> <0..=3 zero pad bytes to 4-byte alignment>
//
// form_size = 4 (the b"BEAM" tag) + total chunk bytes including pads.
fn build_beam(chunks: &[(&[u8; 4], &[u8])]) -> Vec<u8> {
    let mut chunk_bytes: Vec<u8> = Vec::new();
    for (id, payload) in chunks {
        let size = payload.len() as u32;
        chunk_bytes.extend_from_slice(*id);
        chunk_bytes.extend_from_slice(&size.to_be_bytes());
        chunk_bytes.extend_from_slice(payload);
        // Zero-pad to 4-byte alignment.
        let pad = (4 - (payload.len() % 4)) % 4;
        chunk_bytes.extend(std::iter::repeat_n(0u8, pad));
    }
    // form_size covers b"BEAM" (4) + all chunk bytes.
    let form_size = (4 + chunk_bytes.len()) as u32;

    let mut out: Vec<u8> = Vec::new();
    out.extend_from_slice(b"FOR1");
    out.extend_from_slice(&form_size.to_be_bytes());
    out.extend_from_slice(b"BEAM");
    out.extend_from_slice(&chunk_bytes);
    out
}

// Build a minimal valid AtU8 payload for a list of atom names (classic form,
// count as unsigned u32, each atom <<Len:8, Name/binary>>).
// Helper domain: each name must fit the classic one-byte length field
// (at most 255 bytes); callers pass short module names.
fn build_atu8(names: &[&str]) -> Vec<u8> {
    let mut out = Vec::new();
    out.extend_from_slice(&(names.len() as u32).to_be_bytes());
    for name in names {
        let b = name.as_bytes();
        out.push(b.len() as u8);
        out.extend_from_slice(b);
    }
    out
}

// Build a legacy Atom payload (same wire shape as classic AtU8 but latin-1).
// Helper domain: each name must fit the classic one-byte length field
// (at most 255 bytes); callers pass short ASCII or single-byte latin-1
// names.
fn build_atom_latin1(names: &[&[u8]]) -> Vec<u8> {
    let mut out = Vec::new();
    out.extend_from_slice(&(names.len() as u32).to_be_bytes());
    for name in names {
        out.push(name.len() as u8);
        out.extend_from_slice(name);
    }
    out
}

// A minimal valid BEAM that passes all parse checks.
fn minimal_valid_beam() -> Vec<u8> {
    let atu8 = build_atu8(&["mymod", "hello"]);
    build_beam(&[
        (b"AtU8", &atu8),
        (b"Code", &[]),
        (b"ExpT", &[]),
        (b"ImpT", &[]),
        (b"StrT", &[]),
    ])
}

// ---------------------------------------------------------------------------
// Truncation cases
// ---------------------------------------------------------------------------

#[test]
fn parse_empty_is_truncated() {
    let err = ParsedBeam::parse(&[]).unwrap_err();
    assert!(
        matches!(
            err,
            BeamError::Truncated {
                offset: 0,
                needed: 12
            }
        ),
        "unexpected error: {err}"
    );
}

#[test]
fn parse_short_header_is_truncated() {
    // 4 bytes: only b"FOR1", need 8 more.
    let err = ParsedBeam::parse(b"FOR1").unwrap_err();
    assert!(
        matches!(
            err,
            BeamError::Truncated {
                offset: 0,
                needed: 8
            }
        ),
        "unexpected error: {err}"
    );
}

// ---------------------------------------------------------------------------
// Magic checks
// ---------------------------------------------------------------------------

#[test]
fn parse_bad_magic_for1() {
    // Wrong first 4 bytes.
    let mut beam = minimal_valid_beam();
    beam[0..4].copy_from_slice(b"FOR2");
    assert!(
        matches!(
            ParsedBeam::parse(&beam).unwrap_err(),
            BeamError::InvalidMagic
        ),
        "expected InvalidMagic"
    );
}

#[test]
fn parse_bad_magic_beam() {
    // Right FOR1, wrong BEAM tag.
    let mut beam = minimal_valid_beam();
    beam[8..12].copy_from_slice(b"BEEM");
    assert!(
        matches!(
            ParsedBeam::parse(&beam).unwrap_err(),
            BeamError::InvalidMagic
        ),
        "expected InvalidMagic"
    );
}

// ---------------------------------------------------------------------------
// Form size
// ---------------------------------------------------------------------------

#[test]
fn parse_bad_form_size() {
    // Claim a form larger than the actual buffer.
    let mut beam = minimal_valid_beam();
    let actual = beam.len();
    // Declare form size of 0x0FFFFFFF -- far larger than the buffer.
    let bad_declared: u32 = 0x0FFF_FFFF;
    beam[4..8].copy_from_slice(&bad_declared.to_be_bytes());
    let err = ParsedBeam::parse(&beam).unwrap_err();
    assert!(
        matches!(
            err,
            BeamError::BadFormSize { declared, actual: a }
                if declared == bad_declared as usize && a == actual
        ),
        "unexpected error: {err}"
    );
}

// ---------------------------------------------------------------------------
// Chunk header issues
// ---------------------------------------------------------------------------

#[test]
fn parse_chunk_header_truncated() {
    // Valid BEAM header + b"BEAM" tag + 4 bytes of a chunk id, but no chunk
    // size word.  We splice in the partial chunk header manually so that the
    // form-size header still says the data is there.
    let partial_chunk = b"Code"; // 4 bytes -- just the id, no size word
    let form_size = 4 + partial_chunk.len(); // b"BEAM" + 4 bytes
    let mut beam: Vec<u8> = Vec::new();
    beam.extend_from_slice(b"FOR1");
    beam.extend_from_slice(&(form_size as u32).to_be_bytes());
    beam.extend_from_slice(b"BEAM");
    beam.extend_from_slice(partial_chunk);

    let err = ParsedBeam::parse(&beam).unwrap_err();
    assert!(
        matches!(
            err,
            BeamError::Truncated {
                offset: 12,
                needed: 4
            }
        ),
        "unexpected error: {err}"
    );
}

#[test]
fn parse_non_printable_chunk_id() {
    // The chunk-id gate admits only printable ASCII (b' '..=b'~').
    // Build a BEAM whose chunk id carries a non-printable control
    // byte (0x00); a byte >= 0x80 is covered by
    // `parse_non_ascii_chunk_id` below.
    let size_bytes = 0u32.to_be_bytes();
    let form_size: u32 = 4 + 4 + 4; // b"BEAM" + id(4) + size(4)
    let mut beam: Vec<u8> = Vec::new();
    beam.extend_from_slice(b"FOR1");
    beam.extend_from_slice(&form_size.to_be_bytes());
    beam.extend_from_slice(b"BEAM");
    beam.extend_from_slice(b"\x00ode"); // non-printable first byte
    beam.extend_from_slice(&size_bytes);

    let err = ParsedBeam::parse(&beam).unwrap_err();
    assert!(
        matches!(err, BeamError::NonAsciiChunkId { offset: 12 }),
        "unexpected error: {err}"
    );
    assert!(
        err.to_string()
            .contains("non-printable chunk id at offset 12"),
        "diagnostic must name the printable-range rejection: {err}"
    );
}

#[test]
fn parse_non_ascii_chunk_id() {
    // The same gate also rejects non-ASCII bytes (>= 0x80): the id
    // here starts with 0xC3, inside no printable range.
    let size_bytes = 0u32.to_be_bytes();
    let form_size: u32 = 4 + 4 + 4; // b"BEAM" + id(4) + size(4)
    let mut beam: Vec<u8> = Vec::new();
    beam.extend_from_slice(b"FOR1");
    beam.extend_from_slice(&form_size.to_be_bytes());
    beam.extend_from_slice(b"BEAM");
    beam.extend_from_slice(b"\xC3ode"); // non-ASCII first byte
    beam.extend_from_slice(&size_bytes);

    let err = ParsedBeam::parse(&beam).unwrap_err();
    assert!(
        matches!(err, BeamError::NonAsciiChunkId { offset: 12 }),
        "unexpected error: {err}"
    );
}

#[test]
fn parse_chunk_size_overruns_form_reports_declared_and_available_bytes() {
    // Build a BEAM where the AtU8 chunk declares a size that runs past
    // the form end. The parser rejects the chunk, carrying the chunk
    // id, header offset, the declared size, and the bytes actually
    // available after the chunk header.
    let atu8_payload = build_atu8(&["mymod"]);
    let base = build_beam(&[(b"AtU8", &atu8_payload)]);
    let mut beam = base;
    let inflated = (atu8_payload.len() as u32) + 1000;
    // The AtU8 chunk size field is at offset 16 (12 + 4).
    beam[16..20].copy_from_slice(&inflated.to_be_bytes());
    let available = beam.len() - 20;

    let err = ParsedBeam::parse(&beam).unwrap_err();
    assert!(
        matches!(
            err,
            BeamError::BadChunkSize {
                ref id,
                offset: 12,
                size,
                actual,
            } if id == "AtU8" && size == inflated as usize && actual == available
        ),
        "unexpected error: {err}"
    );
}

// ---------------------------------------------------------------------------
// Atom table
// ---------------------------------------------------------------------------

#[test]
fn parse_atom_table_missing() {
    // A BEAM with no AtU8 or Atom chunk at all (just Code/ExpT/ImpT/StrT).
    let beam = build_beam(&[
        (b"Code", &[]),
        (b"ExpT", &[]),
        (b"ImpT", &[]),
        (b"StrT", &[]),
    ]);
    assert!(
        matches!(
            ParsedBeam::parse(&beam).unwrap_err(),
            BeamError::AtomTableMissing
        ),
        "expected AtomTableMissing"
    );
}

#[test]
fn parse_atom_table_malformed() {
    // AtU8 chunk with a count that says 3 atoms but no actual data.
    let truncated_atu8: &[u8] = &[0, 0, 0, 3]; // count=3 but no atom bytes
    let beam = build_beam(&[
        (b"AtU8", truncated_atu8),
        (b"Code", &[]),
        (b"ExpT", &[]),
        (b"ImpT", &[]),
        (b"StrT", &[]),
    ]);
    assert!(
        matches!(
            ParsedBeam::parse(&beam).unwrap_err(),
            BeamError::AtomTableMalformed
        ),
        "expected AtomTableMalformed"
    );
}

#[test]
fn parse_atu8_long_form_truncated() {
    // Long-form AtU8: count word = -1 (one atom). Length tag for length 3
    // is `(3 << 4) | 0x00 = 0x30`, then we provide only 1 of the 3
    // expected name bytes -- expect AtomTableMalformed.
    let mut payload = Vec::new();
    payload.extend_from_slice(&(-1i32).to_be_bytes()); // signed -> long form
    payload.push(0x30); // 1-byte tag-u: length = 3
    payload.push(b'a'); // only 1 of 3 name bytes

    let beam = build_beam(&[
        (b"AtU8", &payload),
        (b"Code", &[]),
        (b"ExpT", &[]),
        (b"ImpT", &[]),
        (b"StrT", &[]),
    ]);
    assert!(
        matches!(
            ParsedBeam::parse(&beam).unwrap_err(),
            BeamError::AtomTableMalformed
        ),
        "expected AtomTableMalformed for truncated long-form atom"
    );
}

#[test]
fn parse_atu8_long_form_unsupported_tag() {
    // Long-form AtU8: count word = -1, tag byte 0x18 has both bit 3 and
    // bit 4 set -- not a 1-byte form (bit 3 set) and not a 2-byte form
    // (bit 4 set). decode_beam_arg_val returns None on this; the parser
    // surfaces it as AtomTableMalformed.
    let mut payload = Vec::new();
    payload.extend_from_slice(&(-1i32).to_be_bytes());
    payload.push(0x18); // unsupported tag form
    payload.push(b'a');

    let beam = build_beam(&[
        (b"AtU8", &payload),
        (b"Code", &[]),
        (b"ExpT", &[]),
        (b"ImpT", &[]),
        (b"StrT", &[]),
    ]);
    assert!(
        matches!(
            ParsedBeam::parse(&beam).unwrap_err(),
            BeamError::AtomTableMalformed
        ),
        "expected AtomTableMalformed for unsupported tag-u form"
    );
}

#[test]
fn parse_atu8_long_form_i32_min_count() {
    // Long-form AtU8: count word = i32::MIN (raw 0x80000000). Naive
    // negation would overflow; the parser uses unsigned_abs and caps
    // pre-allocation, so this surfaces cleanly as AtomTableMalformed
    // (the payload doesn't have ~2 billion atoms after the count word).
    let mut payload = Vec::new();
    payload.extend_from_slice(&i32::MIN.to_be_bytes());
    // No actual atom data follows -- the per-entry walk truncates.

    let beam = build_beam(&[
        (b"AtU8", &payload),
        (b"Code", &[]),
        (b"ExpT", &[]),
        (b"ImpT", &[]),
        (b"StrT", &[]),
    ]);
    assert!(
        matches!(
            ParsedBeam::parse(&beam).unwrap_err(),
            BeamError::AtomTableMalformed
        ),
        "expected AtomTableMalformed for i32::MIN count word"
    );
}

#[test]
fn parse_atom_table_invalid_utf8() {
    // AtU8 with a name that is not valid UTF-8.
    let mut payload = Vec::new();
    payload.extend_from_slice(&1u32.to_be_bytes()); // count = 1
    payload.push(3u8); // name length = 3
    payload.extend_from_slice(&[0xFF, 0xFE, 0xFD]); // invalid UTF-8

    let beam = build_beam(&[
        (b"AtU8", &payload),
        (b"Code", &[]),
        (b"ExpT", &[]),
        (b"ImpT", &[]),
        (b"StrT", &[]),
    ]);
    // Invalid UTF-8 in an AtU8 name routes to BadAtomConstruction, not
    // AtomTableMalformed. AtomTableMalformed is reserved for structural
    // byte-layout failures (truncated payload, bad length fields, etc.);
    // BadAtomConstruction carries the typed AtomError from erly-symbols.
    assert!(
        matches!(
            ParsedBeam::parse(&beam).unwrap_err(),
            BeamError::BadAtomConstruction {
                chunk,
                source: AtomError::InvalidUtf8,
            } if &chunk == b"AtU8"
        ),
        "expected BadAtomConstruction(InvalidUtf8) for invalid UTF-8 atom name"
    );
}

// ---------------------------------------------------------------------------
// Mandatory chunk gate
// ---------------------------------------------------------------------------

// The gate checks in declaration order: Code, ExpT, ImpT, StrT.
// The first missing one is reported.

#[test]
fn parse_mandatory_chunk_missing_code() {
    let atu8 = build_atu8(&["mymod"]);
    // Code absent; ExpT/ImpT/StrT present.
    let beam = build_beam(&[
        (b"AtU8", &atu8),
        (b"ExpT", &[]),
        (b"ImpT", &[]),
        (b"StrT", &[]),
    ]);
    let err = ParsedBeam::parse(&beam).unwrap_err();
    assert!(
        matches!(err, BeamError::MandatoryChunkMissing { id } if &id == b"Code"),
        "unexpected error: {err}"
    );
}

#[test]
fn parse_mandatory_chunk_missing_expt() {
    let atu8 = build_atu8(&["mymod"]);
    // Code present; ExpT absent.
    let beam = build_beam(&[
        (b"AtU8", &atu8),
        (b"Code", &[]),
        (b"ImpT", &[]),
        (b"StrT", &[]),
    ]);
    let err = ParsedBeam::parse(&beam).unwrap_err();
    assert!(
        matches!(err, BeamError::MandatoryChunkMissing { id } if &id == b"ExpT"),
        "unexpected error: {err}"
    );
}

#[test]
fn parse_mandatory_chunk_missing_impt() {
    let atu8 = build_atu8(&["mymod"]);
    // Code, ExpT present; ImpT absent.
    let beam = build_beam(&[
        (b"AtU8", &atu8),
        (b"Code", &[]),
        (b"ExpT", &[]),
        (b"StrT", &[]),
    ]);
    let err = ParsedBeam::parse(&beam).unwrap_err();
    assert!(
        matches!(err, BeamError::MandatoryChunkMissing { id } if &id == b"ImpT"),
        "unexpected error: {err}"
    );
}

#[test]
fn parse_mandatory_chunk_missing_strt() {
    let atu8 = build_atu8(&["mymod"]);
    // Code, ExpT, ImpT present; StrT absent.
    let beam = build_beam(&[
        (b"AtU8", &atu8),
        (b"Code", &[]),
        (b"ExpT", &[]),
        (b"ImpT", &[]),
    ]);
    let err = ParsedBeam::parse(&beam).unwrap_err();
    assert!(
        matches!(err, BeamError::MandatoryChunkMissing { id } if &id == b"StrT"),
        "unexpected error: {err}"
    );
}

// ---------------------------------------------------------------------------
// Happy paths
// ---------------------------------------------------------------------------

#[test]
fn parse_minimal_valid_beam() {
    // Self-check the build_beam helper: build a minimal fixture, parse
    // it, and assert the decoded chunk inventory and atom table.
    let atu8 = build_atu8(&["mymod", "hello"]);
    let beam = build_beam(&[
        (b"AtU8", &atu8),
        (b"Code", &[]),
        (b"ExpT", &[]),
        (b"ImpT", &[]),
        (b"StrT", &[]),
    ]);
    let parsed = ParsedBeam::parse(&beam).expect("should parse minimal valid BEAM");

    // 5 chunks total.
    assert_eq!(parsed.chunks().len(), 5, "expected 5 chunks");

    // Atoms decoded correctly (2 atoms, 0-indexed in the returned slice).
    let atoms = parsed.atoms();
    assert_eq!(atoms.len(), 2);
    assert_eq!(atoms[0].as_str(), "mymod");
    assert_eq!(atoms[1].as_str(), "hello");
}

#[test]
fn parse_with_legacy_atom_chunk() {
    // Same as minimal_valid_beam but with a legacy latin-1 Atom chunk.
    let atom_payload = build_atom_latin1(&[b"mymod", b"hello"]);
    let beam = build_beam(&[
        (b"Atom", &atom_payload),
        (b"Code", &[]),
        (b"ExpT", &[]),
        (b"ImpT", &[]),
        (b"StrT", &[]),
    ]);
    let parsed = ParsedBeam::parse(&beam).expect("should parse BEAM with Atom chunk");

    let atoms = parsed.atoms();
    assert_eq!(atoms.len(), 2);
    assert_eq!(atoms[0].as_str(), "mymod");
    assert_eq!(atoms[1].as_str(), "hello");

    // erly decodes the obsolete chunk, but flags which variant it was so a
    // consumer can apply C BEAM's reject-on-obsolete policy. C BEAM rejects
    // an Atom-only file with BEAMFILE_READ_OBSOLETE_ATOM_TABLE ->
    // PLEASE_RECOMPILE (beam_file.c / beam_load.c, OTP 29).
    assert_eq!(
        parsed.atom_encoding(),
        AtomEncoding::Latin1Obsolete,
        "a legacy Atom chunk must be flagged Latin1Obsolete"
    );
}

#[test]
fn parse_legacy_atom_chunk_converts_latin1_names_to_utf8() {
    // The latin-1 conversion witness the ASCII-only legacy fixture
    // above cannot provide: byte 0xE9 is latin-1 for U+00E9 (é), and
    // the decoded atom must carry its UTF-8 spelling.
    let atom_payload = build_atom_latin1(&[b"caf\xe9"]);
    let beam = build_beam(&[
        (b"Atom", &atom_payload),
        (b"Code", &[]),
        (b"ExpT", &[]),
        (b"ImpT", &[]),
        (b"StrT", &[]),
    ]);
    let parsed = ParsedBeam::parse(&beam).expect("should parse BEAM with Atom chunk");
    let atoms = parsed.atoms();
    assert_eq!(atoms.len(), 1);
    assert_eq!(atoms[0].as_str(), "caf\u{e9}");
}

#[test]
fn parse_with_atu8_chunk_is_flagged_utf8() {
    // A modern AtU8-bearing file decodes and reports Utf8 encoding -- the
    // accept case that C BEAM loads without complaint.
    let beam = minimal_valid_beam();
    let parsed = ParsedBeam::parse(&beam).expect("AtU8 BEAM should parse");
    assert_eq!(
        parsed.atom_encoding(),
        AtomEncoding::Utf8,
        "an AtU8 chunk must be flagged Utf8"
    );
}

#[test]
fn example_consumer_rejects_obsolete_atom_chunk_via_signal() {
    // A worked example of consuming the encoding signal, not a witness
    // about any specific loader: erly stays mechanism-not-policy and
    // always returns Ok for a structurally-valid file; a consumer
    // inspects atom_encoding() and applies the reject decision itself.
    // (The DREAM loader in dreamvm-core-code applies exactly this
    // policy, with its own typed error.)
    fn load_like_c_beam(bytes: &[u8]) -> Result<ParsedBeam<'_>, &'static str> {
        let parsed = ParsedBeam::parse(bytes).map_err(|_| "corrupt")?;
        if parsed.atom_encoding() == AtomEncoding::Latin1Obsolete {
            // Mirrors C BEAM's PLEASE_RECOMPILE rejection.
            return Err("please re-compile this module with a modern OTP compiler");
        }
        Ok(parsed)
    }

    let atom_payload = build_atom_latin1(&[b"mymod"]);
    let obsolete = build_beam(&[
        (b"Atom", &atom_payload),
        (b"Code", &[]),
        (b"ExpT", &[]),
        (b"ImpT", &[]),
        (b"StrT", &[]),
    ]);
    assert!(
        ParsedBeam::parse(&obsolete).is_ok(),
        "erly itself accepts the obsolete chunk -- it reports, it does not reject"
    );
    assert!(
        load_like_c_beam(&obsolete).is_err(),
        "a C-BEAM-faithful consumer rejects the obsolete-Atom-only file"
    );
    let modern = minimal_valid_beam();
    assert!(
        load_like_c_beam(&modern).is_ok(),
        "the same consumer accepts a modern AtU8 file"
    );
}

#[test]
fn parse_trailing_bytes_silently_ignored() {
    // Extra bytes after the declared form end should not cause an
    // error, and the parsed value must still expose the declared
    // form's chunks and atoms (trailing bytes are custody-free, not
    // parsed). Re-encoding writes only the indexed chunks, so the
    // re-encoded image drops the trailing bytes and byte-matches the
    // original complete form.
    let mut beam = minimal_valid_beam();
    beam.extend_from_slice(&[0xFF; 16]);
    let parsed = ParsedBeam::parse(&beam).expect("trailing bytes should be ignored");
    assert_eq!(parsed.chunks().len(), 5);
    assert_eq!(parsed.atoms()[0].as_str(), "mymod");
    assert_eq!(
        parsed.encode().expect("re-encode the indexed chunks"),
        minimal_valid_beam(),
        "re-encoded image must be the complete form without the trailing bytes"
    );
}

// ---------------------------------------------------------------------------
// Index-table chunk decoders: ExpT / ImpT / LocT
// ---------------------------------------------------------------------------

// Build a minimal ExpT/ImpT/LocT chunk payload.
// Format: <<Count:32, [<<I1:32, I2:32, I3:32>>]...>>
fn build_index_chunk(entries: &[(u32, u32, u32)]) -> Vec<u8> {
    let mut out = Vec::new();
    out.extend_from_slice(&(entries.len() as u32).to_be_bytes());
    for (i1, i2, i3) in entries {
        out.extend_from_slice(&i1.to_be_bytes());
        out.extend_from_slice(&i2.to_be_bytes());
        out.extend_from_slice(&i3.to_be_bytes());
    }
    out
}

#[test]
fn parse_exports_decodes_real_table() {
    // Atoms: [1]="mymod", [2]="add", [3]="run"
    let atu8 = build_atu8(&["mymod", "add", "run"]);
    // ExpT entry: (name_idx=2, arity=3, label=7) and (name_idx=3, arity=0, label=2)
    let expt = build_index_chunk(&[(2, 3, 7), (3, 0, 2)]);
    let beam = build_beam(&[
        (b"AtU8", &atu8),
        (b"Code", &[]),
        (b"ExpT", &expt),
        (b"ImpT", &[]),
        (b"StrT", &[]),
    ]);
    let parsed = ParsedBeam::parse(&beam).expect("should parse");
    let exports = parsed.exports().expect("should decode ExpT");
    assert_eq!(exports.len(), 2);
    assert_eq!(exports[0].name.as_str(), "add");
    assert_eq!(exports[0].arity, 3);
    assert_eq!(exports[0].label, 7);
    assert_eq!(exports[1].name.as_str(), "run");
    assert_eq!(exports[1].arity, 0);
    assert_eq!(exports[1].label, 2);
}

#[test]
fn parse_imports_decodes_real_table() {
    // Atoms: [1]="mymod", [2]="erlang", [3]="+"
    let atu8 = build_atu8(&["mymod", "erlang", "+"]);
    // ImpT: (module_idx=2, name_idx=3, arity=2)
    let impt = build_index_chunk(&[(2, 3, 2)]);
    let beam = build_beam(&[
        (b"AtU8", &atu8),
        (b"Code", &[]),
        (b"ExpT", &[]),
        (b"ImpT", &impt),
        (b"StrT", &[]),
    ]);
    let parsed = ParsedBeam::parse(&beam).expect("should parse");
    let imports = parsed.imports().expect("should decode ImpT");
    assert_eq!(imports.len(), 1);
    assert_eq!(imports[0].module.as_str(), "erlang");
    assert_eq!(imports[0].name.as_str(), "+");
    assert_eq!(imports[0].arity, 2);
}

#[test]
fn parse_locals_decodes_or_empty() {
    // LocT absent: returns empty Vec.
    let beam_bytes = minimal_valid_beam();
    let parsed = ParsedBeam::parse(&beam_bytes).expect("should parse");
    let locals = parsed
        .locals()
        .expect("should return empty for absent LocT");
    assert!(locals.is_empty(), "expected empty locals for absent LocT");

    // LocT present with one entry.
    let atu8 = build_atu8(&["mymod", "internal"]);
    let loct = build_index_chunk(&[(2, 1, 5)]);
    let beam = build_beam(&[
        (b"AtU8", &atu8),
        (b"Code", &[]),
        (b"ExpT", &[]),
        (b"ImpT", &[]),
        (b"StrT", &[]),
        (b"LocT", &loct),
    ]);
    let parsed = ParsedBeam::parse(&beam).expect("should parse");
    let locals = parsed.locals().expect("should decode LocT");
    assert_eq!(locals.len(), 1);
    assert_eq!(locals[0].name.as_str(), "internal");
    assert_eq!(locals[0].arity, 1);
    assert_eq!(locals[0].label, 5);
}

#[test]
fn parse_exports_atom_index_out_of_range() {
    // Atom table has 2 atoms; ExpT references index 99 (out of range).
    let atu8 = build_atu8(&["mymod", "foo"]);
    let expt = build_index_chunk(&[(99, 0, 1)]);
    let beam = build_beam(&[
        (b"AtU8", &atu8),
        (b"Code", &[]),
        (b"ExpT", &expt),
        (b"ImpT", &[]),
        (b"StrT", &[]),
    ]);
    let parsed = ParsedBeam::parse(&beam).expect("should parse");
    assert!(
        matches!(parsed.exports().unwrap_err(), BeamError::AtomTableMalformed),
        "expected AtomTableMalformed for out-of-range atom index"
    );
}

#[test]
fn parse_exports_atom_index_zero() {
    // OTP reserves atom index 0; our decoder rejects it.
    let atu8 = build_atu8(&["mymod", "foo"]);
    let expt = build_index_chunk(&[(0, 0, 1)]);
    let beam = build_beam(&[
        (b"AtU8", &atu8),
        (b"Code", &[]),
        (b"ExpT", &expt),
        (b"ImpT", &[]),
        (b"StrT", &[]),
    ]);
    let parsed = ParsedBeam::parse(&beam).expect("should parse");
    assert!(
        matches!(parsed.exports().unwrap_err(), BeamError::AtomTableMalformed),
        "expected AtomTableMalformed for atom index 0"
    );
}

#[test]
fn parse_exports_truncated() {
    // Count says 2 entries (24 bytes) but only 12 bytes follow.
    let atu8 = build_atu8(&["mymod", "foo"]);
    let mut expt = Vec::new();
    expt.extend_from_slice(&2u32.to_be_bytes()); // count = 2
    // Only one complete entry follows (12 bytes).
    expt.extend_from_slice(&1u32.to_be_bytes());
    expt.extend_from_slice(&0u32.to_be_bytes());
    expt.extend_from_slice(&1u32.to_be_bytes());
    let beam = build_beam(&[
        (b"AtU8", &atu8),
        (b"Code", &[]),
        (b"ExpT", &expt),
        (b"ImpT", &[]),
        (b"StrT", &[]),
    ]);
    let parsed = ParsedBeam::parse(&beam).expect("should parse");
    assert!(
        matches!(
            parsed.exports().unwrap_err(),
            BeamError::IndexTableMalformed
        ),
        "expected IndexTableMalformed for truncated ExpT"
    );
}

// ---------------------------------------------------------------------------
// ETF-blob chunk decoders: Attr / CInf / Docs
// ---------------------------------------------------------------------------

// Build a minimal ETF blob payload for use in a chunk.
// Encodes the given term with the 131 version-byte prefix.
fn build_etf_blob(term: &erly_etf::Term) -> Vec<u8> {
    erly_etf::encode_with_prefix(term)
}

#[test]
fn parse_attributes_decodes_etf() {
    // Attr chunk contains an ETF-encoded list of {Key, Value} tuples,
    // here [{vsn, [<<MD5:16-binary>>]}]: the vsn value is itself a
    // one-element list holding a 16-byte binary. An arbitrary shape
    // exercising the ETF decode path. (OTP's compiler-inserted default
    // vsn carries the module MD5 as a 128-bit integer in that list,
    // {vsn, [Number]}, per `set_vsn_attribute/2` in beam_asm.erl; an
    // explicitly supplied vsn attribute is preserved as-is.)
    use erly_etf::Term;
    use erly_symbols::Atom;

    let vsn_atom = Term::Atom(Atom::from_utf8(b"vsn").unwrap());
    let md5 = Term::List {
        elements: vec![Term::Binary(vec![0xAB; 16])],
        tail: Box::new(Term::Nil),
    };
    let kv = Term::Tuple(vec![vsn_atom, md5]);
    let attr_term = Term::List {
        elements: vec![kv],
        tail: Box::new(Term::Nil),
    };
    let attr_blob = build_etf_blob(&attr_term);

    let atu8 = build_atu8(&["mymod"]);
    let beam = build_beam(&[
        (b"AtU8", &atu8),
        (b"Code", &[]),
        (b"ExpT", &[]),
        (b"ImpT", &[]),
        (b"StrT", &[]),
        (b"Attr", &attr_blob),
    ]);
    let parsed = ParsedBeam::parse(&beam).expect("should parse");
    let result = parsed.attributes().expect("Attr chunk should be present");
    let decoded = result.expect("ETF decode should succeed");
    assert_eq!(decoded, attr_term, "decoded Attr term should round-trip");
}

#[test]
fn parse_attributes_absent() {
    // No Attr chunk: attributes() returns None.
    let beam_bytes = minimal_valid_beam();
    let parsed = ParsedBeam::parse(&beam_bytes).expect("should parse");
    assert!(
        parsed.attributes().is_none(),
        "expected None for absent Attr chunk"
    );
}

#[test]
fn parse_compile_info_decodes_etf() {
    use erly_etf::Term;
    use erly_symbols::Atom;

    let opts = Term::List {
        elements: vec![Term::Atom(Atom::from_utf8(b"debug_info").unwrap())],
        tail: Box::new(Term::Nil),
    };
    let cinf_term = Term::List {
        elements: vec![opts],
        tail: Box::new(Term::Nil),
    };
    let cinf_blob = build_etf_blob(&cinf_term);

    let atu8 = build_atu8(&["mymod"]);
    let beam = build_beam(&[
        (b"AtU8", &atu8),
        (b"Code", &[]),
        (b"ExpT", &[]),
        (b"ImpT", &[]),
        (b"StrT", &[]),
        (b"CInf", &cinf_blob),
    ]);
    let parsed = ParsedBeam::parse(&beam).expect("should parse");
    let result = parsed.compile_info().expect("CInf chunk should be present");
    let decoded = result.expect("ETF decode should succeed");
    assert_eq!(decoded, cinf_term, "decoded CInf term should round-trip");
}

#[test]
fn parse_documentation_decodes_etf() {
    // Docs chunk holds an ETF-encoded EEP 48 docs_v1 record. The decoder
    // checks only the ETF encoding, not the EEP 48 schema; build a small
    // docs_v1 envelope (annotation `{Line, Column}`) and assert it
    // round-trips.
    use erly_etf::Term;
    use erly_symbols::Atom;

    let docs_v1 = Term::Atom(Atom::from_utf8(b"docs_v1").unwrap());
    let anno = Term::Tuple(vec![Term::Integer(1), Term::Integer(1)]);
    let beam_lang = Term::Atom(Atom::from_utf8(b"erlang").unwrap());
    let format = Term::Binary(b"text/markdown".to_vec());
    let module_doc = Term::Atom(Atom::from_utf8(b"none").unwrap());
    let metadata = Term::Map(vec![]);
    let docs = Term::Nil;
    let docs_term = Term::Tuple(vec![
        docs_v1, anno, beam_lang, format, module_doc, metadata, docs,
    ]);
    let docs_blob = build_etf_blob(&docs_term);

    let atu8 = build_atu8(&["mymod"]);
    let beam = build_beam(&[
        (b"AtU8", &atu8),
        (b"Code", &[]),
        (b"ExpT", &[]),
        (b"ImpT", &[]),
        (b"StrT", &[]),
        (b"Docs", &docs_blob),
    ]);
    let parsed = ParsedBeam::parse(&beam).expect("should parse");
    let result = parsed
        .documentation()
        .expect("Docs chunk should be present");
    let decoded = result.expect("ETF decode should succeed");
    assert_eq!(decoded, docs_term, "decoded Docs term should round-trip");
}

#[test]
fn parse_documentation_absent() {
    // No Docs chunk: documentation() returns None.
    let beam_bytes = minimal_valid_beam();
    let parsed = ParsedBeam::parse(&beam_bytes).expect("should parse");
    assert!(
        parsed.documentation().is_none(),
        "expected None for absent Docs chunk"
    );
}

#[test]
fn parse_attributes_etf_decode_failure() {
    // Attr chunk payload: version byte 131 present, but tag 0xFF is unknown.
    // Verifies that EtfDecode carries chunk id b"Attr".
    let bad_etf: &[u8] = &[131, 0xFF, 0xFF];
    let atu8 = build_atu8(&["mymod"]);
    let beam = build_beam(&[
        (b"AtU8", &atu8),
        (b"Code", &[]),
        (b"ExpT", &[]),
        (b"ImpT", &[]),
        (b"StrT", &[]),
        (b"Attr", bad_etf),
    ]);
    let parsed = ParsedBeam::parse(&beam).expect("should parse");
    let result = parsed.attributes().expect("Attr chunk should be present");
    assert!(
        matches!(
            result,
            Err(BeamError::EtfDecode {
                chunk,
                source: DecodeError::UnknownTag(0xFF)
            }) if &chunk == b"Attr"
        ),
        "expected EtfDecode with chunk=Attr for malformed ETF, got {result:?}"
    );
}

#[test]
fn parse_compile_info_etf_decode_failure() {
    // CInf chunk payload: version byte 131 present, but tag 0xFF is unknown.
    // Verifies that EtfDecode carries chunk id b"CInf".
    let bad_etf: &[u8] = &[131, 0xFF, 0xFF];
    let atu8 = build_atu8(&["mymod"]);
    let beam = build_beam(&[
        (b"AtU8", &atu8),
        (b"Code", &[]),
        (b"ExpT", &[]),
        (b"ImpT", &[]),
        (b"StrT", &[]),
        (b"CInf", bad_etf),
    ]);
    let parsed = ParsedBeam::parse(&beam).expect("should parse");
    let result = parsed.compile_info().expect("CInf chunk should be present");
    assert!(
        matches!(
            result,
            Err(BeamError::EtfDecode {
                chunk,
                source: DecodeError::UnknownTag(0xFF)
            }) if &chunk == b"CInf"
        ),
        "expected EtfDecode with chunk=CInf for malformed ETF, got {result:?}"
    );
}

#[test]
fn parse_documentation_etf_decode_failure() {
    // Docs chunk payload: version byte 131 present, but tag 0xFF is unknown.
    // Verifies that EtfDecode carries chunk id b"Docs".
    let bad_etf: &[u8] = &[131, 0xFF, 0xFF];
    let atu8 = build_atu8(&["mymod"]);
    let beam = build_beam(&[
        (b"AtU8", &atu8),
        (b"Code", &[]),
        (b"ExpT", &[]),
        (b"ImpT", &[]),
        (b"StrT", &[]),
        (b"Docs", bad_etf),
    ]);
    let parsed = ParsedBeam::parse(&beam).expect("should parse");
    let result = parsed
        .documentation()
        .expect("Docs chunk should be present");
    assert!(
        matches!(
            result,
            Err(BeamError::EtfDecode {
                chunk,
                source: DecodeError::UnknownTag(0xFF)
            }) if &chunk == b"Docs"
        ),
        "expected EtfDecode with chunk=Docs for malformed ETF, got {result:?}"
    );
}

// ---------------------------------------------------------------------------
// Dbgi chunk decoder
// ---------------------------------------------------------------------------
//
// Helper: build an ETF blob for a term.
fn build_dbgi_etf(term: &erly_etf::Term) -> Vec<u8> {
    erly_etf::encode_with_prefix(term)
}

// Helper: construct an atom Term.
fn atom_term(name: &[u8]) -> erly_etf::Term {
    erly_etf::Term::Atom(erly_symbols::Atom::from_utf8(name).unwrap())
}

// Helper: construct a BEAM with a Dbgi chunk containing the given bytes.
fn beam_with_dbgi(dbgi_payload: &[u8]) -> Vec<u8> {
    let atu8 = build_atu8(&["mymod"]);
    build_beam(&[
        (b"AtU8", &atu8),
        (b"Code", &[]),
        (b"ExpT", &[]),
        (b"ImpT", &[]),
        (b"StrT", &[]),
        (b"Dbgi", dbgi_payload),
    ])
}

#[test]
fn parse_dbgi_empty() {
    // A Dbgi chunk with an empty payload. The OTP compiler never writes
    // one (it emits a debug_info_v1 envelope even without debug_info),
    // but the decoder admits it as DebugInfo::Empty.
    let beam = beam_with_dbgi(&[]);
    let parsed = ParsedBeam::parse(&beam).expect("should parse");
    let result = parsed.dbgi().expect("Dbgi chunk should be present");
    assert!(
        matches!(result, Ok(DebugInfo::Empty)),
        "expected DebugInfo::Empty, got {result:?}"
    );
}

#[test]
fn parse_dbgi_encrypted() {
    // Encrypted form: <0, 8, "des3_cbc", fake_ciphertext>.
    let mode_name = b"des3_cbc"; // 8 bytes
    let ciphertext = b"\xDE\xAD\xBE\xEF";
    let mut payload = Vec::new();
    payload.push(0u8); // zero marker
    payload.push(mode_name.len() as u8); // mode-name length
    payload.extend_from_slice(mode_name);
    payload.extend_from_slice(ciphertext);

    let beam = beam_with_dbgi(&payload);
    let parsed = ParsedBeam::parse(&beam).expect("should parse");
    let result = parsed.dbgi().expect("Dbgi chunk should be present");

    match result {
        Ok(DebugInfo::Encrypted { mode, payload: p }) => {
            assert_eq!(mode, "des3_cbc");
            assert_eq!(p, ciphertext.to_vec());
        }
        other => panic!("expected DebugInfo::Encrypted, got {other:?}"),
    }
}

#[test]
fn parse_dbgi_encrypted_truncated_mode() {
    // <0, 99, "abc"> -- mode_len claims 99 bytes but only 3 follow.
    let mut payload = Vec::new();
    payload.push(0u8);
    payload.push(99u8); // mode_len = 99
    payload.extend_from_slice(b"abc"); // only 3 bytes of mode name

    let beam = beam_with_dbgi(&payload);
    let parsed = ParsedBeam::parse(&beam).expect("should parse");
    let result = parsed.dbgi().expect("Dbgi chunk should be present");
    let Err(BeamError::UnexpectedTermShape { chunk, detail }) = result else {
        panic!("expected UnexpectedTermShape for truncated mode, got {result:?}");
    };
    assert_eq!(&chunk, b"Dbgi");
    assert!(
        detail.contains("mode-name length 99 exceeds"),
        "got: {detail}"
    );
}

#[test]
fn parse_dbgi_encrypted_rejects_non_utf8_mode_name() {
    let payload = [0u8, 2u8, 0xFF, 0xFE, 0xAA];

    let beam = beam_with_dbgi(&payload);
    let parsed = ParsedBeam::parse(&beam).expect("should parse");
    let result = parsed.dbgi().expect("Dbgi chunk should be present");
    assert!(
        matches!(
            result,
            Err(BeamError::UnexpectedTermShape { chunk, ref detail })
                if &chunk == b"Dbgi" && detail.contains("mode name is not valid UTF-8")
        ),
        "expected UnexpectedTermShape for non-UTF-8 encrypted mode, got {result:?}"
    );
}

#[test]
fn parse_dbgi_erlang_backend() {
    // ETF blob: {debug_info_v1, erl_abstract_code, {[Forms], [CompileOpts]}}
    use erly_etf::Term;

    let forms = Term::List {
        elements: vec![atom_term(b"form1")],
        tail: Box::new(Term::Nil),
    };
    let compile_opts = Term::Nil;
    let inner = Term::Tuple(vec![forms.clone(), compile_opts.clone()]);
    let dbgi_term = Term::Tuple(vec![
        atom_term(b"debug_info_v1"),
        atom_term(b"erl_abstract_code"),
        inner,
    ]);

    let blob = build_dbgi_etf(&dbgi_term);
    let beam = beam_with_dbgi(&blob);
    let parsed = ParsedBeam::parse(&beam).expect("should parse");
    let result = parsed.dbgi().expect("Dbgi chunk should be present");

    match result {
        Ok(DebugInfo::Erlang {
            abstract_code,
            compile_opts: co,
        }) => {
            assert_eq!(abstract_code, forms, "abstract_code should round-trip");
            assert_eq!(co, compile_opts, "compile_opts should round-trip");
        }
        other => panic!("expected DebugInfo::Erlang, got {other:?}"),
    }
}

#[test]
fn parse_dbgi_elixir_backend() {
    // ETF blob: {debug_info_v1, elixir_erl, {elixir_v1, MapTerm, SpecsTerm}}
    use erly_etf::Term;

    let metadata = Term::Nil;
    let specs = Term::List {
        elements: vec![atom_term(b"spec1")],
        tail: Box::new(Term::Nil),
    };
    let inner = Term::Tuple(vec![
        atom_term(b"elixir_v1"),
        metadata.clone(),
        specs.clone(),
    ]);
    let dbgi_term = Term::Tuple(vec![
        atom_term(b"debug_info_v1"),
        atom_term(b"elixir_erl"),
        inner,
    ]);

    let blob = build_dbgi_etf(&dbgi_term);
    let beam = beam_with_dbgi(&blob);
    let parsed = ParsedBeam::parse(&beam).expect("should parse");
    let result = parsed.dbgi().expect("Dbgi chunk should be present");

    match result {
        Ok(DebugInfo::Elixir {
            version,
            metadata: m,
            specs: s,
        }) => {
            assert_eq!(version.as_str(), "elixir_v1");
            assert_eq!(m, metadata, "metadata should round-trip");
            assert_eq!(s, specs, "specs should round-trip");
        }
        other => panic!("expected DebugInfo::Elixir, got {other:?}"),
    }
}

#[test]
fn parse_dbgi_other_backend() {
    // ETF blob: {debug_info_v1, custom_backend, SomeTerm}
    use erly_etf::Term;

    let data = atom_term(b"some_data");
    let dbgi_term = Term::Tuple(vec![
        atom_term(b"debug_info_v1"),
        atom_term(b"custom_backend"),
        data.clone(),
    ]);

    let blob = build_dbgi_etf(&dbgi_term);
    let beam = beam_with_dbgi(&blob);
    let parsed = ParsedBeam::parse(&beam).expect("should parse");
    let result = parsed.dbgi().expect("Dbgi chunk should be present");

    match result {
        Ok(DebugInfo::Other { backend, data: d }) => {
            assert_eq!(backend.as_str(), "custom_backend");
            assert_eq!(d, data, "data term should round-trip");
        }
        other => panic!("expected DebugInfo::Other, got {other:?}"),
    }
}

#[test]
fn parse_dbgi_not_a_tuple() {
    // ETF blob is just an atom, not a tuple.
    let blob = build_dbgi_etf(&atom_term(b"not_a_tuple"));
    let beam = beam_with_dbgi(&blob);
    let parsed = ParsedBeam::parse(&beam).expect("should parse");
    let result = parsed.dbgi().expect("Dbgi chunk should be present");
    let Err(BeamError::UnexpectedTermShape { chunk, detail }) = result else {
        panic!("expected UnexpectedTermShape for non-tuple, got {result:?}");
    };
    assert_eq!(&chunk, b"Dbgi");
    assert_eq!(
        detail,
        "expected 3-tuple {debug_info_v1, Backend, Data}, got atom `not_a_tuple`"
    );
}

#[test]
fn parse_dbgi_wrong_tuple_arity() {
    // {debug_info_v1, erl_abstract_code} -- 2-tuple, not 3.
    use erly_etf::Term;

    let dbgi_term = Term::Tuple(vec![
        atom_term(b"debug_info_v1"),
        atom_term(b"erl_abstract_code"),
    ]);
    let blob = build_dbgi_etf(&dbgi_term);
    let beam = beam_with_dbgi(&blob);
    let parsed = ParsedBeam::parse(&beam).expect("should parse");
    let result = parsed.dbgi().expect("Dbgi chunk should be present");
    let Err(BeamError::UnexpectedTermShape { chunk, detail }) = result else {
        panic!("expected UnexpectedTermShape for 2-tuple, got {result:?}");
    };
    assert_eq!(&chunk, b"Dbgi");
    assert_eq!(
        detail,
        "expected 3-tuple {debug_info_v1, Backend, Data}, got tuple/2"
    );
}

#[test]
fn parse_dbgi_wrong_head_atom() {
    // {not_debug_info_v1, erl_abstract_code, foo}
    use erly_etf::Term;

    let dbgi_term = Term::Tuple(vec![
        atom_term(b"not_debug_info_v1"),
        atom_term(b"erl_abstract_code"),
        atom_term(b"foo"),
    ]);
    let blob = build_dbgi_etf(&dbgi_term);
    let beam = beam_with_dbgi(&blob);
    let parsed = ParsedBeam::parse(&beam).expect("should parse");
    let result = parsed.dbgi().expect("Dbgi chunk should be present");
    let Err(BeamError::UnexpectedTermShape { chunk, detail }) = result else {
        panic!("expected UnexpectedTermShape for wrong head atom, got {result:?}");
    };
    assert_eq!(&chunk, b"Dbgi");
    assert_eq!(
        detail,
        "expected atom debug_info_v1 at position 0, got atom `not_debug_info_v1`"
    );
}

#[test]
fn parse_dbgi_non_atom_backend() {
    // {debug_info_v1, 42, foo}
    use erly_etf::Term;

    let dbgi_term = Term::Tuple(vec![
        atom_term(b"debug_info_v1"),
        Term::Integer(42),
        atom_term(b"foo"),
    ]);
    let blob = build_dbgi_etf(&dbgi_term);
    let beam = beam_with_dbgi(&blob);
    let parsed = ParsedBeam::parse(&beam).expect("should parse");
    let result = parsed.dbgi().expect("Dbgi chunk should be present");
    let Err(BeamError::UnexpectedTermShape { chunk, detail }) = result else {
        panic!("expected UnexpectedTermShape for non-atom backend, got {result:?}");
    };
    assert_eq!(&chunk, b"Dbgi");
    assert_eq!(
        detail,
        "expected atom backend at position 1, got integer 42"
    );
}

#[test]
fn parse_dbgi_erlang_wrong_data_shape() {
    // {debug_info_v1, erl_abstract_code, not_a_tuple}
    use erly_etf::Term;

    let dbgi_term = Term::Tuple(vec![
        atom_term(b"debug_info_v1"),
        atom_term(b"erl_abstract_code"),
        atom_term(b"not_a_tuple"),
    ]);
    let blob = build_dbgi_etf(&dbgi_term);
    let beam = beam_with_dbgi(&blob);
    let parsed = ParsedBeam::parse(&beam).expect("should parse");
    let result = parsed.dbgi().expect("Dbgi chunk should be present");
    let Err(BeamError::UnexpectedTermShape { chunk, detail }) = result else {
        panic!(
            "expected UnexpectedTermShape for wrong erl_abstract_code data shape, got {result:?}"
        );
    };
    assert_eq!(&chunk, b"Dbgi");
    assert_eq!(
        detail,
        "expected erl_abstract_code 2-tuple {AbstractCode, CompileOpts}, got atom `not_a_tuple`"
    );
}

#[test]
fn parse_dbgi_absent() {
    // No Dbgi chunk: dbgi() returns None.
    let beam_bytes = minimal_valid_beam();
    let parsed = ParsedBeam::parse(&beam_bytes).expect("should parse");
    assert!(
        parsed.dbgi().is_none(),
        "expected None for absent Dbgi chunk"
    );
}

#[test]
fn parse_dbgi_etf_decode_failure() {
    // Non-empty payload, doesn't start with 0, but ETF decoder rejects it.
    // <131, 0xFF, 0xFF> -- version byte 131 is present but tag 0xFF is unknown.
    let bad_etf: &[u8] = &[131, 0xFF, 0xFF];
    let beam = beam_with_dbgi(bad_etf);
    let parsed = ParsedBeam::parse(&beam).expect("should parse");
    let result = parsed.dbgi().expect("Dbgi chunk should be present");
    assert!(
        matches!(
            result,
            Err(BeamError::EtfDecode {
                chunk,
                source: DecodeError::UnknownTag(0xFF)
            }) if &chunk == b"Dbgi"
        ),
        "expected EtfDecode for bad ETF payload, got {result:?}"
    );
}

// ---------------------------------------------------------------------------
// Line chunk decoder tests
// ---------------------------------------------------------------------------
//
// Wire format:
//   <<Ver:32, Bits:32, NumLineInstrs:32, NumLines:32, NumFnames:32,
//     Lines/binary, Fnames/binary>>
//
// `Lines` is a stream of BEAM tagged values (tag_i for line numbers, tag_a
// for file index changes). `Fnames` is NumFnames entries, each
// <<Len:16, Name:Len/binary>>.

/// Encode a BEAM tagged value covering all three positive-N forms used
/// in line streams: 1-byte for `N < 16`, 2-byte for `N < 0x800`, and the
/// N-byte form (Num in [2, 8]) for larger values. A `u32` needs at most
/// 4 magnitude bytes plus one leading zero byte when its top bit is set
/// (keeping the value positive), so at most 5 bytes: the huge form
/// (Num > 8) is never needed.
fn encode_tag_byte(tag: u8, value: u32) -> Vec<u8> {
    if value < 16 {
        vec![(value as u8) << 4 | tag]
    } else if value < 0x800 {
        // 2-byte form: first = ((N >> 3) & 0xE0) | tag | 0x08, second = N & 0xFF
        let first = (((value >> 3) as u8) & 0xE0) | tag | 0x08;
        let second = (value & 0xFF) as u8;
        vec![first, second]
    } else {
        // N-byte form: minimum-size big-endian unsigned encoding, with a
        // leading zero prepended if the MSB of the natural encoding is 1
        // (per OTP's `to_bytes/1` -- ensures the value stays positive).
        let raw = value.to_be_bytes();
        let first_nonzero = raw.iter().position(|&b| b != 0).unwrap_or(raw.len() - 1);
        let mut bytes: Vec<u8> = raw[first_nonzero..].to_vec();
        if bytes[0] & 0x80 != 0 {
            bytes.insert(0, 0);
        }
        let num = bytes.len();
        assert!(
            (2..=8).contains(&num),
            "encode_tag_byte: N-byte form only supports 2..=8 bytes (got {num})"
        );
        let first = (((num as u8) - 2) << 5) | tag | 0x18;
        let mut out = vec![first];
        out.extend_from_slice(&bytes);
        out
    }
}

/// Build a Line chunk payload from structured inputs, mirroring OTP's
/// `encode_line_items(Lines, 0)` exactly.
///
/// `line_items` is a slice of `(wire_file, line_number)` pairs. `wire_file`
/// is the 0-based index over `[source | fnames]`: 0 is the module's own
/// source, 1.. index into `fnames`. A `tag_a` is emitted only when the file
/// index changes from the previous (the running index starts at 0, the
/// source), so a leading `(0, _)` item emits a bare `tag_i` -- the shape
/// every single-file module actually has on the wire.
///
/// `fnames` is the list of *extra* source file name strings (the module's
/// own source is wire index 0 and is not in this list).
fn build_line_chunk(
    ver: u32,
    bits: u32,
    num_instr: u32,
    line_items: &[(u32, u32)],
    fnames: &[&str],
) -> Vec<u8> {
    let num_lines = line_items.len() as u32;
    let num_fnames = fnames.len() as u32;

    // Encode the line-item stream. OTP's PrevFnameIndex starts at 0 (the
    // source); tag_a is emitted only on a file-index change.
    let mut stream: Vec<u8> = Vec::new();
    let mut prev_file: u32 = 0;
    for &(wire_file, line) in line_items {
        if wire_file != prev_file {
            stream.extend(encode_tag_byte(2 /* tag_a */, wire_file));
        }
        stream.extend(encode_tag_byte(1 /* tag_i */, line));
        prev_file = wire_file;
    }

    // Encode fnames.
    let mut fname_bytes: Vec<u8> = Vec::new();
    for name in fnames {
        let b = name.as_bytes();
        fname_bytes.extend_from_slice(&(b.len() as u16).to_be_bytes());
        fname_bytes.extend_from_slice(b);
    }

    // Assemble header + stream + fnames.
    let mut out: Vec<u8> = Vec::new();
    out.extend_from_slice(&ver.to_be_bytes());
    out.extend_from_slice(&bits.to_be_bytes());
    out.extend_from_slice(&num_instr.to_be_bytes());
    out.extend_from_slice(&num_lines.to_be_bytes());
    out.extend_from_slice(&num_fnames.to_be_bytes());
    out.extend_from_slice(&stream);
    out.extend_from_slice(&fname_bytes);
    out
}

/// Build a minimal valid BEAM with a Line chunk payload injected.
fn beam_with_line(line_payload: &[u8]) -> Vec<u8> {
    let atu8 = build_atu8(&["mymod"]);
    build_beam(&[
        (b"AtU8", &atu8),
        (b"Code", &[]),
        (b"ExpT", &[]),
        (b"ImpT", &[]),
        (b"StrT", &[]),
        (b"Line", line_payload),
    ])
}

#[test]
fn parse_line_absent() {
    // A valid BEAM with no Line chunk: lines() returns None.
    let beam_bytes = minimal_valid_beam();
    let parsed = ParsedBeam::parse(&beam_bytes).expect("should parse");
    assert!(
        parsed.lines().is_none(),
        "expected None for absent Line chunk"
    );
}

#[test]
fn parse_line_minimal() {
    // One entry in the module's own source (wire index 0). The running
    // file index starts at 0, so this emits a bare tag_i(1) with no
    // preceding tag_a -- the exact shape an ordinary single-file module
    // produces. No extra fnames (the source is not in `files`).
    let payload = build_line_chunk(0, 3, 5, &[(0, 1)], &[]);
    let beam = beam_with_line(&payload);
    let parsed = ParsedBeam::parse(&beam).expect("should parse");
    let table = parsed
        .lines()
        .expect("Line chunk should be present")
        .expect("Line chunk should decode");

    assert_eq!(table.version, 0);
    assert_eq!(table.flags, 3);
    assert_eq!(table.num_instr, 5);
    assert_eq!(table.entries.len(), 1);
    assert_eq!(table.files.len(), 0);
    assert_eq!(table.entries[0].file, LineFile::Source);
    assert_eq!(table.entries[0].line, 1);
}

#[test]
fn parse_line_file_index_change() {
    // Two entries: source line 1, then a line in an included file. The
    // second entry changes the file index from 0 to 1, so the stream is:
    // tag_i(1) [source], tag_a(1), tag_i(2) [files[0]].
    let payload = build_line_chunk(0, 0, 10, &[(0, 1), (1, 2)], &["b.hrl"]);
    let beam = beam_with_line(&payload);
    let parsed = ParsedBeam::parse(&beam).expect("should parse");
    let table = parsed
        .lines()
        .expect("Line chunk should be present")
        .expect("Line chunk should decode");

    assert_eq!(table.entries.len(), 2);
    assert_eq!(table.files, ["b.hrl"]);
    assert_eq!(table.entries[0].file, LineFile::Source);
    assert_eq!(table.entries[0].line, 1);
    assert_eq!(table.entries[1].file, LineFile::Named(0));
    assert_eq!(table.entries[1].line, 2);
}

#[test]
fn parse_line_2byte_form() {
    // Line number 42 forces the 2-byte form (16 <= 42 < 0x800).
    let payload = build_line_chunk(0, 0, 10, &[(0, 42)], &[]);
    let beam = beam_with_line(&payload);
    let parsed = ParsedBeam::parse(&beam).expect("should parse");
    let table = parsed
        .lines()
        .expect("Line chunk should be present")
        .expect("Line chunk should decode");

    assert_eq!(table.entries.len(), 1);
    assert_eq!(table.entries[0].line, 42);
}

#[test]
fn parse_line_2byte_high() {
    // Line number 2047 = 0x7FF is the highest value in the 2-byte form
    // (16 <= 2047 < 0x800). Verify the decoder handles the boundary.
    let payload = build_line_chunk(0, 0, 10, &[(0, 2047)], &[]);
    let beam = beam_with_line(&payload);
    let parsed = ParsedBeam::parse(&beam).expect("should parse");
    let table = parsed
        .lines()
        .expect("Line chunk should be present")
        .expect("Line chunk should decode");

    assert_eq!(table.entries.len(), 1);
    assert_eq!(table.entries[0].line, 2047);
}

#[test]
fn parse_line_truncated_header() {
    // Payload shorter than the 20-byte header.
    let short: &[u8] = &[0, 0, 0, 0, 0, 0, 0, 0]; // only 8 bytes
    let beam = beam_with_line(short);
    let parsed = ParsedBeam::parse(&beam).expect("should parse");
    let result = parsed.lines().expect("Line chunk should be present");
    assert!(
        matches!(result, Err(BeamError::UnexpectedTermShape { chunk, .. }) if &chunk == b"Line"),
        "expected UnexpectedTermShape for truncated header, got {result:?}"
    );
}

#[test]
fn parse_line_ignores_unsupported_version_like_otp() {
    let payload = build_line_chunk(1, 0, 0, &[], &[]);
    let beam = beam_with_line(&payload);
    let parsed = ParsedBeam::parse(&beam).expect("should parse");

    assert!(
        parsed.lines().is_none(),
        "OTP accepts an unknown Line version and discards line information"
    );
    assert_eq!(
        parsed.chunk(b"Line").expect("raw Line chunk").data,
        payload,
        "ignoring the decoded table must not hide the raw chunk"
    );
}

#[test]
fn parse_line_ignores_truncated_body_for_unsupported_version() {
    let payload = 7_u32.to_be_bytes();
    let beam = beam_with_line(&payload);
    let parsed = ParsedBeam::parse(&beam).expect("should parse");

    assert!(
        parsed.lines().is_none(),
        "OTP does not inspect the body after an unsupported version word"
    );
}

#[test]
fn parse_line_truncated_stream() {
    // Header claims NumLines=2 but only enough bytes for 1 token follow.
    // Build a header manually: ver=0, bits=0, num_instr=0, num_lines=2, num_fnames=0.
    let mut payload: Vec<u8> = Vec::new();
    payload.extend_from_slice(&0u32.to_be_bytes()); // ver
    payload.extend_from_slice(&0u32.to_be_bytes()); // bits
    payload.extend_from_slice(&0u32.to_be_bytes()); // num_instr
    payload.extend_from_slice(&2u32.to_be_bytes()); // num_lines = 2
    payload.extend_from_slice(&0u32.to_be_bytes()); // num_fnames = 0
    // Only emit one full entry (tag_a(0) + tag_i(1)), then stop.
    payload.extend(encode_tag_byte(2, 0)); // tag_a(0)
    payload.extend(encode_tag_byte(1, 1)); // tag_i(1)
    // No second entry -- stream is truncated.

    let beam = beam_with_line(&payload);
    let parsed = ParsedBeam::parse(&beam).expect("should parse");
    let result = parsed.lines().expect("Line chunk should be present");
    let Err(BeamError::UnexpectedTermShape { chunk, detail }) = result else {
        panic!("expected UnexpectedTermShape for truncated stream, got {result:?}");
    };
    assert_eq!(&chunk, b"Line");
    // Header is 20 bytes; the two one-byte tokens end at offset 22.
    assert!(
        detail.contains("truncated tagged value at offset 22 while reading entry 1"),
        "got: {detail}"
    );
}

#[test]
fn parse_line_huge_form_value_rejected() {
    // A huge-form tagged value (first byte 0xF8 | tag) never appears in a
    // line table. It is rejected with its own diagnostic, distinct from
    // truncation.
    let mut payload: Vec<u8> = Vec::new();
    payload.extend_from_slice(&0u32.to_be_bytes()); // ver
    payload.extend_from_slice(&0u32.to_be_bytes()); // bits
    payload.extend_from_slice(&0u32.to_be_bytes()); // num_instr
    payload.extend_from_slice(&1u32.to_be_bytes()); // num_lines = 1
    payload.extend_from_slice(&0u32.to_be_bytes()); // num_fnames = 0
    payload.push(0xF8 | 1); // huge-form tag_i
    payload.extend_from_slice(&[0u8; 16]); // bytes that would follow

    let beam = beam_with_line(&payload);
    let parsed = ParsedBeam::parse(&beam).expect("should parse");
    let result = parsed.lines().expect("Line chunk should be present");
    let Err(BeamError::UnexpectedTermShape { chunk, detail }) = result else {
        panic!("expected UnexpectedTermShape for a huge-form value, got {result:?}");
    };
    assert_eq!(&chunk, b"Line");
    assert!(
        detail.contains("unsupported huge-form tagged value at offset 20 while reading entry 0"),
        "got: {detail}"
    );
}

#[test]
fn parse_line_dangling_tag_a() {
    // Stream ends with a tag_a token and no following tag_i.
    let mut payload: Vec<u8> = Vec::new();
    payload.extend_from_slice(&0u32.to_be_bytes()); // ver
    payload.extend_from_slice(&0u32.to_be_bytes()); // bits
    payload.extend_from_slice(&0u32.to_be_bytes()); // num_instr
    payload.extend_from_slice(&1u32.to_be_bytes()); // num_lines = 1
    payload.extend_from_slice(&0u32.to_be_bytes()); // num_fnames = 0
    // Emit only tag_a(0), no following tag_i.
    payload.extend(encode_tag_byte(2, 0)); // tag_a(0) -- dangling

    let beam = beam_with_line(&payload);
    let parsed = ParsedBeam::parse(&beam).expect("should parse");
    let result = parsed.lines().expect("Line chunk should be present");
    assert!(
        matches!(result, Err(BeamError::UnexpectedTermShape { chunk, .. }) if &chunk == b"Line"),
        "expected UnexpectedTermShape for dangling tag_a, got {result:?}"
    );
}

#[test]
fn parse_line_consecutive_tag_a_updates_state() {
    // OTP's `parse_line_chunk` updates the file state on each tag_a and
    // advances the item count only on tag_i, so two consecutive markers
    // are well-formed and the last one applies to the following items.
    // Hand-built stream: tag_a(1), tag_a(0), tag_i(5), tag_i(6); both
    // lines land in the module's own source.
    let mut payload: Vec<u8> = Vec::new();
    payload.extend_from_slice(&0u32.to_be_bytes()); // ver
    payload.extend_from_slice(&0u32.to_be_bytes()); // bits
    payload.extend_from_slice(&0u32.to_be_bytes()); // num_instr
    payload.extend_from_slice(&2u32.to_be_bytes()); // num_lines = 2
    payload.extend_from_slice(&1u32.to_be_bytes()); // num_fnames = 1
    payload.extend(encode_tag_byte(2 /* tag_a */, 1));
    payload.extend(encode_tag_byte(2 /* tag_a */, 0));
    payload.extend(encode_tag_byte(1 /* tag_i */, 5));
    payload.extend(encode_tag_byte(1 /* tag_i */, 6));
    let name = b"x.erl";
    payload.extend_from_slice(&(name.len() as u16).to_be_bytes());
    payload.extend_from_slice(name);

    let beam = beam_with_line(&payload);
    let parsed = ParsedBeam::parse(&beam).expect("should parse");
    let table = parsed
        .lines()
        .expect("Line chunk should be present")
        .expect("Line chunk should decode");
    assert_eq!(table.entries.len(), 2);
    assert_eq!(
        table.entries[0],
        LineEntry {
            file: LineFile::Source,
            line: 5
        }
    );
    assert_eq!(
        table.entries[1],
        LineEntry {
            file: LineFile::Source,
            line: 6
        }
    );
}

#[test]
fn parse_line_negative_fname_length_rejected() {
    // OTP reads each fname length as a *signed* 16-bit word and refuses
    // negatives (`beamreader_read_i16` + `name_length >= 0`). A length
    // of 0xFFFF (-1) must be rejected even though enough name bytes
    // follow for an unsigned reader to admit it.
    let mut payload: Vec<u8> = Vec::new();
    payload.extend_from_slice(&0u32.to_be_bytes()); // ver
    payload.extend_from_slice(&0u32.to_be_bytes()); // bits
    payload.extend_from_slice(&0u32.to_be_bytes()); // num_instr
    payload.extend_from_slice(&0u32.to_be_bytes()); // num_lines = 0
    payload.extend_from_slice(&1u32.to_be_bytes()); // num_fnames = 1
    payload.extend_from_slice(&0xFFFFu16.to_be_bytes()); // Len = -1 as i16
    payload.extend_from_slice(b"abcde"); // bytes an unsigned reader would consume

    let beam = beam_with_line(&payload);
    let parsed = ParsedBeam::parse(&beam).expect("should parse");
    let result = parsed.lines().expect("Line chunk should be present");
    let Err(BeamError::UnexpectedTermShape { chunk, detail }) = result else {
        panic!("expected UnexpectedTermShape for a negative fname length");
    };
    assert_eq!(&chunk, b"Line");
    assert!(detail.contains("negative name length"), "got: {detail}");
}

#[test]
fn parse_line_unknown_tag() {
    // Stream contains a tag value that is not tag_u(0), tag_i(1), or tag_a(2).
    // Tag 3 is unknown in the line-item context.
    let mut payload: Vec<u8> = Vec::new();
    payload.extend_from_slice(&0u32.to_be_bytes()); // ver
    payload.extend_from_slice(&0u32.to_be_bytes()); // bits
    payload.extend_from_slice(&0u32.to_be_bytes()); // num_instr
    payload.extend_from_slice(&1u32.to_be_bytes()); // num_lines = 1
    payload.extend_from_slice(&0u32.to_be_bytes()); // num_fnames = 0
    // Emit a 1-byte value with tag=3 (unknown in line stream).
    payload.push((1u8 << 4) | 3u8); // value=1, tag=3

    let beam = beam_with_line(&payload);
    let parsed = ParsedBeam::parse(&beam).expect("should parse");
    let result = parsed.lines().expect("Line chunk should be present");
    assert!(
        matches!(result, Err(BeamError::UnexpectedTermShape { chunk, .. }) if &chunk == b"Line"),
        "expected UnexpectedTermShape for unknown tag, got {result:?}"
    );
}

#[test]
fn parse_line_fname_truncated() {
    // Header NumFnames=1 but the Fname length-prefix points past the end.
    let mut payload: Vec<u8> = Vec::new();
    payload.extend_from_slice(&0u32.to_be_bytes()); // ver
    payload.extend_from_slice(&0u32.to_be_bytes()); // bits
    payload.extend_from_slice(&0u32.to_be_bytes()); // num_instr
    payload.extend_from_slice(&0u32.to_be_bytes()); // num_lines = 0
    payload.extend_from_slice(&1u32.to_be_bytes()); // num_fnames = 1
    // Fname: length=100 but only 3 bytes of name follow.
    payload.extend_from_slice(&100u16.to_be_bytes()); // Len=100
    payload.extend_from_slice(b"abc"); // only 3 bytes

    let beam = beam_with_line(&payload);
    let parsed = ParsedBeam::parse(&beam).expect("should parse");
    let result = parsed.lines().expect("Line chunk should be present");
    assert!(
        matches!(result, Err(BeamError::UnexpectedTermShape { chunk, .. }) if &chunk == b"Line"),
        "expected UnexpectedTermShape for truncated fname, got {result:?}"
    );
}

#[test]
fn parse_line_fname_invalid_utf8() {
    // Fname bytes are not valid UTF-8.
    let mut payload: Vec<u8> = Vec::new();
    payload.extend_from_slice(&0u32.to_be_bytes()); // ver
    payload.extend_from_slice(&0u32.to_be_bytes()); // bits
    payload.extend_from_slice(&0u32.to_be_bytes()); // num_instr
    payload.extend_from_slice(&0u32.to_be_bytes()); // num_lines = 0
    payload.extend_from_slice(&1u32.to_be_bytes()); // num_fnames = 1
    // Fname: 3 bytes of invalid UTF-8.
    payload.extend_from_slice(&3u16.to_be_bytes()); // Len=3
    payload.extend_from_slice(&[0xFF, 0xFE, 0xFD]); // invalid UTF-8

    let beam = beam_with_line(&payload);
    let parsed = ParsedBeam::parse(&beam).expect("should parse");
    let result = parsed.lines().expect("Line chunk should be present");
    assert!(
        matches!(result, Err(BeamError::UnexpectedTermShape { chunk, .. }) if &chunk == b"Line"),
        "expected UnexpectedTermShape for invalid UTF-8 fname, got {result:?}"
    );
}

#[test]
fn parse_line_tag_a_zero_is_source() {
    // Wire tag_a(0) is NOT a sentinel: it sets the running file index back
    // to the module's own source (index 0 over `[source | fnames]`). OTP
    // emits it when a module's lines leave an included file and return to
    // the source. Stream: tag_a(1), tag_i(1) [files[0]], then
    // tag_a(0), tag_i(2) [back to source].
    let payload = build_line_chunk(0, 0, 10, &[(1, 1), (0, 2)], &["inc.hrl"]);
    let beam = beam_with_line(&payload);
    let parsed = ParsedBeam::parse(&beam).expect("should parse");
    let table = parsed
        .lines()
        .expect("Line chunk should be present")
        .expect("Line chunk should decode");

    assert_eq!(table.files, ["inc.hrl"]);
    assert_eq!(
        table.entries,
        [
            LineEntry {
                file: LineFile::Named(0),
                line: 1
            },
            LineEntry {
                file: LineFile::Source,
                line: 2
            },
        ]
    );
}

#[test]
fn parse_line_leading_tag_i_is_source() {
    // Regression test for the inverted-file-index bug: an ordinary
    // single-file module opens its Line stream with a bare tag_i (the
    // running index starts at 0 = source), with no preceding tag_a. This
    // must decode to a `Source` entry, not be rejected as malformed.
    let mut payload: Vec<u8> = Vec::new();
    payload.extend_from_slice(&0u32.to_be_bytes()); // ver
    payload.extend_from_slice(&0u32.to_be_bytes()); // bits
    payload.extend_from_slice(&0u32.to_be_bytes()); // num_instr
    payload.extend_from_slice(&1u32.to_be_bytes()); // num_lines = 1
    payload.extend_from_slice(&0u32.to_be_bytes()); // num_fnames = 0
    // Stream: bare tag_i(5) with no preceding tag_a.
    payload.extend(encode_tag_byte(1 /* tag_i */, 5));

    let beam = beam_with_line(&payload);
    let parsed = ParsedBeam::parse(&beam).expect("should parse");
    let table = parsed
        .lines()
        .expect("Line chunk should be present")
        .expect("Line chunk should decode");

    assert_eq!(table.entries.len(), 1);
    assert_eq!(table.entries[0].file, LineFile::Source);
    assert_eq!(table.entries[0].line, 5);
}

#[test]
fn parse_line_value_exceeds_u32() {
    // Hand-construct a 5-byte tag_i token whose value is 2^32 (positive,
    // but past u32::MAX). The decoder must reject rather than silently
    // truncate via `as u32`, both for a line in the module's own source
    // and for one after a tag_a file marker.
    for named_file in [false, true] {
        let mut payload: Vec<u8> = Vec::new();
        payload.extend_from_slice(&0u32.to_be_bytes()); // ver
        payload.extend_from_slice(&0u32.to_be_bytes()); // bits
        payload.extend_from_slice(&0u32.to_be_bytes()); // num_instr
        payload.extend_from_slice(&1u32.to_be_bytes()); // num_lines = 1
        payload.extend_from_slice(&1u32.to_be_bytes()); // num_fnames = 1
        if named_file {
            // tag_a(1): wire fname index 1 is within range (1..=1).
            payload.extend(encode_tag_byte(2 /* tag_a */, 1));
        }
        let token_offset = payload.len() - 20;
        // Hand-built 5-byte tag_i token: first byte = ((5-2) << 5) | tag_i | 0x18
        // = (3 << 5) | 1 | 0x18 = 0x60 | 0x19 = 0x79. Payload 2^32: five
        // bytes [0x01, 0, 0, 0, 0] (top bit clear, so it stays positive).
        payload.push(0x79);
        payload.extend_from_slice(&[0x01, 0x00, 0x00, 0x00, 0x00]);
        // fname entry: "x.erl" (satisfies num_fnames=1; reached after stream).
        let name = b"x.erl";
        payload.extend_from_slice(&(name.len() as u16).to_be_bytes());
        payload.extend_from_slice(name);

        let beam = beam_with_line(&payload);
        let parsed = ParsedBeam::parse(&beam).expect("should parse");
        let result = parsed.lines().expect("Line chunk should be present");
        let Err(BeamError::UnexpectedTermShape { chunk, detail }) = result else {
            panic!("expected UnexpectedTermShape for tag_i value > u32::MAX, got {result:?}");
        };
        assert_eq!(&chunk, b"Line");
        assert_eq!(
            detail,
            format!(
                "Line stream: tag_i value 4294967296 at offset {} exceeds u32::MAX",
                20 + token_offset
            ),
            "named_file = {named_file}"
        );
    }
}

#[test]
fn parse_line_negative_long_tag_i_rejected() {
    // OTP sign-extends a multi-byte tag_i payload to its declared width
    // and rejects negative line values (beam_file.c parse_line_chunk):
    // a two-byte payload [0xFF, 0xFF] is -1 there, not 65535, and
    // [0x80, 0x00] is -32768, not 32768. An unsigned reader would admit
    // both as ordinary line numbers.
    let stream_with = |payload_bytes: &[u8]| -> Vec<u8> {
        let mut payload: Vec<u8> = Vec::new();
        payload.extend_from_slice(&0u32.to_be_bytes()); // ver
        payload.extend_from_slice(&0u32.to_be_bytes()); // bits
        payload.extend_from_slice(&0u32.to_be_bytes()); // num_instr
        payload.extend_from_slice(&1u32.to_be_bytes()); // num_lines = 1
        payload.extend_from_slice(&0u32.to_be_bytes()); // num_fnames = 0
        // 2-byte payload tag_i: first byte = (0 << 5) | tag_i | 0x18.
        payload.push(0x19);
        payload.extend_from_slice(payload_bytes);
        payload
    };
    for payload_bytes in [&[0xFF_u8, 0xFF][..], &[0x80, 0x00]] {
        let beam = beam_with_line(&stream_with(payload_bytes));
        let parsed = ParsedBeam::parse(&beam).expect("should parse");
        let result = parsed.lines().expect("Line chunk should be present");
        let Err(BeamError::UnexpectedTermShape { chunk, detail }) = result else {
            panic!("expected rejection of negative tag_i payload {payload_bytes:?}");
        };
        assert_eq!(&chunk, b"Line");
        assert!(detail.contains("negative"), "got: {detail}");
    }
}

#[test]
fn parse_line_positive_long_tag_i_accepted() {
    // A multi-byte payload with a clear sign bit stays a positive line
    // number: two-byte payload [0x01, 0x86] is 390, and the existing
    // three-byte form covers larger values.
    let mut payload: Vec<u8> = Vec::new();
    payload.extend_from_slice(&0u32.to_be_bytes()); // ver
    payload.extend_from_slice(&0u32.to_be_bytes()); // bits
    payload.extend_from_slice(&0u32.to_be_bytes()); // num_instr
    payload.extend_from_slice(&1u32.to_be_bytes()); // num_lines = 1
    payload.extend_from_slice(&0u32.to_be_bytes()); // num_fnames = 0
    payload.push(0x19); // 2-byte payload tag_i
    payload.extend_from_slice(&[0x01, 0x86]);

    let beam = beam_with_line(&payload);
    let parsed = ParsedBeam::parse(&beam).expect("should parse");
    let table = parsed
        .lines()
        .expect("Line chunk should be present")
        .expect("Line chunk should decode");
    assert_eq!(table.entries.len(), 1);
    assert_eq!(table.entries[0].line, 390);
}

#[test]
fn parse_line_nbyte_form() {
    // Line number 100000 forces the N-byte form (>= 0x800). Verify the
    // helper builds it correctly and the decoder reads it back.
    let payload = build_line_chunk(0, 0, 1, &[(0, 100000)], &[]);
    let beam = beam_with_line(&payload);
    let parsed = ParsedBeam::parse(&beam).expect("should parse");
    let table = parsed
        .lines()
        .expect("Line chunk should be present")
        .expect("Line chunk should decode");

    assert_eq!(table.entries.len(), 1);
    assert_eq!(table.entries[0].line, 100000);
    assert_eq!(table.entries[0].file, LineFile::Source);
}

#[test]
fn parse_line_tag_a_fname_index_out_of_range() {
    // Header declares num_fnames=2, so valid wire indices are 0..=2
    // (0 = source, 1..=2 = files). The stream contains tag_a(5), beyond
    // the declared fname table. The decoder must return a typed error
    // rather than emitting a `Named` index that callers would panic on
    // when indexing `files`.
    let mut payload: Vec<u8> = Vec::new();
    payload.extend_from_slice(&0u32.to_be_bytes()); // ver
    payload.extend_from_slice(&0u32.to_be_bytes()); // bits
    payload.extend_from_slice(&0u32.to_be_bytes()); // num_instr
    payload.extend_from_slice(&1u32.to_be_bytes()); // num_lines = 1
    payload.extend_from_slice(&2u32.to_be_bytes()); // num_fnames = 2
    // tag_a(5): wire fname index 5, but only 2 fnames declared (valid: 1..=2).
    payload.extend(encode_tag_byte(2 /* tag_a */, 5));
    payload.extend(encode_tag_byte(1 /* tag_i */, 10)); // tag_i(10)
    // Two fnames to satisfy the header (but tag_a(5) is still out of range).
    for name in &["a.erl", "b.erl"] {
        let b = name.as_bytes();
        payload.extend_from_slice(&(b.len() as u16).to_be_bytes());
        payload.extend_from_slice(b);
    }

    let beam = beam_with_line(&payload);
    let parsed = ParsedBeam::parse(&beam).expect("should parse");
    let result = parsed.lines().expect("Line chunk should be present");
    let err = result.expect_err("expected LineFileIndexOutOfRange");
    assert!(
        matches!(
            &err,
            BeamError::LineFileIndexOutOfRange { wire_index, num_fnames }
            if *wire_index == 5 && *num_fnames == 2
        ),
        "expected LineFileIndexOutOfRange for tag_a(5) with num_fnames=2, got {err:?}"
    );
    // Display advertises the inclusive `0..=num_fnames` range: 0 is a valid
    // wire index (it maps to `LineFile::Source`), so the lower bound is 0.
    let rendered = err.to_string();
    assert!(
        rendered.contains("(valid: 0..=2)"),
        "expected Display to advertise '(valid: 0..=2)', got {rendered:?}"
    );
}

// ---------------------------------------------------------------------------
// LitT chunk decoder tests
// ---------------------------------------------------------------------------
//
// Wire format for the full chunk:
//   <<MarkerOrSize:32, Body/binary>>
//   - MarkerOrSize == 0: Body is the literal table directly (OTP 28+ default).
//   - MarkerOrSize != 0: Body is zlib-compressed (OTP 27 and earlier, and
//     the current compiler's `compressed_literals` option); MarkerOrSize is
//     the original byte size (sanity-check after decompression).
//
// Literal table body:
//   <<NumLits:32, [<<EntrySize:32, EtfBlob:EntrySize/binary>>]>>
//
// Each EtfBlob is a complete term_to_binary/1 payload (leading 131 byte).

/// Encode a list of Terms into the LitT inner table format:
/// `<<NumLits:32, [<<EntrySize:32, EtfBlob>>]>>`.
fn build_literal_table(literals: &[erly_etf::Term]) -> Vec<u8> {
    let mut out = Vec::new();
    out.extend_from_slice(&(literals.len() as u32).to_be_bytes());
    for term in literals {
        let blob = erly_etf::encode_with_prefix(term);
        out.extend_from_slice(&(blob.len() as u32).to_be_bytes());
        out.extend_from_slice(&blob);
    }
    out
}

/// Wrap a literal table in the uncompressed LitT chunk envelope:
/// `<<0:32, Body/binary>>`.
fn build_litt_uncompressed(table: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    out.extend_from_slice(&0u32.to_be_bytes()); // marker = 0 -> uncompressed
    out.extend_from_slice(table);
    out
}

/// Wrap a literal table in the compressed LitT chunk envelope:
/// `<<OriginalSize:32, ZlibCompressedBody>>`.
#[cfg(feature = "deflate")]
fn build_litt_compressed(table: &[u8]) -> Vec<u8> {
    use flate2::write::ZlibEncoder;
    use std::io::Write as _;
    let original_size = table.len() as u32;
    let mut enc = ZlibEncoder::new(Vec::new(), flate2::Compression::default());
    enc.write_all(table).unwrap();
    let compressed = enc.finish().unwrap();
    let mut out = Vec::new();
    out.extend_from_slice(&original_size.to_be_bytes());
    out.extend_from_slice(&compressed);
    out
}

/// Build a minimal valid BEAM with a LitT chunk payload injected.
fn beam_with_litt(litt_payload: &[u8]) -> Vec<u8> {
    let atu8 = build_atu8(&["mymod"]);
    build_beam(&[
        (b"AtU8", &atu8),
        (b"Code", &[]),
        (b"ExpT", &[]),
        (b"ImpT", &[]),
        (b"StrT", &[]),
        (b"LitT", litt_payload),
    ])
}

#[test]
fn parse_litt_absent() {
    // LitT chunk not present in the BEAM: literals() returns None.
    let beam_bytes = minimal_valid_beam();
    let parsed = ParsedBeam::parse(&beam_bytes).expect("should parse");
    assert!(
        parsed.literals().is_none(),
        "expected None for absent LitT chunk"
    );
}

#[test]
fn parse_litt_uncompressed_empty() {
    // LitT with num_lits = 0. Decoded vec should be empty.
    let table = build_literal_table(&[]);
    let chunk = build_litt_uncompressed(&table);
    let beam = beam_with_litt(&chunk);
    let parsed = ParsedBeam::parse(&beam).expect("should parse");
    let literals = parsed
        .literals()
        .expect("LitT chunk should be present")
        .expect("LitT should decode");
    assert!(
        literals.is_empty(),
        "expected empty literals, got {literals:?}"
    );
}

#[test]
fn parse_litt_uncompressed_one_atom() {
    // Single literal: the atom `foo`. Round-trip via uncompressed envelope.
    use erly_etf::Term;
    use erly_symbols::Atom;

    let foo = Term::Atom(Atom::from_utf8(b"foo").unwrap());
    let table = build_literal_table(std::slice::from_ref(&foo));
    let chunk = build_litt_uncompressed(&table);
    let beam = beam_with_litt(&chunk);
    let parsed = ParsedBeam::parse(&beam).expect("should parse");
    let literals = parsed
        .literals()
        .expect("LitT chunk should be present")
        .expect("LitT should decode");
    assert_eq!(literals.len(), 1, "expected 1 literal");
    assert_eq!(literals[0], foo, "decoded literal should match original");
}

#[test]
fn parse_litt_uncompressed_mixed() {
    // Multiple literals of the kinds a real OTP module commonly embeds in
    // its literal table: small int, int, atom, binary, tuple, proper
    // list, float, map.
    use erly_etf::{EtfFloat, Term};
    use erly_symbols::Atom;

    let originals = vec![
        Term::SmallInteger(7),
        Term::Integer(42),
        Term::Atom(Atom::from_utf8(b"smeg").unwrap()),
        Term::Binary(b"holly".to_vec()),
        Term::Tuple(vec![
            Term::Atom(Atom::from_utf8(b"red").unwrap()),
            Term::Integer(3),
        ]),
        Term::List {
            elements: vec![Term::SmallInteger(1), Term::SmallInteger(2)],
            tail: Box::new(Term::Nil),
        },
        Term::Float(EtfFloat::try_from(2.5_f64).unwrap()),
        Term::Map(vec![(
            Term::Atom(Atom::from_utf8(b"key").unwrap()),
            Term::Integer(1),
        )]),
    ];
    let table = build_literal_table(&originals);
    let chunk = build_litt_uncompressed(&table);
    let beam = beam_with_litt(&chunk);
    let parsed = ParsedBeam::parse(&beam).expect("should parse");
    let literals = parsed
        .literals()
        .expect("LitT chunk should be present")
        .expect("LitT should decode");
    assert_eq!(literals.len(), originals.len(), "literal count mismatch");
    for (i, (got, expected)) in literals.iter().zip(originals.iter()).enumerate() {
        assert_eq!(
            got, expected,
            "literal[{i}] mismatch: got {got:?}, expected {expected:?}"
        );
    }
}

#[test]
fn parse_litt_marker_exceeds_cap() {
    // Hostile marker_or_size of 0x4000_0001 (1 GiB + 1), above the
    // 64 MiB literal-table cap. The size check rejects it with a typed
    // error; the body that follows is not valid zlib.
    let mut payload: Vec<u8> = Vec::new();
    payload.extend_from_slice(&0x4000_0001u32.to_be_bytes());
    payload.extend_from_slice(&[0u8; 16]); // some bytes; never read

    let beam = beam_with_litt(&payload);
    let parsed = ParsedBeam::parse(&beam).expect("should parse");
    let result = parsed.literals().expect("LitT chunk should be present");
    let Err(BeamError::UnexpectedTermShape { chunk, detail }) = result else {
        panic!("expected UnexpectedTermShape for over-cap marker, got {result:?}");
    };
    assert_eq!(&chunk, b"LitT");
    assert_eq!(
        detail,
        "LitT marker_or_size 1073741825 exceeds 67108864-byte cap"
    );
}

// The compressed-table tests below exercise the inflater; without the
// `deflate` feature the LitT compressed envelope is only admitted or
// refused by `parse_litt_decompress_failure`.
#[cfg(feature = "deflate")]
#[test]
fn parse_litt_compressed_round_trip() {
    // Four literals (atom, int, binary, tuple) wrapped in the compressed
    // envelope; each must decode back to its original.
    //
    // Note: this test compresses with `flate2` and decompresses with `flate2`,
    // so it does not verify interop with OTP's `zlib:compress/1`.
    use erly_etf::Term;
    use erly_symbols::Atom;

    let atom_lit = Term::Atom(Atom::from_utf8(b"rimmer").unwrap());
    let int_lit = Term::Integer(1001);
    let bin_lit = Term::Binary(b"starbug".to_vec());
    let tuple_lit = Term::Tuple(vec![
        Term::Atom(Atom::from_utf8(b"cat").unwrap()),
        Term::Integer(9),
    ]);

    let originals = vec![
        atom_lit.clone(),
        int_lit.clone(),
        bin_lit.clone(),
        tuple_lit.clone(),
    ];
    let table = build_literal_table(&originals);
    let chunk = build_litt_compressed(&table);
    let beam = beam_with_litt(&chunk);
    let parsed = ParsedBeam::parse(&beam).expect("should parse");
    let literals = parsed
        .literals()
        .expect("LitT chunk should be present")
        .expect("LitT should decode");
    assert_eq!(
        literals.len(),
        4,
        "expected 4 literals from compressed LitT"
    );
    for (i, (got, expected)) in literals.iter().zip(originals.iter()).enumerate() {
        assert_eq!(
            got, expected,
            "literal[{i}] mismatch in compressed round-trip: got {got:?}, expected {expected:?}"
        );
    }
}

#[test]
fn parse_litt_truncated_marker() {
    // LitT chunk has only 3 bytes -- no full 4-byte marker word.
    // Expect UnexpectedTermShape.
    let chunk: &[u8] = &[0, 0, 0]; // only 3 bytes
    let beam = beam_with_litt(chunk);
    let parsed = ParsedBeam::parse(&beam).expect("should parse");
    let result = parsed.literals().expect("LitT chunk should be present");
    assert!(
        matches!(result, Err(BeamError::UnexpectedTermShape { chunk, .. }) if &chunk == b"LitT"),
        "expected UnexpectedTermShape for truncated marker, got {result:?}"
    );
}

#[test]
fn parse_litt_truncated_table_header() {
    // Marker = 0 (uncompressed) but only 2 bytes follow, so the num_lits
    // word is not readable. Expect UnexpectedTermShape.
    let mut chunk = Vec::new();
    chunk.extend_from_slice(&0u32.to_be_bytes()); // marker = 0 (uncompressed)
    chunk.extend_from_slice(&[0x00, 0x01]); // only 2 of 4 bytes for num_lits
    let beam = beam_with_litt(&chunk);
    let parsed = ParsedBeam::parse(&beam).expect("should parse");
    let result = parsed.literals().expect("LitT chunk should be present");
    assert!(
        matches!(result, Err(BeamError::UnexpectedTermShape { chunk, .. }) if &chunk == b"LitT"),
        "expected UnexpectedTermShape for truncated table header, got {result:?}"
    );
}

#[test]
fn parse_litt_entry_size_overruns() {
    // Uncompressed: num_lits=1, entry_size=100, but only 5 bytes of blob
    // follow. Expect UnexpectedTermShape.
    let mut table = Vec::new();
    table.extend_from_slice(&1u32.to_be_bytes()); // num_lits = 1
    table.extend_from_slice(&100u32.to_be_bytes()); // entry_size = 100
    table.extend_from_slice(&[131, 0, 0, 0, 0]); // only 5 bytes of ETF blob
    let chunk = build_litt_uncompressed(&table);
    let beam = beam_with_litt(&chunk);
    let parsed = ParsedBeam::parse(&beam).expect("should parse");
    let result = parsed.literals().expect("LitT chunk should be present");
    assert!(
        matches!(result, Err(BeamError::UnexpectedTermShape { chunk, .. }) if &chunk == b"LitT"),
        "expected UnexpectedTermShape for entry_size overrun, got {result:?}"
    );
}

#[cfg(feature = "deflate")]
#[test]
fn parse_litt_compressed_size_mismatch() {
    // Compressed LitT where the marker word (claimed original size) does not
    // match the actual decompressed length. Expect UnexpectedTermShape.
    use erly_etf::Term;
    use erly_symbols::Atom;

    let table = build_literal_table(&[Term::Atom(Atom::from_utf8(b"lister").unwrap())]);
    // Build a correctly compressed buffer, but then overwrite the marker
    // with a wrong size.
    let correct_chunk = build_litt_compressed(&table);

    // The first 4 bytes of correct_chunk are the original_size. Corrupt them.
    let mut bad_chunk = correct_chunk;
    let wrong_size = (table.len() as u32).wrapping_add(42);
    bad_chunk[0..4].copy_from_slice(&wrong_size.to_be_bytes());

    let beam = beam_with_litt(&bad_chunk);
    let parsed = ParsedBeam::parse(&beam).expect("should parse");
    let result = parsed.literals().expect("LitT chunk should be present");
    assert!(
        matches!(result, Err(BeamError::UnexpectedTermShape { chunk, .. }) if &chunk == b"LitT"),
        "expected UnexpectedTermShape for size mismatch, got {result:?}"
    );
}

#[test]
fn parse_litt_decompress_failure() {
    // Compressed envelope (marker != 0) with bytes that don't form a valid
    // zlib stream. The observable contract is BeamError::Decompress with
    // chunk LitT in both builds: with the `deflate` feature the enabled
    // inflater rejects the payload, without it the feature-disabled
    // admission produces the same variant and chunk label without reading
    // the payload.
    let mut chunk = Vec::new();
    let claimed_size: u32 = 20;
    chunk.extend_from_slice(&claimed_size.to_be_bytes()); // nonzero marker
    chunk.extend_from_slice(&[0xDE, 0xAD, 0xBE, 0xEF, 0x00, 0xFF]); // not a zlib stream
    let beam = beam_with_litt(&chunk);
    let parsed = ParsedBeam::parse(&beam).expect("should parse");
    let result = parsed.literals().expect("LitT chunk should be present");
    #[cfg(feature = "deflate")]
    {
        let Err(BeamError::Decompress { chunk, source }) = result else {
            panic!("expected Decompress for bad zlib stream, got Ok(..)");
        };
        assert_eq!(&chunk, b"LitT");
        let message = source.to_string();
        assert!(
            !message.contains("requires the `deflate` feature"),
            "feature-disabled admission must not stand in for inflater rejection: {message}"
        );
    }
    #[cfg(not(feature = "deflate"))]
    {
        assert!(
            matches!(result, Err(BeamError::Decompress { chunk, .. }) if &chunk == b"LitT"),
            "expected Decompress for compressed LitT without the `deflate` feature, got {result:?}"
        );
    }
}

#[test]
fn parse_litt_etf_decode_failure() {
    // Valid uncompressed envelope + table header, but the entry's ETF blob
    // has an unknown tag (0xFF). Expect BeamError::EtfDecode with chunk=LitT.
    let mut table = Vec::new();
    table.extend_from_slice(&1u32.to_be_bytes()); // num_lits = 1
    // 3-byte blob: version byte 131 + unknown tag 0xFF + one filler byte.
    let bad_blob: &[u8] = &[131, 0xFF, 0x00];
    table.extend_from_slice(&(bad_blob.len() as u32).to_be_bytes());
    table.extend_from_slice(bad_blob);
    let chunk = build_litt_uncompressed(&table);
    let beam = beam_with_litt(&chunk);
    let parsed = ParsedBeam::parse(&beam).expect("should parse");
    let result = parsed.literals().expect("LitT chunk should be present");
    assert!(
        matches!(result, Err(BeamError::EtfDecode { chunk, .. }) if &chunk == b"LitT"),
        "expected EtfDecode for malformed ETF blob, got {result:?}"
    );
}

// ---------------------------------------------------------------------------
// Encoder round-trip
// ---------------------------------------------------------------------------

#[test]
fn parse_encode_round_trip() {
    // Build a minimal BEAM via build_beam and verify that
    // parse -> encode produces byte-identical output.
    let original = minimal_valid_beam();
    let parsed = ParsedBeam::parse(&original).expect("should parse");
    let reencoded = parsed
        .encode()
        .expect("encode() should not fail for valid BEAM");
    assert_eq!(
        reencoded, original,
        "encode() should reproduce the original bytes byte-for-byte"
    );
}

#[test]
fn executable_index_selects_final_chunks_before_atom_decoding() {
    let original = ParsedBeam::parse(include_bytes!("../fixtures/otp29_md5_chunks.beam"))
        .expect("real OTP fixture");
    let mut chunks = original.to_chunks();
    let atoms = chunks
        .iter_mut()
        .find(|chunk| &chunk.id == b"AtU8")
        .expect("modern compiler atoms");
    let selected_atoms = std::mem::replace(&mut atoms.data, vec![0]);
    chunks.push(erly_beam::Chunk {
        id: *b"AtU8",
        data: selected_atoms,
    });
    chunks.push(erly_beam::Chunk {
        id: *b"Atom",
        data: b"ignored obsolete table".to_vec(),
    });
    chunks.retain(|chunk| &chunk.id != b"StrT");
    let refs: Vec<_> = chunks
        .iter()
        .map(|chunk| (&chunk.id, chunk.data.as_slice()))
        .collect();
    let bytes = build_beam(&refs);
    assert!(matches!(
        ParsedBeam::parse(&bytes),
        Err(BeamError::AtomTableMalformed)
    ));
    let executable =
        ParsedBeam::parse_executable(&bytes).expect("final modern table and absent unused strings");
    assert_eq!(executable.atoms(), original.atoms());
    assert_eq!(executable.atom_encoding(), AtomEncoding::Utf8);
    assert!(executable.chunk(b"Atom").is_none());
    assert!(executable.chunk(b"StrT").is_none());
    assert_eq!(executable.module_md5(), original.module_md5());
}

#[test]
fn executable_empty_optional_chunks_override_earlier_payloads() {
    let original = ParsedBeam::parse(include_bytes!("../fixtures/otp29_md5_chunks.beam"))
        .expect("real OTP fixture");
    let mut chunks = original.to_chunks();
    for id in [
        *b"Attr", *b"CInf", *b"Line", *b"LocT", *b"FunT", *b"LitT", *b"Recs", *b"Type",
    ] {
        chunks.push(erly_beam::Chunk {
            id,
            data: Vec::new(),
        });
    }
    let refs: Vec<_> = chunks
        .iter()
        .map(|chunk| (&chunk.id, chunk.data.as_slice()))
        .collect();
    let bytes = build_beam(&refs);
    let tooling = ParsedBeam::parse(&bytes).expect("tooling index");
    assert!(
        tooling
            .compile_info()
            .expect("original compile info")
            .is_ok()
    );
    let executable = ParsedBeam::parse_executable(&bytes).expect("executable index");
    for id in [
        b"Attr", b"CInf", b"Line", b"LocT", b"FunT", b"LitT", b"Recs", b"Type",
    ] {
        assert!(
            executable.chunk(id).is_none(),
            "empty selected chunk {id:?}"
        );
    }
}

#[test]
fn executable_form_rejects_unsigned_high_bit_size() {
    // A declared FORM length above the signed range is rejected by the
    // executable range gate (declared must be a positive i32) before
    // any byte-extent check. The assertion observes the error class
    // and the declared size it reports; it deliberately does not
    // distinguish that gate from the shared declared-versus-available
    // extent check, which reports the same error class for a declared
    // length the input cannot hold.
    let mut bytes = minimal_valid_beam();
    bytes[4..8].copy_from_slice(&u32::MAX.to_be_bytes());
    assert!(
        matches!(ParsedBeam::parse_executable(&bytes), Err(BeamError::BadFormSize { declared, .. }) if declared == u32::MAX as usize)
    );
}

#[test]
fn encode_chunks_rejects_non_ascii_chunk_id() {
    // The reader refuses non-printable chunk ids; the writer must apply
    // the same contract rather than emitting an image nothing can parse.
    let chunks = vec![
        Chunk {
            id: *b"Co\xFFe",
            data: Vec::new(),
        },
        Chunk {
            id: *b"ExpT",
            data: Vec::new(),
        },
        Chunk {
            id: *b"ImpT",
            data: Vec::new(),
        },
        Chunk {
            id: *b"StrT",
            data: Vec::new(),
        },
    ];
    let err = encode_chunks(&chunks).expect_err("non-printable chunk id must be rejected");
    assert!(
        matches!(err, EncodeError::NonAsciiChunkId { index: 0 }),
        "expected NonAsciiChunkId {{ index: 0 }}, got: {err}"
    );
    assert!(
        err.to_string()
            .contains("chunk at index 0 carries a non-printable chunk id"),
        "diagnostic must name the printable-range rejection: {err}"
    );
}

#[test]
fn dbgb_accessor_classifies_header_before_literals() {
    // A `"DbgB"` chunk with an unsupported version word decodes to
    // Ok(None) without touching LitT: the accessor must classify the
    // header first, so a corrupt literal table cannot mask the
    // forward-compatibility outcome.
    let litt = {
        let mut payload = Vec::new();
        payload.extend_from_slice(&16u32.to_be_bytes()); // declared size (compressed path)
        payload.extend_from_slice(b"not-a-zlib-stream");
        payload
    };
    let dbgb_unsupported_version = {
        let mut payload = Vec::new();
        payload.extend_from_slice(&2u32.to_be_bytes()); // version 2
        payload
    };
    let atu8 = build_atu8(&["mymod"]);
    let beam = build_beam(&[
        (b"AtU8", &atu8),
        (b"Code", &[]),
        (b"ExpT", &[]),
        (b"ImpT", &[]),
        (b"StrT", &[]),
        (b"LitT", &litt),
        (b"DbgB", &dbgb_unsupported_version),
    ]);
    let parsed = ParsedBeam::parse(&beam).expect("should parse");
    assert!(
        parsed.literals().is_some_and(|r| r.is_err()),
        "corrupt LitT must decode to an error for the premise to hold"
    );
    assert!(
        matches!(
            parsed.dbgb().expect("DbgB chunk should be present"),
            Ok(None)
        ),
        "unsupported version must yield Ok(None) without a literal error"
    );
}

#[test]
fn dbgb_accessor_returns_none_for_empty_chunk() {
    // OTP treats an empty optional chunk as absent; an empty `"DbgB"`
    // must therefore be `None` (not a decode) through the accessor too.
    let atu8 = build_atu8(&["mymod"]);
    let beam = build_beam(&[
        (b"AtU8", &atu8),
        (b"Code", &[]),
        (b"ExpT", &[]),
        (b"ImpT", &[]),
        (b"StrT", &[]),
        (b"DbgB", &[]),
    ]);
    let parsed = ParsedBeam::parse(&beam).expect("should parse");
    assert!(
        parsed.dbgb().is_none(),
        "empty DbgB is absent debug information"
    );
}

#[test]
fn stamp_spec_verified_updates_every_attr_occurrence() {
    use erly_etf::{Term, decode_with_prefix};

    // Each Attr occurrence keeps its own proplist: the tooling reader
    // selects the first occurrence and the executable index the last,
    // so stamping must apply the marker per occurrence instead of
    // copying one chunk's attributes over the others. Every assertion
    // compares the full decoded proplist, so a changed attribute value
    // or a stale marker fails.
    let atom = |name: &str| Term::Atom(erly_beam::Atom::known(name));
    let one_value_list = |value: Term| Term::List {
        elements: vec![value],
        tail: Box::new(Term::Nil),
    };
    let pair = |key: &str, value: Term| Term::Tuple(vec![atom(key), one_value_list(value)]);
    let attr = |pairs: &[(&str, i32)]| -> Vec<u8> {
        let term = Term::List {
            elements: pairs
                .iter()
                .map(|(key, value)| pair(key, Term::Integer(*value)))
                .collect(),
            tail: Box::new(Term::Nil),
        };
        erly_etf::encode_with_prefix(&term)
    };
    let attr_data = |data: &[u8]| decode_with_prefix(data).expect("Attr chunk decodes");

    let atu8 = build_atu8(&["mymod"]);
    let original = build_beam(&[
        (b"AtU8", &atu8),
        (b"Code", &[]),
        (b"ExpT", &[]),
        (b"ImpT", &[]),
        (b"StrT", &[]),
        (b"Attr", &attr(&[("keep_a", 1)])),
        (
            b"Attr",
            &attr(&[("dreamvm_spec_verified", 7), ("keep_b", 2)]),
        ),
    ]);

    // Stamping: both occurrences gain the fresh true marker and keep
    // their own attributes; the stale marker [7] in the last chunk is
    // replaced, not kept or duplicated.
    let stamped = erly_beam::stamp_spec_verified(&original, true).expect("stamp succeeds");
    let parsed = ParsedBeam::parse(&stamped).expect("stamped image parses");
    let attrs: Vec<Term> = parsed
        .chunks()
        .into_iter()
        .filter(|chunk| &chunk.id == b"Attr")
        .map(|chunk| attr_data(chunk.data))
        .collect();
    assert_eq!(attrs.len(), 2, "premise: duplicate Attr chunks preserved");
    let verified = || pair("dreamvm_spec_verified", atom("true"));
    assert_eq!(
        attrs[0],
        Term::List {
            elements: vec![pair("keep_a", Term::Integer(1)), verified()],
            tail: Box::new(Term::Nil),
        }
    );
    assert_eq!(
        attrs[1],
        Term::List {
            elements: vec![pair("keep_b", Term::Integer(2)), verified()],
            tail: Box::new(Term::Nil),
        }
    );

    // Removal: the marker disappears from both occurrences while the
    // distinct attributes and their exact values survive.
    let unstamped = erly_beam::stamp_spec_verified(&stamped, false).expect("removal succeeds");
    let parsed = ParsedBeam::parse(&unstamped).expect("unstamped image parses");
    let attrs: Vec<Term> = parsed
        .chunks()
        .into_iter()
        .filter(|chunk| &chunk.id == b"Attr")
        .map(|chunk| attr_data(chunk.data))
        .collect();
    assert_eq!(attrs.len(), 2);
    assert_eq!(
        attrs[0],
        Term::List {
            elements: vec![pair("keep_a", Term::Integer(1))],
            tail: Box::new(Term::Nil),
        }
    );
    assert_eq!(
        attrs[1],
        Term::List {
            elements: vec![pair("keep_b", Term::Integer(2))],
            tail: Box::new(Term::Nil),
        }
    );
}

#[test]
fn encode_chunks_requires_an_atom_table() {
    // beam_lib fails with missing_chunk "Atom" and every reader decodes
    // an atom table, so the writer's gate rejects an image that has the
    // four mandatory chunks but no AtU8/Atom table.
    let chunks = vec![
        Chunk {
            id: *b"Code",
            data: Vec::new(),
        },
        Chunk {
            id: *b"ExpT",
            data: Vec::new(),
        },
        Chunk {
            id: *b"ImpT",
            data: Vec::new(),
        },
        Chunk {
            id: *b"StrT",
            data: Vec::new(),
        },
    ];
    let err = encode_chunks(&chunks).expect_err("an image without an atom table must be rejected");
    assert!(
        matches!(err, EncodeError::MandatoryChunkMissing { id } if &id == b"AtU8"),
        "expected MandatoryChunkMissing {{ id: AtU8 }}, got: {err}"
    );
}

#[test]
fn deterministic_vsn_frames_export_names() {
    use erly_etf::Term;

    // Raw concatenation is ambiguous: exports `a/65` then `b/66` hash
    // identically to the single export `a/Ab`/66 because `a` + '/' +
    // 'A' reproduces the name `a/Ab`. Length-framing each name must
    // separate them (both specs also carry the automatic module_info
    // exports).
    let spec_for = |exports: Vec<erly_beam::CompanionFnStub>| erly_beam::CompanionStubSpec {
        module: erly_beam::Atom::known("vsn_collision_probe"),
        exports,
        vsn: None,
        spec_verified: false,
        extra_attributes: Vec::new(),
    };
    let stub = |name: &str, arity: u8| erly_beam::CompanionFnStub {
        name: erly_beam::Atom::known(name),
        arity,
        drmt_spec: None,
    };
    let bytes_a =
        erly_beam::synthesize_companion_stub(&spec_for(vec![stub("a", 65), stub("b", 66)]))
            .expect("spec a synthesizes");
    let bytes_b = erly_beam::synthesize_companion_stub(&spec_for(vec![stub("a/Ab", 66)]))
        .expect("spec b synthesizes");
    let vsn_for = |bytes: &[u8]| -> Term {
        let parsed = ParsedBeam::parse(bytes).expect("stub parses");
        let attrs = parsed
            .attributes()
            .expect("stub has an Attr chunk")
            .expect("Attr decodes");
        let Term::List { elements, tail } = &attrs else {
            panic!("Attr is not a list: {attrs:?}");
        };
        assert!(matches!(**tail, Term::Nil));
        elements
            .iter()
            .find_map(|entry| match entry {
                Term::Tuple(fields) => match fields.as_slice() {
                    [Term::Atom(key), value] if key.as_str() == "vsn" => Some(value.clone()),
                    _ => None,
                },
                _ => None,
            })
            .expect("stub carries a vsn attribute")
    };
    assert_ne!(
        vsn_for(&bytes_a),
        vsn_for(&bytes_b),
        "the collision pair must derive different versions"
    );
}
