// probe() tests for erly-etf.
//
// ADR 0018: erly-etf::probe is the loosest ETF-family probe -- it returns
// true for any bytes starting with 0x83 followed by a plausible ETF tag byte,
// without inspecting the outermost term shape.
//
// Positive case: the Dbgi chunk from a real compiled BEAM file.
// Positive within family (non-exclusion control): cprof, msacc, and
// boot-script fixtures also probe true here (intentional: the erly-etf
// probe cannot distinguish within the ETF family; the per-crate probes
// carry that responsibility).
// Negative outside family: text data, IFF containers, empty/all-zero bytes.
//
// The within-family non-exclusion is documented behaviour per ADR 0018:
// "this probe cannot distinguish raw ETF from the other ETF-family crates".

use erly_etf::probe;

// ---------------------------------------------------------------------------
// Minimal IFF chunk reader for extracting the Dbgi payload.
// ---------------------------------------------------------------------------

fn find_beam_chunk<'a>(beam: &'a [u8], id: &[u8; 4]) -> Option<&'a [u8]> {
    if beam.len() < 12 {
        return None;
    }
    if &beam[0..4] != b"FOR1" || &beam[8..12] != b"BEAM" {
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
        if &beam[pos..pos + 4] == id.as_ref() {
            return Some(&beam[data_start..data_end]);
        }
        let Some(padded) = data_start.checked_add((chunk_size + 3) & !3) else {
            break;
        };
        pos = padded;
    }
    None
}

const BEAM: &[u8] = include_bytes!("../../../erly-symbols/tests/fixtures/test_simple.beam");

// ---------------------------------------------------------------------------
// Positive case: real ETF bytes from the Dbgi chunk.
// The chunk starts with 0x83 0x50 (version + COMPRESSED tag, decimal 131 80).
// ---------------------------------------------------------------------------

#[test]
fn probe_true_for_dbgi_etf() {
    let dbgi = find_beam_chunk(BEAM, b"Dbgi").expect("Dbgi chunk missing");
    assert!(
        probe(dbgi),
        "probe should return true for a real Dbgi ETF payload (0x83 prefix)"
    );
}

// ---------------------------------------------------------------------------
// Positive case: ETF-family siblings also probe true (by design -- this is
// the loosest probe; the specific probes carry exclusion).
// ---------------------------------------------------------------------------

const CPROF_TYPICAL: &[u8] =
    include_bytes!("../../../erly-trace/tests/fixtures/cprof/typical-analyse-1/cprof.etf");
const MSACC_DATA: &[u8] =
    include_bytes!("../../../erly-trace/tests/fixtures/msacc/typical-data/msacc.etf");
const BOOT_START: &[u8] = include_bytes!("../../../erly-release/tests/fixtures/start.boot");

#[test]
fn probe_true_for_cprof_bytes() {
    // erly-etf probe is family-level only; cprof bytes are valid ETF.
    assert!(
        probe(CPROF_TYPICAL),
        "erly-etf probe should return true for cprof bytes (ETF family)"
    );
}

#[test]
fn probe_true_for_msacc_bytes() {
    assert!(
        probe(MSACC_DATA),
        "erly-etf probe should return true for msacc bytes (ETF family)"
    );
}

#[test]
fn probe_true_for_boot_script_bytes() {
    assert!(
        probe(BOOT_START),
        "erly-etf probe should return true for boot-script bytes (ETF family)"
    );
}

// ---------------------------------------------------------------------------
// Negative cases: non-ETF bytes.
// ---------------------------------------------------------------------------

// Proprietary binary formats added in the ADR 0018 sweep.
const DETS_BYTES: &[u8] =
    include_bytes!("../../../erly-storage/tests/fixtures/dets/set-typical.dets");
const DISK_LOG_BYTES: &[u8] =
    include_bytes!("../../../erly-storage/tests/fixtures/disk_log/halt-typical.log");
const GLEAM_BYTES: &[u8] =
    include_bytes!("../../../erly-syntax/tests/fixtures/gleam_external.cache");

#[test]
fn probe_false_for_dets() {
    assert!(!probe(DETS_BYTES));
}

#[test]
fn probe_false_for_disk_log() {
    assert!(!probe(DISK_LOG_BYTES));
}

#[test]
fn probe_false_for_gleam_cache() {
    assert!(!probe(GLEAM_BYTES));
}

#[test]
fn probe_false_for_crash_dump_header() {
    assert!(!probe(b"=erl_crash_dump:\n"));
}

#[test]
fn probe_false_for_iff_beam_container() {
    // FOR1....BEAM -- IFF container, not ETF.
    let mut iff = b"FOR1\x00\x00\x00\x00BEAM".to_vec();
    iff.extend_from_slice(&[0u8; 20]);
    assert!(!probe(&iff));
}

#[test]
fn probe_false_for_empty_bytes() {
    assert!(!probe(b""));
}

#[test]
fn probe_false_for_all_zeros() {
    assert!(!probe(&[0u8; 32]));
}

#[test]
fn probe_false_for_single_byte() {
    assert!(!probe(&[0x83]));
}

#[test]
fn probe_false_for_wrong_version_byte() {
    // Same tag byte (104 = SMALL_TUPLE_EXT) but wrong version prefix.
    assert!(!probe(&[0x84, 104, 2]));
}

#[test]
fn probe_false_for_op_framed_binary() {
    // Op-framed format (fprof / trace-events): first byte 0x00 (Op), then size.
    let mut buf = vec![0x00u8, 0x00, 0x00, 0x00, 0x07, 0x83, 104, 2];
    buf.extend_from_slice(&[0u8; 8]);
    assert!(!probe(&buf));
}
