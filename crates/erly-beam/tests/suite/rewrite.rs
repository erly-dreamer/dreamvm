//! Modify-and-rewrite: raw chunk-payload substitution via
//! [`ParsedBeam::to_chunks`] / [`erly_beam::encode_chunks`].
//!
//! Three invariants:
//! 1. Zero-substitution round-trips: `encode_chunks(&beam.to_chunks())`
//!    equals `beam.encode()`.
//! 2. Substitution takes effect: replacing a chunk's payload re-emits and
//!    re-parses with the new bytes, leaving every other chunk verbatim.
//! 3. Substituting an MD5-insignificant chunk (`Dbgi`/`Docs`/`CInf`/`Attr`)
//!    preserves `module_md5`, since none of those ids appear in
//!    `beam_lib:md5_chunks/0`.
//!
//! Plus: the owned encode path inherits the OTP-mandatory chunk gate.
//!
//! `elixir_simple.beam` is the fixture: it carries a `:elixir_erl` Dbgi chunk
//! and is embedded with `include_bytes!` so the test stays sans-io.

use erly_beam::{EncodeError, ParsedBeam, encode_chunks};

const ELIXIR_SIMPLE: &[u8] = include_bytes!("../fixtures/elixir_simple.beam");

#[test]
fn owned_chunks_round_trip_with_zero_substitutions() {
    let beam = ParsedBeam::parse(ELIXIR_SIMPLE).expect("parse");
    let verbatim = beam.encode().expect("encode");
    let via_owned = encode_chunks(&beam.to_chunks()).expect("encode_chunks");
    assert_eq!(via_owned, verbatim);
}

#[test]
fn substituting_a_chunk_payload_round_trips_the_new_bytes() {
    let beam = ParsedBeam::parse(ELIXIR_SIMPLE).expect("parse");
    let original_dbgi = beam
        .chunk(b"Dbgi")
        .expect("elixir fixture carries Dbgi")
        .data
        .to_vec();

    // Arbitrary payload: parse does not decode Dbgi eagerly (only the atom
    // table and the OTP-mandatory chunks), so a non-ETF blob still re-parses.
    let new_payload = b"\x83m\x00\x00\x00\x03abc".to_vec();
    assert_ne!(new_payload, original_dbgi);

    let mut chunks = beam.to_chunks();
    let dbgi = chunks
        .iter_mut()
        .find(|c| &c.id == b"Dbgi")
        .expect("Dbgi chunk present");
    dbgi.data = new_payload.clone();

    let reencoded = encode_chunks(&chunks).expect("encode_chunks");
    let reparsed = ParsedBeam::parse(&reencoded).expect("re-parse");
    let after = reparsed.chunk(b"Dbgi").expect("Dbgi still present").data;
    assert_eq!(after, new_payload.as_slice());

    // Every other chunk is unchanged, and the chunk inventory itself is
    // preserved: substitution is payload-level, so no sibling may be
    // dropped, added, or reordered (the paired walk below covers both
    // directions, not just the chunks that survived).
    let before_ids: Vec<[u8; 4]> = beam.chunks().iter().map(|c| c.id).collect();
    let after_ids: Vec<[u8; 4]> = reparsed.chunks().iter().map(|c| c.id).collect();
    assert_eq!(after_ids, before_ids, "chunk inventory changed");
    for (before, after) in beam.chunks().iter().zip(reparsed.chunks()) {
        if &after.id == b"Dbgi" {
            continue;
        }
        assert_eq!(after.data, before.data, "chunk {:?} changed", after.id);
    }
}

#[test]
fn substituting_an_md5_insignificant_chunk_preserves_module_md5() {
    let beam = ParsedBeam::parse(ELIXIR_SIMPLE).expect("parse");
    let md5_before = beam.module_md5();

    // Dbgi, Docs, CInf, and Attr are all outside `beam_lib:md5_chunks/0`
    // (Atom, AtU8, Code, StrT, ImpT, ExpT, FunT, LitT, Meta, Recs, DbgB).
    // Append one byte to whichever are present so the payload actually
    // changes; module_md5 must be invariant.
    let mut chunks = beam.to_chunks();
    let mut substituted = 0;
    for id in [b"Dbgi", b"Docs", b"CInf", b"Attr"] {
        if let Some(chunk) = chunks.iter_mut().find(|c| &c.id == id) {
            chunk.data.push(0x00);
            substituted += 1;
        }
    }
    assert!(
        substituted > 0,
        "fixture carried none of Dbgi/Docs/CInf/Attr"
    );

    let reencoded = encode_chunks(&chunks).expect("encode_chunks");
    let reparsed = ParsedBeam::parse(&reencoded).expect("re-parse");
    assert_eq!(
        reparsed.module_md5(),
        md5_before,
        "substituting MD5-insignificant chunks must preserve module_md5"
    );
}

#[test]
fn encode_chunks_enforces_the_mandatory_gate() {
    let beam = ParsedBeam::parse(ELIXIR_SIMPLE).expect("parse");
    let mut chunks = beam.to_chunks();
    chunks.retain(|c| &c.id != b"StrT");
    let err = encode_chunks(&chunks).unwrap_err();
    assert!(
        matches!(err, EncodeError::MandatoryChunkMissing { id } if id == *b"StrT"),
        "expected MandatoryChunkMissing for StrT, got {err:?}"
    );
}
