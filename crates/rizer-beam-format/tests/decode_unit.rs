// IFF container parser unit tests.
//
// Each test names the reject case, hand-constructs canonical bytes via the
// `build_beam` helper, and asserts the specific error variant via pattern
// matching. One per error path; mirrors the rizer-etf decode_unit.rs style.

use rizer_beam_format::{BeamError, ParsedBeam};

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
fn parse_non_ascii_chunk_id() {
    // Build a BEAM with a chunk id that contains a non-printable byte (0x00).
    let chunk_payload: &[u8] = &[];
    let size_bytes = 0u32.to_be_bytes();
    let form_size: u32 = 4 + 4 + 4; // b"BEAM" + id(4) + size(4)
    let mut beam: Vec<u8> = Vec::new();
    beam.extend_from_slice(b"FOR1");
    beam.extend_from_slice(&form_size.to_be_bytes());
    beam.extend_from_slice(b"BEAM");
    beam.extend_from_slice(b"\x00ode"); // non-ASCII first byte
    beam.extend_from_slice(&size_bytes);
    let _ = chunk_payload;

    let err = ParsedBeam::parse(&beam).unwrap_err();
    assert!(
        matches!(err, BeamError::NonAsciiChunkId { offset: 12 }),
        "unexpected error: {err}"
    );
}

#[test]
fn parse_chunk_size_overruns_form() {
    // Build a BEAM where the AtU8 chunk declares a size that runs past the
    // form end.
    let atu8_payload = build_atu8(&["mymod"]);
    let real_size = atu8_payload.len() as u32;
    // Splice an oversize declaration into the raw bytes.
    let base = build_beam(&[(b"AtU8", &atu8_payload)]);

    // The AtU8 chunk size field is at offset 16 (12 + 4).
    let mut beam = base;
    let inflated = real_size + 1000;
    beam[16..20].copy_from_slice(&inflated.to_be_bytes());

    let err = ParsedBeam::parse(&beam).unwrap_err();
    assert!(
        matches!(
            err,
            BeamError::BadChunkSize { ref id, offset: 12, .. } if id == "AtU8"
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
    assert!(
        matches!(
            ParsedBeam::parse(&beam).unwrap_err(),
            BeamError::AtomTableMalformed
        ),
        "expected AtomTableMalformed"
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
    // Self-check the build_beam helper: build and parse, assert round-trip.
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
}

#[test]
fn parse_trailing_bytes_silently_ignored() {
    // Extra bytes after the declared form end should not cause an error.
    let mut beam = minimal_valid_beam();
    beam.extend_from_slice(&[0xFF; 16]);
    let result = ParsedBeam::parse(&beam);
    assert!(
        result.is_ok(),
        "trailing bytes should be ignored: {result:?}"
    );
}
