//! Unit tests for erly-epmd.
//!
//! All encode tests verify against hand-constructed canonical byte vectors
//! derived directly from the OTP wire-format references. All decode tests
//! construct byte buffers that match the daemon's emission shapes and assert
//! structural equality on the parsed values.
//!
//! Round-trip property tests live in `tests/proptest_round_trip.rs`
//! (512 cases per response type). The OTP-daemon oracle (ADR 0008) lives in
//! `tests/epmd_oracle.rs`.

use erly_epmd::{
    EpmdError, KillResponse, NameLimitKind, NamesEntry, NamesResponse, NodeRegistration, NodeType,
    OUR_DIST_HIGH, OUR_DIST_LOW, PortResponse, Protocol, RegisterRequest, best_version,
    decode_kill_response, decode_names_response, decode_port_response, decode_register_response,
    encode_kill, encode_names, encode_port_please, encode_register,
};

// ---------------------------------------------------------------------------
// Encode: ALIVE2_REQ
// ---------------------------------------------------------------------------

#[test]
fn encode_register_default() {
    // RegisterRequest::new("foo", 5555) with all defaults:
    //   node_type=Normal(77), protocol=TcpIpv4(0), highvsn=6, lowvsn=6, extra=[]
    //
    // body_len = 1(tag) + 2(port) + 1(type) + 1(proto) + 2(hi) + 2(lo)
    //           + 2(nlen) + 3(name) + 2(elen) + 0(extra) = 16 = 0x0010
    // Frame: [0x00, 0x10, 120, 0x15, 0xB3, 77, 0, 0, 6, 0, 6, 0, 3, b'f', b'o', b'o', 0, 0]
    let req = RegisterRequest::new("foo", 5555);
    let frame = encode_register(&req).expect("should succeed");

    #[rustfmt::skip]
    let expected: &[u8] = &[
        0x00, 0x10,         // length prefix = 16
        120,                // ALIVE2_REQ tag
        0x15, 0xB3,         // port 5555
        77,                 // NodeType::Normal = 'M'
        0,                  // Protocol::TcpIpv4
        0x00, 0x06,         // highest_version = 6
        0x00, 0x06,         // lowest_version = 6
        0x00, 0x03,         // nlen = 3
        b'f', b'o', b'o',   // name
        0x00, 0x00,         // elen = 0
                            // (no extra bytes)
    ];
    assert_eq!(frame, expected, "ALIVE2_REQ frame mismatch");
}

#[test]
fn encode_register_with_extra() {
    // Struct-literal path: extra = [0xDE, 0xAD].
    // body_len = 1+2+1+1+2+2+2+3+2+2 = 18 = 0x0012
    let req = RegisterRequest {
        name: "foo".to_owned(),
        port: 5555,
        node_type: NodeType::Normal,
        protocol: Protocol::TcpIpv4,
        highest_version: 6,
        lowest_version: 6,
        extra: vec![0xDE, 0xAD],
    };
    let frame = encode_register(&req).expect("should succeed");

    #[rustfmt::skip]
    let expected: &[u8] = &[
        0x00, 0x12,
        120,
        0x15, 0xB3,
        77, 0,
        0x00, 0x06,
        0x00, 0x06,
        0x00, 0x03,
        b'f', b'o', b'o',
        0x00, 0x02,
        0xDE, 0xAD,
    ];
    assert_eq!(frame, expected);
}

#[test]
fn encode_register_hidden_node() {
    // NodeType::Hidden = 72 = 'H'. Verify the byte at offset 4 (0-based) is 72.
    let req = RegisterRequest {
        name: "foo".to_owned(),
        port: 5555,
        node_type: NodeType::Hidden,
        protocol: Protocol::TcpIpv4,
        highest_version: 6,
        lowest_version: 6,
        extra: vec![],
    };
    let frame = encode_register(&req).expect("should succeed");
    // Byte layout: [len0, len1, tag, port_hi, port_lo, nodetype, ...]
    //              index:  0     1    2    3       4       5
    assert_eq!(
        frame[5], 72,
        "NodeType::Hidden wire value should be 72 ('H')"
    );
}

#[test]
fn encode_register_custom_versions() {
    // Lock the offsets of `highest_version` and `lowest_version` by
    // setting them to non-default values and asserting the bytes at the
    // expected positions.
    let req = RegisterRequest {
        name: "n".to_owned(),
        port: 1,
        node_type: NodeType::Normal,
        protocol: Protocol::TcpIpv4,
        highest_version: 7,
        lowest_version: 5,
        extra: vec![],
    };
    let frame = encode_register(&req).expect("should succeed");
    // Frame: [len0, len1, tag, port_hi, port_lo, nodetype, proto,
    //         highvsn_hi, highvsn_lo, lowvsn_hi, lowvsn_lo, ...]
    //  index:   0    1    2     3        4         5         6
    //                                                 7    8     9    10
    assert_eq!(frame[7], 0x00, "highest_version high byte");
    assert_eq!(frame[8], 0x07, "highest_version low byte");
    assert_eq!(frame[9], 0x00, "lowest_version high byte");
    assert_eq!(frame[10], 0x05, "lowest_version low byte");
}

#[test]
fn encode_register_rejects_extra_beyond_maxsymlen() {
    // Extra bytes are independently capped at MAXSYMLEN. With both name and
    // extra bounded to 1020 bytes, the register body always fits in u16.
    let req = RegisterRequest {
        name: "a".repeat(255),
        port: 1,
        node_type: NodeType::Normal,
        protocol: Protocol::TcpIpv4,
        highest_version: 6,
        lowest_version: 6,
        extra: vec![0u8; 65268],
    };
    let err = encode_register(&req).expect_err("should reject oversized extra");
    match err {
        EpmdError::ExtraLengthExceeded { len, max } => {
            assert_eq!(len, 65268);
            assert_eq!(max, 1020);
        }
        other => panic!("expected ExtraLengthExceeded, got {other:?}"),
    }
}

#[test]
fn encode_register_rejects_empty_name() {
    // Empty names are rejected by the daemon (epmd_srv.c:771-775); reject at
    // encode time so a bad input never reaches the wire.
    let req = RegisterRequest::new(String::new(), 5555);
    let err = encode_register(&req).expect_err("empty name should be rejected");
    assert!(
        matches!(err, EpmdError::EmptyNodeName),
        "expected EmptyNodeName, got {err:?}"
    );
}

#[test]
fn encode_register_rejects_long_name_bytes() {
    // OTP's MAXSYMLEN byte cap is 255 * 4 = 1020 bytes. A 1021-byte name
    // (all ASCII) exceeds the byte cap.
    let long_name = "a".repeat(1021);
    let req = RegisterRequest::new(long_name, 5555);
    let err = encode_register(&req).expect_err("1021-byte name should be rejected");
    assert!(
        matches!(
            err,
            EpmdError::NameLengthExceeded {
                kind: NameLimitKind::Bytes,
                len: 1021,
                max: 1020
            }
        ),
        "expected NameLengthExceeded{{kind:Bytes, len:1021, max:1020}}, got {err:?}"
    );
}

#[test]
fn encode_register_rejects_long_name_chars() {
    // 256 CJK characters: each is 3 bytes, so byte length = 768 (under 1020)
    // but character count = 256 (over 255). Must be rejected on the char cap.
    // U+4E00 = first CJK unified ideograph, UTF-8: 0xE4 0xB8 0x80 (3 bytes).
    let cjk_name = "\u{4E00}".repeat(256);
    assert_eq!(cjk_name.len(), 768, "fixture: 256 * 3 bytes");
    assert_eq!(cjk_name.chars().count(), 256, "fixture: 256 code points");
    let req = RegisterRequest::new(cjk_name, 5555);
    let err = encode_register(&req).expect_err("256-char CJK name should be rejected");
    assert!(
        matches!(
            err,
            EpmdError::NameLengthExceeded {
                kind: NameLimitKind::Chars,
                len: 256,
                max: 255
            }
        ),
        "expected NameLengthExceeded{{kind:Chars, len:256, max:255}}, got {err:?}"
    );
}

#[test]
fn encode_register_accepts_multibyte_name_in_range() {
    // 10 CJK characters: 10 code points (< 255), 30 bytes (< 1020).
    // Must be accepted by both caps.
    let cjk_name = "\u{4E00}".repeat(10);
    let req = RegisterRequest::new(cjk_name, 5555);
    encode_register(&req).expect("10-char CJK name should be accepted");
}

#[test]
fn encode_port_please_rejects_empty_name() {
    let err = encode_port_please("").expect_err("empty name should be rejected");
    assert!(
        matches!(err, EpmdError::EmptyNodeName),
        "expected EmptyNodeName, got {err:?}"
    );
}

#[test]
fn encode_register_rejects_nul_name() {
    let req = RegisterRequest::new("foo\0bar".to_owned(), 5555);
    let err = encode_register(&req).expect_err("name with NUL should be rejected");
    assert!(
        matches!(err, EpmdError::NameContainsNul { position: 3 }),
        "expected NameContainsNul{{position:3}}, got {err:?}"
    );
}

// ---------------------------------------------------------------------------
// Encode: PORT_PLEASE2_REQ
// ---------------------------------------------------------------------------

#[test]
fn encode_port_please_short_name() {
    // "foo" -> length = 1(tag) + 3(name) = 4 = 0x0004
    let frame = encode_port_please("foo").expect("should succeed");
    let expected: &[u8] = &[0x00, 0x04, 122, b'f', b'o', b'o'];
    assert_eq!(frame, expected);
}

#[test]
fn encode_port_please_long_name() {
    // 200-byte name. Length prefix covers tag(1) + 200 = 201 = 0x00C9.
    let name = "b".repeat(200);
    let frame = encode_port_please(&name).expect("should succeed");
    assert_eq!(frame.len(), 2 + 1 + 200);
    assert_eq!(&frame[..2], &[0x00, 201], "length prefix should be 201");
    assert_eq!(frame[2], 122, "PORT_PLEASE2_REQ tag");
    assert!(
        frame[3..].iter().all(|&b| b == b'b'),
        "name bytes should all be b'b'"
    );
}

#[test]
fn encode_port_please_rejects_long_name() {
    // 1021 ASCII bytes exceeds the 1020-byte cap.
    let long_name = "x".repeat(1021);
    let err = encode_port_please(&long_name).expect_err("1021-byte name should be rejected");
    assert!(
        matches!(
            err,
            EpmdError::NameLengthExceeded {
                kind: NameLimitKind::Bytes,
                len: 1021,
                max: 1020
            }
        ),
        "expected NameLengthExceeded{{kind:Bytes, len:1021, max:1020}}, got {err:?}"
    );
}

#[test]
fn encode_port_please_rejects_nul_name() {
    let err = encode_port_please("no\0de").expect_err("name with NUL should be rejected");
    assert!(
        matches!(err, EpmdError::NameContainsNul { position: 2 }),
        "expected NameContainsNul{{position:2}}, got {err:?}"
    );
}

// ---------------------------------------------------------------------------
// Encode: NAMES_REQ
// ---------------------------------------------------------------------------

#[test]
fn encode_names_frame() {
    // [0x00, 0x01, 0x6E] -- length=1, tag='n'(110=0x6E)
    let frame = encode_names();
    assert_eq!(frame, &[0x00, 0x01, 0x6E]);
}

// ---------------------------------------------------------------------------
// Encode: KILL_REQ
// ---------------------------------------------------------------------------

#[test]
fn encode_kill_frame() {
    // [0x00, 0x01, 0x6B] -- length=1, tag='k'(107=0x6B)
    let frame = encode_kill();
    assert_eq!(frame, &[0x00, 0x01, 0x6B]);
}

// ---------------------------------------------------------------------------
// Decode: ALIVE2_X_RESP (tag 118) and ALIVE2_RESP (tag 121)
// ---------------------------------------------------------------------------

#[test]
fn decode_register_response_x_resp_accepted() {
    // [118, 0, 0, 0, 0, 5]: tag=118, result=0, creation=5
    let buf: &[u8] = &[118, 0, 0, 0, 0, 5];
    let resp = decode_register_response(buf).expect("should decode");
    assert!(resp.accepted(), "result=0 should be accepted");
    assert_eq!(resp.raw_result, 0);
    assert_eq!(resp.creation, 5);
}

#[test]
fn decode_register_response_x_resp_rejected() {
    // [118, 1, 0, 0, 0, 99]: result=1, creation=99 (daemon sets 99 on reject)
    // Reference: epmd_srv.c:819 -- creation = node ? get_creation(node) : 99
    let buf: &[u8] = &[118, 1, 0, 0, 0, 99];
    let resp = decode_register_response(buf).expect("should decode");
    assert!(!resp.accepted(), "result=1 should not be accepted");
    assert_eq!(resp.raw_result, 1);
    assert_eq!(resp.creation, 99);
}

#[test]
fn decode_register_response_legacy_resp() {
    // [121, 0, 0, 7]: tag=121 (legacy), result=0, creation=7 (u16 widened to u32)
    let buf: &[u8] = &[121, 0, 0, 7];
    let resp = decode_register_response(buf).expect("should decode");
    assert!(resp.accepted(), "legacy result=0 should be accepted");
    assert_eq!(resp.raw_result, 0);
    assert_eq!(resp.creation, 7);
}

#[test]
fn decode_register_response_truncated() {
    // Single byte is not enough to determine tag + result.
    let buf: &[u8] = &[118];
    let err = decode_register_response(buf).expect_err("should be truncated");
    assert!(
        matches!(err, EpmdError::Truncated { needed: 2, got: 1 }),
        "expected Truncated{{needed:2, got:1}}, got {err:?}"
    );
}

#[test]
fn decode_register_response_bad_tag() {
    // Tag 120 ('x') is the request tag, not a valid response tag.
    let buf: &[u8] = &[120, 0, 0, 0, 0, 0];
    let err = decode_register_response(buf).expect_err("should reject bad tag");
    assert!(
        matches!(
            err,
            EpmdError::BadResponseTag {
                expected: &[118, 121],
                got: 120
            }
        ),
        "expected BadResponseTag{{expected:[118,121], got:120}}, got {err:?}"
    );
}

// ---------------------------------------------------------------------------
// Decode: PORT2_RESP (tag 119)
// ---------------------------------------------------------------------------

#[test]
fn decode_port_response_found() {
    // Hand-construct a PORT2_RESP for node "foo" at port 5555:
    //   [tag=119][result=0][port=5555:u16][type=77][proto=0]
    //   [hi=6:u16][lo=6:u16][nlen=3:u16][b'f',b'o',b'o'][elen=0:u16]
    #[rustfmt::skip]
    let buf: &[u8] = &[
        119,                // TAG_PORT2_RESP
        0,                  // result = 0 (found)
        0x15, 0xB3,         // port = 5555
        77,                 // NodeType::Normal
        0,                  // Protocol::TcpIpv4
        0x00, 0x06,         // highest_version = 6
        0x00, 0x06,         // lowest_version = 6
        0x00, 0x03,         // nlen = 3
        b'f', b'o', b'o',   // name = "foo"
        0x00, 0x00,         // elen = 0
    ];
    let resp = decode_port_response(buf).expect("should decode");
    assert_eq!(
        resp,
        PortResponse::Found(NodeRegistration {
            port: 5555,
            node_type: NodeType::Normal,
            protocol: Protocol::TcpIpv4,
            highest_version: 6,
            lowest_version: 6,
            name: "foo".to_owned(),
            extra: vec![],
        })
    );
}

#[test]
fn decode_port_response_found_with_extra() {
    // Same as above but with 2 extra bytes [0xCA, 0xFE].
    #[rustfmt::skip]
    let buf: &[u8] = &[
        119, 0,
        0x15, 0xB3,
        77, 0,
        0x00, 0x06,
        0x00, 0x06,
        0x00, 0x03,
        b'f', b'o', b'o',
        0x00, 0x02,
        0xCA, 0xFE,
    ];
    let resp = decode_port_response(buf).expect("should decode with extra");
    assert_eq!(
        resp,
        PortResponse::Found(NodeRegistration {
            port: 5555,
            node_type: NodeType::Normal,
            protocol: Protocol::TcpIpv4,
            highest_version: 6,
            lowest_version: 6,
            name: "foo".to_owned(),
            extra: vec![0xCA, 0xFE],
        })
    );
}

#[test]
fn decode_port_response_not_found() {
    // [119, 1]: result=1, daemon emits exactly 2 bytes on error.
    let buf: &[u8] = &[119, 1];
    let resp = decode_port_response(buf).expect("should decode");
    assert_eq!(resp, PortResponse::NotFound { result: 1 });
}

#[test]
fn decode_port_response_bad_utf8() {
    // Construct a frame with an invalid UTF-8 sequence in the name field.
    // Use an overlong/invalid sequence [0xFF, 0xFE] as the 2-byte "name".
    #[rustfmt::skip]
    let buf: &[u8] = &[
        119, 0,
        0x00, 0x64,         // port = 100
        77, 0,
        0x00, 0x06,
        0x00, 0x06,
        0x00, 0x02,         // nlen = 2
        0xFF, 0xFE,         // invalid UTF-8
        0x00, 0x00,
    ];
    let err = decode_port_response(buf).expect_err("bad UTF-8 should fail");
    assert!(
        matches!(err, EpmdError::BadUtf8InResponse { .. }),
        "expected BadUtf8InResponse, got {err:?}"
    );
}

#[test]
fn decode_port_response_unknown_node_type() {
    // nodetype byte = 99, which is neither Normal(77) nor Hidden(72).
    #[rustfmt::skip]
    let buf: &[u8] = &[
        119, 0,
        0x15, 0xB3,
        99,                 // unknown nodetype
        0,
        0x00, 0x06,
        0x00, 0x06,
        0x00, 0x03,
        b'f', b'o', b'o',
        0x00, 0x00,
    ];
    let err = decode_port_response(buf).expect_err("unknown nodetype should fail");
    assert!(
        matches!(err, EpmdError::UnknownNodeType { value: 99 }),
        "expected UnknownNodeType{{value:99}}, got {err:?}"
    );
}

#[test]
fn decode_port_response_unknown_protocol() {
    // protocol byte = 5, which is not TcpIpv4(0).
    #[rustfmt::skip]
    let buf: &[u8] = &[
        119, 0,
        0x15, 0xB3,
        77,                 // NodeType::Normal
        5,                  // unknown protocol
        0x00, 0x06,
        0x00, 0x06,
        0x00, 0x03,
        b'f', b'o', b'o',
        0x00, 0x00,
    ];
    let err = decode_port_response(buf).expect_err("unknown protocol should fail");
    assert!(
        matches!(err, EpmdError::UnknownProtocol { value: 5 }),
        "expected UnknownProtocol{{value:5}}, got {err:?}"
    );
}

#[test]
fn decode_port_response_truncated_mid_name() {
    // Header claims nlen=10 but the buffer ends after 5 name bytes.
    // The extra-len field is missing entirely, so the bound check at
    // `name_end + 2` should fire.
    #[rustfmt::skip]
    let buf: &[u8] = &[
        119, 0,
        0x15, 0xB3,
        77, 0,
        0x00, 0x06, 0x00, 0x06,
        0x00, 0x0A,         // nlen = 10
        b'f', b'o', b'o', b'b', b'a',
        // missing 5 more name bytes + elen + extra
    ];
    let err = decode_port_response(buf).expect_err("truncated mid-name should fail");
    match err {
        EpmdError::Truncated { needed, got } => {
            // name_end = 12 + 10 = 22; expected at least name_end + 2 = 24.
            assert_eq!(needed, 24);
            assert_eq!(got, buf.len());
        }
        other => panic!("expected Truncated, got {other:?}"),
    }
}

// ---------------------------------------------------------------------------
// Decode: NAMES_RESP
// ---------------------------------------------------------------------------

#[test]
fn decode_names_response_empty_cluster() {
    // Only the 4-byte EPMD port (4369 = 0x1111); no node lines.
    let buf: &[u8] = &[0x00, 0x00, 0x11, 0x11];
    let resp = decode_names_response(buf).expect("should decode");
    assert_eq!(
        resp,
        NamesResponse {
            epmd_port: 0x1111,
            entries: vec![],
        }
    );
}

#[test]
fn decode_names_response_single_node() {
    // epmd_port = 4369 (0x1111) + one line "name foo at port 5555\n"
    let mut buf = vec![0x00, 0x00, 0x11, 0x11];
    buf.extend_from_slice(b"name foo at port 5555\n");
    let resp = decode_names_response(&buf).expect("should decode");
    assert_eq!(
        resp,
        NamesResponse {
            epmd_port: 0x1111,
            entries: vec![NamesEntry {
                name: "foo".to_owned(),
                port: 5555,
            }],
        }
    );
}

#[test]
fn decode_names_response_multi_node() {
    // Three registered nodes with different port numbers.
    let mut buf = vec![0x00, 0x00, 0x11, 0x11];
    buf.extend_from_slice(
        b"name alpha at port 5001\nname beta at port 5002\nname gamma at port 5003\n",
    );
    let resp = decode_names_response(&buf).expect("should decode");
    assert_eq!(resp.epmd_port, 0x1111);
    assert_eq!(resp.entries.len(), 3);
    assert_eq!(
        resp.entries[0],
        NamesEntry {
            name: "alpha".to_owned(),
            port: 5001
        }
    );
    assert_eq!(
        resp.entries[1],
        NamesEntry {
            name: "beta".to_owned(),
            port: 5002
        }
    );
    assert_eq!(
        resp.entries[2],
        NamesEntry {
            name: "gamma".to_owned(),
            port: 5003
        }
    );
}

#[test]
fn decode_names_response_malformed_line() {
    // A line that doesn't match the "name <Name> at port <Port>" pattern.
    let mut buf = vec![0x00, 0x00, 0x11, 0x11];
    buf.extend_from_slice(b"this is not a valid line\n");
    let err = decode_names_response(&buf).expect_err("malformed line should fail");
    assert!(
        matches!(err, EpmdError::MalformedNamesLine { .. }),
        "expected MalformedNamesLine, got {err:?}"
    );
}

#[test]
fn decode_names_response_truncated() {
    // Only 3 bytes; need at least 4 for the EPMD port.
    let buf: &[u8] = &[0x00, 0x00, 0x00];
    let err = decode_names_response(buf).expect_err("should be truncated");
    assert!(
        matches!(err, EpmdError::Truncated { needed: 4, got: 3 }),
        "expected Truncated{{needed:4, got:3}}, got {err:?}"
    );
}

// ---------------------------------------------------------------------------
// Decode: KILL response
// ---------------------------------------------------------------------------

#[test]
fn decode_kill_response_ok() {
    let resp = decode_kill_response(b"OK").expect("should decode");
    assert_eq!(resp, KillResponse::Ok);
}

#[test]
fn decode_kill_response_refused() {
    let resp = decode_kill_response(b"NO").expect("should decode");
    assert_eq!(resp, KillResponse::Refused);
}

#[test]
fn decode_kill_response_unknown() {
    let err = decode_kill_response(b"AB").expect_err("unknown reply should fail");
    assert!(
        matches!(
            err,
            EpmdError::KillResponseUnknown {
                bytes: [0x41, 0x42]
            }
        ),
        "expected KillResponseUnknown{{bytes:[0x41,0x42]}}, got {err:?}"
    );
}

#[test]
fn decode_kill_response_truncated() {
    let err = decode_kill_response(b"X").expect_err("single byte should be truncated");
    assert!(
        matches!(err, EpmdError::Truncated { needed: 2, got: 1 }),
        "expected Truncated{{needed:2, got:1}}, got {err:?}"
    );
}

// ---------------------------------------------------------------------------
// Trailing-bytes rejection
// ---------------------------------------------------------------------------

#[test]
fn decode_register_response_trailing_bytes_x_resp() {
    // Valid ALIVE2_X_RESP (6 bytes) with one extra trailing byte.
    let buf: &[u8] = &[118, 0, 0, 0, 0, 5, 0xFF];
    let err = decode_register_response(buf).expect_err("trailing byte should be rejected");
    assert!(
        matches!(
            err,
            EpmdError::TrailingBytes {
                decoder: "ALIVE2_X_RESP",
                expected: 6,
                actual: 7
            }
        ),
        "expected TrailingBytes{{decoder:ALIVE2_X_RESP, expected:6, actual:7}}, got {err:?}"
    );
}

#[test]
fn decode_register_response_trailing_bytes_legacy() {
    // Valid ALIVE2_RESP (4 bytes) with one extra trailing byte.
    let buf: &[u8] = &[121, 0, 0, 7, 0xFF];
    let err = decode_register_response(buf).expect_err("trailing byte should be rejected");
    assert!(
        matches!(
            err,
            EpmdError::TrailingBytes {
                decoder: "ALIVE2_RESP",
                expected: 4,
                actual: 5
            }
        ),
        "expected TrailingBytes{{decoder:ALIVE2_RESP, expected:4, actual:5}}, got {err:?}"
    );
}

#[test]
fn decode_port_response_trailing_bytes_found() {
    // Valid PORT2_RESP "found" frame with one extra trailing byte.
    #[rustfmt::skip]
    let mut buf: Vec<u8> = vec![
        119, 0,
        0x15, 0xB3,
        77, 0,
        0x00, 0x06,
        0x00, 0x06,
        0x00, 0x03,
        b'f', b'o', b'o',
        0x00, 0x00,
    ];
    buf.push(0xFF);
    let err = decode_port_response(&buf).expect_err("trailing byte should be rejected");
    assert!(
        matches!(
            err,
            EpmdError::TrailingBytes {
                decoder: "PORT2_RESP",
                ..
            }
        ),
        "expected TrailingBytes for PORT2_RESP, got {err:?}"
    );
}

#[test]
fn decode_port_response_trailing_bytes_not_found() {
    // PORT2_RESP not-found is exactly [tag, result>0]; extra bytes rejected.
    let buf: &[u8] = &[119, 1, 0xFF];
    let err = decode_port_response(buf).expect_err("trailing byte in not-found should be rejected");
    assert!(
        matches!(
            err,
            EpmdError::TrailingBytes {
                decoder: "PORT2_RESP",
                expected: 2,
                actual: 3
            }
        ),
        "expected TrailingBytes{{decoder:PORT2_RESP, expected:2, actual:3}}, got {err:?}"
    );
}

#[test]
fn decode_kill_response_trailing_bytes() {
    // Valid "OK" with one extra byte.
    let buf: &[u8] = b"OK\xFF";
    let err = decode_kill_response(buf).expect_err("trailing byte should be rejected");
    assert!(
        matches!(
            err,
            EpmdError::TrailingBytes {
                decoder: "KILL_RESP",
                expected: 2,
                actual: 3
            }
        ),
        "expected TrailingBytes{{decoder:KILL_RESP, expected:2, actual:3}}, got {err:?}"
    );
}

// ---------------------------------------------------------------------------
// PORT_PLEASE2_REQ effective char cap is 254, not 255
// ---------------------------------------------------------------------------

#[test]
fn encode_port_please_rejects_255_char_name() {
    // epmd_srv.c PORT2_REQ handler calls verify_utf8(name, bsize, 0) passing
    // bsize which still counts the tag byte (name = &buf[1] but bsize is the
    // full frame body size). verify_utf8 returns nsz = namelen + 1 because of
    // the extra tag byte, and the check `255 < nsz` rejects at 255 chars
    // (effective cap 254). encode_port_please mirrors that cap directly
    // (validate_name with a 254-char limit, distinct from encode_register's
    // 255-char registration cap) and rejects at encode time with the typed
    // NameLengthExceeded error.
    let name_255 = "a".repeat(255);
    assert_eq!(name_255.chars().count(), 255);
    let err = encode_port_please(&name_255)
        .expect_err("255-char name should be rejected for PORT_PLEASE2_REQ (daemon cap is 254)");
    assert!(
        matches!(
            err,
            EpmdError::NameLengthExceeded {
                kind: NameLimitKind::Chars,
                len: 255,
                max: 254
            }
        ),
        "expected NameLengthExceeded{{kind:Chars, len:255, max:254}}, got {err:?}"
    );
}

#[test]
fn encode_port_please_accepts_254_char_name() {
    // 254 chars is the effective daemon cap for PORT_PLEASE2_REQ; must succeed.
    let name_254 = "a".repeat(254);
    assert_eq!(name_254.chars().count(), 254);
    encode_port_please(&name_254).expect("254-char name should be accepted for PORT_PLEASE2_REQ");
}

#[test]
fn encode_register_accepts_255_char_name() {
    // ALIVE2_REQ passes exact namelen (no tag byte) to verify_utf8; its cap
    // is correctly 255. A 255-char name must still succeed for encode_register.
    let name_255 = "a".repeat(255);
    assert_eq!(name_255.chars().count(), 255);
    let req = RegisterRequest::new(name_255, 5555);
    encode_register(&req).expect("255-char name should be accepted for ALIVE2_REQ");
}

// ---------------------------------------------------------------------------
// extra field is validated against MAXSYMLEN in encode_register
// ---------------------------------------------------------------------------

#[test]
fn encode_register_rejects_oversized_extra() {
    // epmd_srv.c node_reg2 rejects extralen > MAXSYMLEN (1020 bytes).
    // An extra of 1021 bytes must be rejected at encode time so the daemon
    // never sees it and returns an opaque rejection.
    let req = RegisterRequest {
        name: "foo".to_owned(),
        port: 5555,
        node_type: NodeType::Normal,
        protocol: Protocol::TcpIpv4,
        highest_version: 6,
        lowest_version: 6,
        extra: vec![0u8; 1021],
    };
    let err = encode_register(&req).expect_err("extra of 1021 bytes should be rejected");
    assert!(
        matches!(
            err,
            EpmdError::ExtraLengthExceeded {
                len: 1021,
                max: 1020
            }
        ),
        "expected ExtraLengthExceeded{{len:1021, max:1020}}, got {err:?}"
    );
}

#[test]
fn encode_register_accepts_max_extra() {
    // 1020 bytes is the MAXSYMLEN ceiling; must be accepted.
    let req = RegisterRequest {
        name: "foo".to_owned(),
        port: 5555,
        node_type: NodeType::Normal,
        protocol: Protocol::TcpIpv4,
        highest_version: 6,
        lowest_version: 6,
        extra: vec![0u8; 1020],
    };
    encode_register(&req).expect("extra of 1020 bytes should be accepted");
}

// ---------------------------------------------------------------------------
// Missing decode tests (port bad-tag, names bad-utf8)
// ---------------------------------------------------------------------------

#[test]
fn decode_port_response_bad_tag() {
    // Tag 122 ('z') is the PORT_PLEASE2_REQ tag, not a valid response tag.
    let buf: &[u8] = &[
        122, 0, 0x15, 0xB3, 77, 0, 0x00, 0x06, 0x00, 0x06, 0x00, 0x03,
    ];
    let err = decode_port_response(buf).expect_err("bad tag should be rejected");
    assert!(
        matches!(
            err,
            EpmdError::BadResponseTag {
                expected: &[119],
                got: 122
            }
        ),
        "expected BadResponseTag{{expected:[119], got:122}}, got {err:?}"
    );
}

#[test]
fn decode_names_response_bad_utf8() {
    // 4-byte EPMD port followed by a complete line with invalid UTF-8.
    let mut buf: Vec<u8> = vec![0x00, 0x00, 0x11, 0x11];
    buf.extend_from_slice(&[0xFF, 0xFE, 0x80, b'\n']);
    let err = decode_names_response(&buf).expect_err("bad UTF-8 should fail");
    assert!(
        matches!(err, EpmdError::BadUtf8InResponse { .. }),
        "expected BadUtf8InResponse, got {err:?}"
    );
}

// ---------------------------------------------------------------------------
// best_version: OTP erl_epmd.erl:617-629 algorithm
// ---------------------------------------------------------------------------

/// Full overlap at the current version (6/6): negotiated version is 6.
/// Covers the common OTP 23+ case where both sides speak exactly version 6.
#[test]
fn best_version_full_overlap_at_6() {
    assert_eq!(best_version(6, 6), 6);
}

/// Peer supports a wider range that includes ours (e.g. low=5, high=7).
/// Negotiated result is min(OUR_HIGH, their_high) = min(6, 7) = 6.
#[test]
fn best_version_peer_range_wider_than_ours() {
    assert_eq!(best_version(5, 7), OUR_DIST_HIGH);
}

/// Peer high is exactly our low: ranges touch at one point (6/6 for us;
/// peer is 4..=6). Negotiated result is min(6, 6) = 6.
#[test]
fn best_version_ranges_touch_at_our_low() {
    // their_low=4, their_high=6: touching at OUR_DIST_LOW (6).
    assert_eq!(best_version(4, OUR_DIST_LOW), OUR_DIST_LOW);
}

/// No overlap: peer only speaks 4-5, we speak 6 only.
/// Reference: select_best_version/4 clause `L2 > H1 -> 0`.
#[test]
fn best_version_no_overlap_peer_below_us() {
    assert_eq!(best_version(4, 5), 0);
}

/// No overlap: peer only speaks 7+, we speak up to OUR_DIST_HIGH (6).
/// Reference: select_best_version/4 clause `L1 > H2 -> 0`.
#[test]
fn best_version_no_overlap_peer_above_us() {
    assert_eq!(best_version(7, 9), 0);
}

/// Boundary: peer low equals our high and peer high is above ours.
/// Ranges overlap at exactly OUR_DIST_HIGH; result is OUR_DIST_HIGH.
#[test]
fn best_version_peer_low_equals_our_high() {
    assert_eq!(
        best_version(OUR_DIST_HIGH, OUR_DIST_HIGH + 1),
        OUR_DIST_HIGH
    );
}

/// OUR_DIST_LOW and OUR_DIST_HIGH constants match the OTP dist.hrl values
/// (ERL_DIST_VER_6 = 6 for both, as of the pinned OTP version).
#[test]
fn dist_version_constants() {
    assert_eq!(OUR_DIST_LOW, 6);
    assert_eq!(OUR_DIST_HIGH, 6);
}
#[test]
fn names_discards_unterminated_final_entry() {
    let mut reply = 4369u32.to_be_bytes().to_vec();
    reply.extend_from_slice(b"name complete at port 123\nname partial at port 456");
    let decoded = erly_epmd::decode_names_response(&reply).unwrap();
    assert_eq!(decoded.entries.len(), 1);
    assert_eq!(decoded.entries[0].name, "complete");
    reply.push(0xff);
    assert_eq!(erly_epmd::decode_names_response(&reply).unwrap(), decoded);
}

#[test]
fn malformed_names_line_keeps_only_a_utf8_prefix() {
    let line = "é".repeat(1000);
    let mut reply = 4369u32.to_be_bytes().to_vec();
    reply.extend_from_slice(line.as_bytes());
    reply.push(b'\n');
    let Err(EpmdError::MalformedNamesLine { line: preview }) =
        erly_epmd::decode_names_response(&reply)
    else {
        panic!("expected a malformed names line");
    };
    assert!(preview.ends_with("..."));
    assert!(preview.len() <= 128);
    assert!(line.starts_with(preview.trim_end_matches("...")));
}
