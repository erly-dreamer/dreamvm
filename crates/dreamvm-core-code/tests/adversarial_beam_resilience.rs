#![forbid(unsafe_code)]
#![allow(missing_docs, clippy::missing_errors_doc, clippy::missing_panics_doc)]

use std::io::Write;
use std::path::{Path, PathBuf};

use dreamvm_core_code::NO_FAIL_PC24;
use dreamvm_core_code::beam_loader::{BeamLoadError, load_beam_module};
use dreamvm_core_word::AtomTable;
use erly_beam::{BeamError, ParsedBeam};

fn sample_beam_bytes() -> Vec<u8> {
    let path: PathBuf = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/bucket_c/bucket_c_map_collisions.beam");
    std::fs::read(&path).expect("bucket_c_map_collisions.beam must exist")
}

fn find_chunk(bytes: &[u8], target: &[u8; 4]) -> (usize, usize, usize) {
    let mut pos = 12usize;
    while pos + 8 <= bytes.len() {
        let id = &bytes[pos..pos + 4];
        let size = u32::from_be_bytes([
            bytes[pos + 4],
            bytes[pos + 5],
            bytes[pos + 6],
            bytes[pos + 7],
        ]) as usize;
        if id == target {
            return (pos, pos + 8, size);
        }
        let pad = (4 - size % 4) % 4;
        pos += 8 + size + pad;
    }
    panic!("chunk {target:?} not found");
}

fn replace_chunk_payload(source: &[u8], target: &[u8; 4], new_payload: &[u8]) -> Vec<u8> {
    let (hdr, payload_start, old_len) = find_chunk(source, target);
    let old_pad = (4 - old_len % 4) % 4;
    let new_pad = (4 - new_payload.len() % 4) % 4;

    let mut out = Vec::new();
    out.extend_from_slice(&source[..hdr + 4]);
    out.extend_from_slice(&(new_payload.len() as u32).to_be_bytes());
    out.extend_from_slice(new_payload);
    out.extend(std::iter::repeat_n(0u8, new_pad));
    out.extend_from_slice(&source[payload_start + old_len + old_pad..]);

    let form_size = (out.len() - 8) as u32;
    out[4..8].copy_from_slice(&form_size.to_be_bytes());
    out
}

fn build_iff_beam(chunks: &[(&[u8; 4], &[u8])]) -> Vec<u8> {
    let mut chunk_bytes = Vec::new();
    for (id, payload) in chunks {
        chunk_bytes.extend_from_slice(*id);
        chunk_bytes.extend_from_slice(&(payload.len() as u32).to_be_bytes());
        chunk_bytes.extend_from_slice(payload);
        let pad = (4 - (payload.len() % 4)) % 4;
        chunk_bytes.extend(std::iter::repeat_n(0u8, pad));
    }
    let form_size = (4 + chunk_bytes.len()) as u32;
    let mut out = Vec::new();
    out.extend_from_slice(b"FOR1");
    out.extend_from_slice(&form_size.to_be_bytes());
    out.extend_from_slice(b"BEAM");
    out.extend_from_slice(&chunk_bytes);
    out
}

fn build_atom_payload(names: &[&[u8]]) -> Vec<u8> {
    let mut out = Vec::new();
    out.extend_from_slice(&(names.len() as u32).to_be_bytes());
    for name in names {
        out.push(name.len() as u8);
        out.extend_from_slice(name);
    }
    out
}

#[test]
fn empty_truncated_and_invalid_magic_inputs_fail_closed_without_panic() {
    let atoms = AtomTable::with_bootstrap();

    assert!(matches!(
        load_beam_module(&[], &atoms),
        Err(BeamLoadError::Format(BeamError::Truncated { .. }))
    ));

    for prefix in [
        &b"F"[..],
        &b"FOR1"[..],
        &b"FOR1\x00\x00\x00\x10"[..],
        &b"FOR1\x00\x00\x00\x10BEA"[..],
    ] {
        assert!(
            matches!(
                load_beam_module(prefix, &atoms),
                Err(BeamLoadError::Format(BeamError::Truncated { .. }))
            ),
            "truncated header {prefix:?} must return Format(Truncated)"
        );
    }

    assert!(matches!(
        load_beam_module(b"NOTB12345678", &atoms),
        Err(BeamLoadError::Format(BeamError::InvalidMagic))
    ));
    assert!(matches!(
        load_beam_module(b"FOR1\x00\x00\x00\x04NOPE", &atoms),
        Err(BeamLoadError::Format(BeamError::InvalidMagic))
    ));

    // Form size exceeding actual bytes -> BadFormSize
    assert!(matches!(
        load_beam_module(b"FOR1\x00\x00\x01\x00BEAM", &atoms),
        Err(BeamLoadError::Format(BeamError::BadFormSize { .. }))
    ));

    // Non-ASCII chunk ID -> NonAsciiChunkId
    let non_ascii = build_iff_beam(&[(b"\xFF\x00At", &[])]);
    assert!(matches!(
        load_beam_module(&non_ascii, &atoms),
        Err(BeamLoadError::Format(BeamError::NonAsciiChunkId { .. }))
    ));
}

#[test]
fn truncated_real_beam_and_corrupted_code_chunks_return_typed_errors() {
    let atoms = AtomTable::with_bootstrap();
    let real = sample_beam_bytes();

    // Sampled truncation boundaries of a real .beam: each must fail closed
    // without panicking. The sampled lens cover the container header, the
    // first chunk header, mid-payload, and the final byte; exhaustiveness
    // over every prefix length is not claimed.
    for len in [1usize, 4, 8, 11, 12, 20, 64, real.len() / 2, real.len() - 1] {
        let err = load_beam_module(&real[..len], &atoms);
        assert!(
            err.is_err(),
            "truncated prefix len={len} must fail cleanly without panic"
        );
    }

    // Corrupted Code chunk: InstructionSet = 1
    let mut bad_code = Vec::new();
    bad_code.extend_from_slice(&16u32.to_be_bytes()); // SubSize
    bad_code.extend_from_slice(&1u32.to_be_bytes()); // InstructionSet != 0
    bad_code.extend_from_slice(&0u32.to_be_bytes()); // OpcodeMax
    bad_code.extend_from_slice(&0u32.to_be_bytes()); // NumLabels
    bad_code.extend_from_slice(&0u32.to_be_bytes()); // NumFunctions
    let patched_code = replace_chunk_payload(&real, b"Code", &bad_code);
    assert!(matches!(
        load_beam_module(&patched_code, &atoms),
        Err(BeamLoadError::Disasm(_))
    ));

    // An empty Code chunk counts as a missing mandatory chunk (erly-beam-format's
    // executable admission treats an empty required chunk as absent).
    let empty_code = replace_chunk_payload(&real, b"Code", &[]);
    assert!(matches!(
        load_beam_module(&empty_code, &atoms),
        Err(BeamLoadError::Format(BeamError::MandatoryChunkMissing { id })) if &id == b"Code"
    ));

    // Truncated mid-instruction Code chunk -> Disasm error without panic
    let (_, _, code_size) = find_chunk(&real, b"Code");
    assert!(code_size > 24);
    let (_, code_start, _) = find_chunk(&real, b"Code");
    let truncated_code_bytes = &real[code_start..code_start + 22];
    let trunc_code = replace_chunk_payload(&real, b"Code", truncated_code_bytes);
    assert!(
        load_beam_module(&trunc_code, &atoms).is_err(),
        "truncated Code bytecode stream must fail cleanly without panic"
    );

    // Corrupted ExpT / ImpT index tables -> Format(IndexTableMalformed)
    let bad_expt = replace_chunk_payload(&real, b"ExpT", &100u32.to_be_bytes());
    assert!(matches!(
        load_beam_module(&bad_expt, &atoms),
        Err(BeamLoadError::Format(BeamError::IndexTableMalformed))
    ));
    let bad_impt = replace_chunk_payload(&real, b"ImpT", &100u32.to_be_bytes());
    assert!(
        load_beam_module(&bad_impt, &atoms).is_err(),
        "corrupted ImpT must fail cleanly without panic"
    );
}

#[test]
fn corrupted_atu8_and_missing_mandatory_chunks_fail_closed() {
    let atoms = AtomTable::with_bootstrap();

    // Missing mandatory chunks
    let atu8 = build_atom_payload(&[b"mymod"]);
    let missing_code = build_iff_beam(&[(b"AtU8", &atu8)]);
    assert!(matches!(
        load_beam_module(&missing_code, &atoms),
        Err(BeamLoadError::Format(BeamError::MandatoryChunkMissing {
            id
        })) if &id == b"Code"
    ));

    // Malformed AtU8: invalid UTF-8 atom name
    let bad_utf8_atu8 = build_atom_payload(&[b"\xFF\xFE"]);
    let beam_bad_utf8 = build_iff_beam(&[
        (b"AtU8", &bad_utf8_atu8),
        (b"Code", &[]),
        (b"ExpT", &[]),
        (b"ImpT", &[]),
        (b"StrT", &[]),
    ]);
    assert!(matches!(
        load_beam_module(&beam_bad_utf8, &atoms),
        Err(BeamLoadError::Format(BeamError::BadAtomConstruction { .. }))
    ));

    // Malformed AtU8: declared count = 500 with truncated payload
    let mut trunc_atu8 = Vec::new();
    trunc_atu8.extend_from_slice(&500u32.to_be_bytes());
    trunc_atu8.extend_from_slice(&[3, b'f', b'o']);
    let beam_trunc_atu8 = build_iff_beam(&[
        (b"AtU8", &trunc_atu8),
        (b"Code", &[]),
        (b"ExpT", &[]),
        (b"ImpT", &[]),
        (b"StrT", &[]),
    ]);
    assert!(matches!(
        load_beam_module(&beam_trunc_atu8, &atoms),
        Err(BeamLoadError::Format(BeamError::AtomTableMalformed))
    ));

    // Missing both AtU8 and Atom
    let no_atoms = build_iff_beam(&[
        (b"Code", &[]),
        (b"ExpT", &[]),
        (b"ImpT", &[]),
        (b"StrT", &[]),
    ]);
    assert!(matches!(
        load_beam_module(&no_atoms, &atoms),
        Err(BeamLoadError::Format(BeamError::AtomTableMissing))
    ));
}

#[test]
fn line_table_versions_and_corrupted_litt_resilience() {
    let atoms = AtomTable::with_bootstrap();
    let real = sample_beam_bytes();

    // Unknown Line version (v1). This is a DREAM-only assertion: the loader
    // parses and loads the module and discards the line table. Stock OTP
    // 29.1.2 behaves the same way (it loads a Line-v1-patched module without
    // parsing the line contents, treating success as an admitted optional
    // table); that precedent was probed on the pinned runtime, not asserted
    // here.
    let (_, line_start, line_size) = find_chunk(&real, b"Line");
    assert!(line_size >= 20, "real fixture must have Line chunk");
    let mut future_line = real.clone();
    future_line[line_start..line_start + 4].copy_from_slice(&1u32.to_be_bytes());
    let parsed_future = ParsedBeam::parse(&future_line).expect("v1 Line parses cleanly");
    assert!(parsed_future.lines().is_none());
    assert!(
        load_beam_module(&future_line, &atoms).is_ok(),
        "v1 Line should load cleanly without crashing"
    );

    // Malformed Line v0: item count u32::MAX overflows payload -> ParsedBeam::lines errors
    let mut bad_line = real.clone();
    bad_line[line_start + 12..line_start + 16].copy_from_slice(&u32::MAX.to_be_bytes());
    let parsed_bad_line = ParsedBeam::parse(&bad_line).expect("container parses");
    assert!(
        parsed_bad_line
            .lines()
            .expect("Line chunk present")
            .is_err()
    );
    assert!(matches!(
        load_beam_module(&bad_line, &atoms),
        Err(BeamLoadError::Format(_))
    ));

    // Corrupted LitT chunk (truncated / bad zlib / garbage bytes)
    let bad_litt = replace_chunk_payload(&real, b"LitT", &[0, 0, 0, 16, 0xDE, 0xAD, 0xBE, 0xEF]);
    assert!(
        load_beam_module(&bad_litt, &atoms).is_err(),
        "corrupted LitT must return Err without panic"
    );
}

#[test]
fn gzip_wrapped_and_obsolete_latin1_atom_beam_diagnostics() {
    let atoms = AtomTable::with_bootstrap();
    let real = sample_beam_bytes();

    // A malformed gzip stream (valid gzip header followed by raw, uncompressed
    // `.beam` bytes) must fail closed without panicking. Valid gzip wrapping is
    // accepted and is exercised separately below.
    let mut gz = Vec::new();
    gz.write_all(&[0x1f, 0x8b, 0x08, 0x00, 0, 0, 0, 0, 0, 3])
        .unwrap();
    gz.write_all(&real).unwrap();
    assert!(
        load_beam_module(&gz, &atoms).is_err(),
        "raw gzip stream without decompression must return Err, never panic"
    );

    // Obsolete Latin-1 `Atom` chunk (replacing `AtU8` -> `Atom` with classic u8-length payload)
    let parsed = ParsedBeam::parse(&real).unwrap();
    let atom_bytes: Vec<Vec<u8>> = parsed
        .atoms()
        .iter()
        .map(|a| a.as_str().as_bytes().to_vec())
        .collect();
    let atom_refs: Vec<&[u8]> = atom_bytes.iter().map(|v| v.as_slice()).collect();
    let mut chunks = parsed.to_chunks();
    let atu8_chunk = chunks.iter_mut().find(|c| &c.id == b"AtU8").unwrap();
    atu8_chunk.id = *b"Atom";
    atu8_chunk.data = build_atom_payload(&atom_refs);
    let chunk_refs: Vec<(&[u8; 4], &[u8])> =
        chunks.iter().map(|c| (&c.id, c.data.as_slice())).collect();
    let obsolete_beam = build_iff_beam(&chunk_refs);

    // Record parsed encoding for diagnostic verification
    let parsed_obsolete = ParsedBeam::parse(&obsolete_beam).unwrap();
    assert_eq!(
        parsed_obsolete.atom_encoding(),
        erly_beam::AtomEncoding::Latin1Obsolete
    );
    assert!(matches!(
        load_beam_module(&obsolete_beam, &atoms),
        Err(BeamLoadError::ObsoleteAtomTable)
    ));

    // Valid compiler-style gzip-compressed `.beam` loads cleanly via `MultiGzDecoder`.
    let mut enc = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
    enc.write_all(&real).unwrap();
    let valid_gz = enc.finish().unwrap();
    assert!(
        load_beam_module(&valid_gz, &atoms).is_ok(),
        "valid gzip-compressed .beam must load cleanly"
    );
}

/// OTP's LocT parser validates only `label >= 0` (erts/emulator/beam/
/// beam_file.c `parse_export_table`, shared by ExpT and LocT) and resolves
/// local labels only for JIT assembly dumps, so a local entry whose label no
/// `label` instruction defines must not fail the load. DREAM publishes such
/// an entry with the module-wide no-PC sentinel rather than `0`, which is a
/// real first-instruction position.
#[test]
fn dangling_local_label_loads_with_an_explicit_no_pc_entry() {
    let atoms = AtomTable::with_bootstrap();
    let source = sample_beam_bytes();

    let (_, payload_start, size) = find_chunk(&source, b"LocT");
    let mut payload = source[payload_start..payload_start + size].to_vec();
    let count = u32::from_be_bytes(payload[..4].try_into().unwrap());
    assert!(count >= 1, "fixture must carry at least one local entry");
    // Retarget only the first entry's label to one no `label` instruction
    // defines; name, arity, and every other entry stay untouched.
    payload[12..16].copy_from_slice(&NO_FAIL_PC24.to_be_bytes());
    let bytes = replace_chunk_payload(&source, b"LocT", &payload);

    let module = load_beam_module(&bytes, &atoms)
        .expect("a dangling LocT label is load-time valid and must load");
    assert_eq!(module.locals_table[0].label, NO_FAIL_PC24);
    assert_eq!(
        module.locals_table[0].entry_pc, NO_FAIL_PC24,
        "an unresolved local entry must publish the no-PC sentinel, not 0"
    );
    assert!(
        module.locals_table[1..]
            .iter()
            .all(|l| l.entry_pc != NO_FAIL_PC24),
        "resolved local entries keep their real PCs"
    );
}
