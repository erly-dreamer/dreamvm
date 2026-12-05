// Real-fixture ETF decode test.
//
// Fixture provenance:
//   tests/fixtures/test_simple.beam (via erly-symbols/tests/fixtures/)
//     Source: test_simple.erl (fixture originally sourced from a sibling
//     Rust/BEAM analyser; the producing OTP release is not recorded in the
//     file). The chunk's own CInf compile info records compiler
//     application version 9.0.4 and options [debug_info].
//
// This test reads the Dbgi chunk from the committed BEAM bytes, feeds the
// payload to our ETF decoder, and verifies that we get a well-shaped tuple
// back. The Dbgi blob in this file starts with bytes 131 80 (version prefix
// + COMPRESSED tag), so the compressed-wrapper decode path is exercised.
//
// We do not validate every nested field -- the goal is confidence that a
// real-world compressed ETF payload decodes without error and the top-level
// structure is plausible (a tuple, consistent with debug_info).

use erly_etf::{Term, decode_with_prefix};

// Include the BEAM file bytes at compile time. The path is relative to this
// test file, which lives at crates/erly-etf/tests/suite/. The fixture lives
// in crates/erly-symbols/tests/fixtures/, three levels up then across.
const BEAM: &[u8] = include_bytes!("../../../erly-symbols/tests/fixtures/test_simple.beam");

// ---------------------------------------------------------------------------
// Minimal IFF chunk reader (no dep on erly-beam)
// ---------------------------------------------------------------------------

/// Find a named 4-byte chunk in a BEAM IFF file and return its payload bytes.
///
/// IFF layout:
///   "FOR1" <form_size:32be> "BEAM" [chunks...]
/// Each chunk:
///   <id:4bytes> <size:32be> <data:size bytes> <padding to 4 bytes>
fn find_beam_chunk<'a>(beam: &'a [u8], id: &[u8; 4]) -> Option<&'a [u8]> {
    if beam.len() < 12 {
        return None;
    }
    if &beam[0..4] != b"FOR1" {
        return None;
    }
    if &beam[8..12] != b"BEAM" {
        return None;
    }

    let form_size = u32::from_be_bytes(beam[4..8].try_into().ok()?) as usize;
    // The declared form must fit inside the physical blob; a form extent
    // past the bytes present is an incomplete (truncated) file, not a
    // shorter one.
    let form_end = 8usize.checked_add(form_size)?;
    if form_end > beam.len() {
        return None;
    }

    let mut pos = 12usize;
    while pos + 8 <= form_end {
        let chunk_id = &beam[pos..pos + 4];
        let chunk_size = u32::from_be_bytes(beam[pos + 4..pos + 8].try_into().ok()?) as usize;
        let data_start = pos + 8;
        // The chunk payload must lie inside the declared form extent, not
        // merely inside the physical blob.
        let Some(data_end) = data_start.checked_add(chunk_size) else {
            break;
        };
        if data_end > form_end {
            break;
        }
        if chunk_id == id.as_ref() {
            return Some(&beam[data_start..data_end]);
        }
        // Advance past data + padding to 4-byte boundary.
        let Some(padded) = data_start.checked_add((chunk_size + 3) & !3) else {
            break;
        };
        pos = padded;
    }
    None
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[test]
fn dbgi_chunk_decodes_to_tuple() {
    let dbgi = find_beam_chunk(BEAM, b"Dbgi").expect("Dbgi chunk not found in test_simple.beam");

    // The Dbgi payload is a raw ETF term (with version prefix).
    // It starts with 0x83 0x50 (version + COMPRESSED tag), so our
    // compressed-wrapper path is exercised. Pin
    // the tag too, so the claim stays tied to the fixture bytes.
    assert!(
        dbgi.len() >= 2,
        "Dbgi payload too short to be a valid ETF term"
    );
    assert_eq!(
        dbgi[0], 131,
        "Dbgi payload should start with ETF version byte 131"
    );
    assert_eq!(
        dbgi[1], 80,
        "Dbgi payload should carry the COMPRESSED tag (0x50 = 80)"
    );

    let term = decode_with_prefix(dbgi).expect("Dbgi ETF decode failed");

    // OTP debug_info is encoded as a 3-tuple
    //   {debug_info_v1, Backend :: atom(), Metadata}
    // (compile.erl debug_info_chunk/1; the default backend is
    // erl_abstract_code). This test asserts the top-level tuple shape.
    match &term {
        Term::Tuple(elements) => {
            // At minimum, the first element should be an atom (typically
            // `debug_info_v1`).
            assert!(
                !elements.is_empty(),
                "Dbgi top-level tuple must not be empty"
            );
            match &elements[0] {
                Term::Atom(a) => {
                    let s = a.as_str();
                    // Either the modern debug_info_v1 tag or some format atom.
                    assert!(!s.is_empty(), "Dbgi first element atom should not be empty");
                }
                other => panic!("expected Atom as first element of Dbgi tuple, got {other:?}"),
            }
        }
        other => panic!("expected Tuple at top level of Dbgi ETF, got {other:?}"),
    }
}

#[test]
fn dbgi_chunk_structure_matches_expected_shape() {
    // Verify the Dbgi has the expected debug_info_v1 structure:
    //   {debug_info_v1, erl_abstract_code, ...}
    // The committed fixture is one concrete file, so its shape is pinned
    // exactly: a three-field tuple led by the debug_info_v1 atom
    // (`lib/compiler/src/compile.erl` debug_info wrapper).
    let dbgi = find_beam_chunk(BEAM, b"Dbgi").expect("Dbgi chunk not found");
    let term = decode_with_prefix(dbgi).expect("decode failed");

    let Term::Tuple(ref elements) = term else {
        panic!("Dbgi top level must be a tuple");
    };
    assert_eq!(
        elements.len(),
        3,
        "expected the three-field debug_info_v1 tuple, got arity {}",
        elements.len()
    );
    let Term::Atom(marker) = &elements[0] else {
        panic!(
            "expected the debug_info_v1 atom at position 0, got {:?}",
            elements[0]
        );
    };
    assert_eq!(
        marker.as_str(),
        "debug_info_v1",
        "expected debug_info_v1 at position 0"
    );
}
