//! Writer tests for the internal-format halt-log encoder.
//!
//! Two proof layers:
//!
//! 1. **Round-trip** -- bytes produced by [`encode_halt_log`] parse back
//!    through [`parse_segment`] into the exact item payloads they were built
//!    from, across the small-item, large-item (MD5), and empty-log cases.
//! 2. **Byte-equality against C-BEAM** -- the committed `halt-typical.log`
//!    fixture (produced by OTP `disk_log`) is parsed, its item payloads are
//!    re-framed through [`encode_halt_log`], and the result is asserted
//!    byte-for-byte identical to the original fixture. This pins the writer's
//!    framing to real OTP-produced bytes, not to our own reader's model.

use erly_storage::disk_log::{HaltLogEncoder, SegmentStatus, encode_halt_log, parse_segment};

/// The smallest valid ETF payload of an exact byte length: `<<131,109,
/// Len:32, [Len bytes]>>` (version + BINARY_EXT). Mirrors the helper in
/// `disk_log_unit.rs`; needed for the large-item (>= MIN_MD5_TERM) case.
fn etf_binary_payload(total_len: usize) -> Vec<u8> {
    assert!(total_len >= 6, "ETF binary needs >= 6 bytes of overhead");
    let data_len = total_len - 6;
    let mut buf = Vec::with_capacity(total_len);
    buf.push(131);
    buf.push(109);
    buf.extend_from_slice(&(data_len as u32).to_be_bytes());
    buf.extend(std::iter::repeat_n(0u8, data_len));
    buf
}

/// Collect a segment's raw item payload bytes (the ETF binary per frame),
/// asserting every entry decoded cleanly.
fn item_payloads(bytes: &[u8]) -> Vec<Vec<u8>> {
    let seg = parse_segment(bytes).expect("written bytes parse as a segment");
    seg.entries()
        .map(|r| {
            let e = r.expect("each written entry decodes");
            let start = e.payload_offset as usize;
            let end = start + e.payload_size as usize;
            bytes[start..end].to_vec()
        })
        .collect()
}

#[test]
fn empty_log_is_header_only() {
    let bytes = encode_halt_log(Vec::<Vec<u8>>::new()).expect("items frame");
    // 8-byte file header, no item frames.
    assert_eq!(bytes.len(), 8);
    let seg = parse_segment(&bytes).expect("empty log parses");
    assert_eq!(seg.header().status, SegmentStatus::Closed);
    assert_eq!(seg.entries().count(), 0);
}

#[test]
fn incremental_encoder_matches_batch_encoder() {
    let payloads = [
        erly_etf::encode_with_prefix(&erly_etf::Term::SmallInteger(42)),
        etf_binary_payload(65_528),
    ];
    let expected = encode_halt_log(&payloads).expect("items frame");

    let mut encoder = HaltLogEncoder::new();
    for payload in &payloads {
        encoder.append_item(payload).expect("item frames");
    }

    assert_eq!(encoder.finish(), expected);
}

#[test]
fn small_items_round_trip() {
    // Three small ETF payloads of distinct shapes.
    let payloads: Vec<Vec<u8>> = vec![
        erly_etf::encode_with_prefix(&erly_etf::Term::SmallInteger(42)),
        erly_etf::encode_with_prefix(&erly_etf::Term::Integer(-7)),
        erly_etf::encode_with_prefix(&erly_etf::Term::Tuple(vec![
            erly_etf::Term::SmallInteger(1),
            erly_etf::Term::SmallInteger(2),
        ])),
    ];

    let bytes = encode_halt_log(&payloads).expect("items frame");
    let seg = parse_segment(&bytes).expect("parses");
    assert_eq!(seg.header().status, SegmentStatus::Closed);

    // Every payload round-trips byte-for-byte, no MD5 on small entries.
    let round = item_payloads(&bytes);
    assert_eq!(round, payloads);

    // And the decoded terms match.
    let terms: Vec<_> = seg.entries().map(|r| r.unwrap().term).collect::<Vec<_>>();
    assert_eq!(terms.len(), 3);
    assert_eq!(terms[0], erly_etf::Term::SmallInteger(42));
}

#[test]
fn large_item_carries_md5_and_round_trips() {
    // A payload at exactly MIN_MD5_TERM (65528) triggers the MD5 frame.
    let big = etf_binary_payload(65_528);
    assert_eq!(big.len(), 65_528);

    let bytes = encode_halt_log(vec![big.clone()]).expect("items frame");

    // Frame: 8-byte header + 4 size + 4 magic + 16 md5 + payload.
    assert_eq!(bytes.len(), 8 + 4 + 4 + 16 + big.len());

    // The 16 digest bytes between magic word and payload are pinned to
    // the exact bytes OTP 29.1.2 `disk_log_1:logl/1` writes for a
    // 65,528-byte item (`erlang:md5(<<Size:32>>)`, captured by probe).
    // This holds even when reader and writer agree on a wrong formula,
    // so the byte pin is the OTP control; the round-trip parse below
    // only proves writer and reader agree with each other.
    assert_eq!(
        &bytes[16..32],
        &[
            0x59, 0x87, 0x93, 0x6f, 0x3b, 0x3c, 0x0f, 0xd2, 0x0f, 0xae, 0x23, 0xdb, 0x01, 0x43,
            0x3c, 0xfa,
        ][..],
        "digest bytes must match OTP 29.1.2 disk_log_1:logl/1 for a 65528-byte item \
         (md5(<<Size:32>>))"
    );
    let seg = parse_segment(&bytes).expect("parses");
    let entry = seg.entries().next().expect("one entry").expect("clean");
    assert!(
        entry.stored_md5.is_some(),
        "large entry must carry a stored MD5"
    );
    let round = item_payloads(&bytes);
    assert_eq!(round, vec![big]);
}

#[test]
fn just_below_md5_threshold_has_no_md5() {
    // One byte under the threshold: small frame, no MD5.
    let payload = etf_binary_payload(65_527);
    let bytes = encode_halt_log(vec![payload.clone()]).expect("items frame");
    assert_eq!(bytes.len(), 8 + 4 + 4 + payload.len());
    let seg = parse_segment(&bytes).unwrap();
    let entry = seg.entries().next().unwrap().unwrap();
    assert!(entry.stored_md5.is_none(), "sub-threshold entry has no MD5");
}

/// Byte-equality against the committed C-BEAM `disk_log` halt-log fixture.
///
/// Parse the OTP-produced fixture, re-frame its item payloads through the
/// writer, and assert the bytes are identical. The fixture's status word is
/// `?CLOSED` (a cleanly-closed log), which is exactly what the writer emits,
/// so a clean round trip is byte-for-byte equality with real OTP output.
#[test]
fn reencodes_cbeam_halt_log_byte_for_byte() {
    let original = std::fs::read(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/tests/fixtures/disk_log/halt-typical.log"
    ))
    .expect("fixture readable");

    // Sanity: the fixture is a cleanly-closed internal halt-log.
    let seg = parse_segment(&original).expect("fixture parses");
    assert_eq!(seg.header().status, SegmentStatus::Closed);

    let payloads = item_payloads(&original);
    let reencoded = encode_halt_log(&payloads).expect("items frame");

    assert_eq!(
        reencoded, original,
        "writer must reproduce the C-BEAM halt-log byte-for-byte"
    );
}
