// Round-trip property tests for EPMD response decode.
//
// The EPMD protocol is asymmetric at this crate's boundary: rizer-epmd
// encodes *requests* (sent to the daemon) and decodes *responses*
// (received from the daemon). No response encoder ships here -- the
// daemon writes those. The round-trip tests therefore work response-side:
//
//   synthesise_response_bytes(x) -> decode_*_response(bytes) == x
//
// Local helper assemblers construct the wire bytes for each response type
// from an arbitrary typed value, then assert that the decoder recovers the
// original value unchanged. This exercises the full decoder against the
// complete legal input space, not just the hand-curated oracle entries.
//
// Request-side round-trips (decode(encode_register(x)) == x) are not
// possible in this crate: the daemon-side decoder for ALIVE2_REQ /
// PORT_PLEASE2_REQ / NAMES_REQ / KILL_REQ lives in the epmd daemon, not
// here. The oracle test (epmd_oracle.rs) pins the request encoder output
// against bytes captured from a real daemon.
//
// Proptest idiom mirrors crates/rizer-etf/tests/roundtrip.rs.

use proptest::prelude::*;
use rizer_epmd::{
    KillResponse, NamesEntry, NamesResponse, NodeRegistration, NodeType, PortResponse, Protocol,
    RegisterResponse, decode_kill_response, decode_names_response, decode_port_response,
    decode_register_response,
};

// ---------------------------------------------------------------------------
// Wire-format assemblers (response side)
// ---------------------------------------------------------------------------
//
// These functions reproduce the wire layout the epmd daemon would emit, so
// the decoder has something to round-trip against.  Tag constants mirror
// epmd_srv.c / the client-side decoder in decode.rs.

const TAG_ALIVE2_X_RESP: u8 = 118; // 32-bit creation, OTP 23+
const TAG_ALIVE2_RESP: u8 = 121; // 16-bit creation, legacy
const TAG_PORT2_RESP: u8 = 119;

fn encode_register_response_modern(resp: &RegisterResponse) -> Vec<u8> {
    // [tag:u8][result:u8][creation:u32 BE] -- 6 bytes.
    let mut buf = Vec::with_capacity(6);
    buf.push(TAG_ALIVE2_X_RESP);
    buf.push(resp.raw_result);
    buf.extend_from_slice(&resp.creation.to_be_bytes());
    buf
}

fn encode_register_response_legacy(raw_result: u8, creation: u16) -> Vec<u8> {
    // [tag:u8][result:u8][creation:u16 BE] -- 4 bytes.
    let mut buf = Vec::with_capacity(4);
    buf.push(TAG_ALIVE2_RESP);
    buf.push(raw_result);
    buf.extend_from_slice(&creation.to_be_bytes());
    buf
}

fn encode_port_response_found(reg: &NodeRegistration) -> Vec<u8> {
    // [tag:u8][result=0:u8][port:u16 BE][nodetype:u8][protocol:u8]
    // [highvsn:u16 BE][lowvsn:u16 BE][nlen:u16 BE][name:nlen]
    // [elen:u16 BE][extra:elen]
    let name_bytes = reg.name.as_bytes();
    let nlen = name_bytes.len() as u16;
    let elen = reg.extra.len() as u16;
    let mut buf = Vec::new();
    buf.push(TAG_PORT2_RESP);
    buf.push(0u8); // result = 0 (found)
    buf.extend_from_slice(&reg.port.to_be_bytes());
    buf.push(reg.node_type as u8);
    buf.push(reg.protocol as u8);
    buf.extend_from_slice(&reg.highest_version.to_be_bytes());
    buf.extend_from_slice(&reg.lowest_version.to_be_bytes());
    buf.extend_from_slice(&nlen.to_be_bytes());
    buf.extend_from_slice(name_bytes);
    buf.extend_from_slice(&elen.to_be_bytes());
    buf.extend_from_slice(&reg.extra);
    buf
}

fn encode_port_response_not_found(result: u8) -> Vec<u8> {
    // [tag:u8][result>0:u8]
    vec![TAG_PORT2_RESP, result]
}

fn encode_names_response(resp: &NamesResponse) -> Vec<u8> {
    // [epmd_port:u32 BE][name <Name> at port <Port>\n ...]
    let mut buf = Vec::new();
    buf.extend_from_slice(&resp.epmd_port.to_be_bytes());
    for entry in &resp.entries {
        let line = format!("name {} at port {}\n", entry.name, entry.port);
        buf.extend_from_slice(line.as_bytes());
    }
    buf
}

fn encode_kill_response(resp: KillResponse) -> Vec<u8> {
    match resp {
        KillResponse::Ok => b"OK".to_vec(),
        KillResponse::Refused => b"NO".to_vec(),
    }
}

// ---------------------------------------------------------------------------
// Generators
// ---------------------------------------------------------------------------

/// A valid node name for EPMD: non-empty, ASCII letters+digits only (no
/// spaces, no NULs, no newlines -- the NamesResponse text format uses space
/// and newline as delimiters).  Bounded to 32 chars for speed.
fn arb_node_name() -> impl Strategy<Value = String> {
    proptest::string::string_regex("[a-z][a-z0-9_]{0,30}").expect("valid regex")
}

fn arb_node_type() -> impl Strategy<Value = NodeType> {
    prop_oneof![Just(NodeType::Normal), Just(NodeType::Hidden)]
}

// Protocol only has one variant today but we generate it for forward-safety.
fn arb_protocol() -> impl Strategy<Value = Protocol> {
    Just(Protocol::TcpIpv4)
}

fn arb_extra() -> impl Strategy<Value = Vec<u8>> {
    prop::collection::vec(any::<u8>(), 0..=16)
}

fn arb_register_response_modern() -> impl Strategy<Value = RegisterResponse> {
    (any::<u8>(), any::<u32>()).prop_map(|(raw_result, creation)| RegisterResponse {
        raw_result,
        creation,
    })
}

/// Legacy responses carry a 16-bit creation on the wire; the decoder widens
/// it to u32.  We generate the (raw_result, creation_u16) pair directly so
/// we can verify the widening round-trips cleanly.
fn arb_register_response_legacy() -> impl Strategy<Value = (u8, u16)> {
    (any::<u8>(), any::<u16>())
}

fn arb_node_registration() -> impl Strategy<Value = NodeRegistration> {
    (
        any::<u16>(), // port
        arb_node_type(),
        arb_protocol(),
        any::<u16>(), // highest_version
        any::<u16>(), // lowest_version
        arb_node_name(),
        arb_extra(),
    )
        .prop_map(
            |(port, node_type, protocol, highest_version, lowest_version, name, extra)| {
                NodeRegistration {
                    port,
                    node_type,
                    protocol,
                    highest_version,
                    lowest_version,
                    name,
                    extra,
                }
            },
        )
}

fn arb_names_entry() -> impl Strategy<Value = NamesEntry> {
    (arb_node_name(), any::<u16>()).prop_map(|(name, port)| NamesEntry { name, port })
}

fn arb_names_response() -> impl Strategy<Value = NamesResponse> {
    (
        any::<u32>(),
        prop::collection::vec(arb_names_entry(), 0..=8),
    )
        .prop_map(|(epmd_port, entries)| NamesResponse { epmd_port, entries })
        // NamesEntry names must be unique to avoid ambiguous text lines.
        .prop_filter("entry names must be unique", |resp| {
            let mut seen = std::collections::HashSet::new();
            resp.entries.iter().all(|e| seen.insert(e.name.clone()))
        })
}

fn arb_kill_response() -> impl Strategy<Value = KillResponse> {
    prop_oneof![Just(KillResponse::Ok), Just(KillResponse::Refused)]
}

// ---------------------------------------------------------------------------
// Round-trip tests
// ---------------------------------------------------------------------------

proptest! {
    #![proptest_config(ProptestConfig {
        cases: 512,
        max_shrink_iters: 256,
        ..Default::default()
    })]

    // RegisterResponse, modern wire format (tag 118, 32-bit creation).
    #[test]
    fn roundtrip_register_response_modern(resp in arb_register_response_modern()) {
        let bytes = encode_register_response_modern(&resp);
        let decoded = decode_register_response(&bytes)
            .unwrap_or_else(|e| panic!("decode failed for {:?}: {e}", resp));
        prop_assert_eq!(decoded, resp);
    }

    // RegisterResponse, legacy wire format (tag 121, 16-bit creation widened to u32).
    #[test]
    fn roundtrip_register_response_legacy(
        (raw_result, creation_u16) in arb_register_response_legacy()
    ) {
        let bytes = encode_register_response_legacy(raw_result, creation_u16);
        let decoded = decode_register_response(&bytes)
            .unwrap_or_else(|e| panic!("decode failed for ({raw_result}, {creation_u16}): {e}"));
        prop_assert_eq!(decoded.raw_result, raw_result);
        prop_assert_eq!(decoded.creation, u32::from(creation_u16));
    }

    // PortResponse::Found -- full NodeRegistration echoed by the daemon.
    #[test]
    fn roundtrip_port_response_found(reg in arb_node_registration()) {
        let bytes = encode_port_response_found(&reg);
        let decoded = decode_port_response(&bytes)
            .unwrap_or_else(|e| panic!("decode failed for {:?}: {e}", reg));
        match decoded {
            PortResponse::Found(got) => prop_assert_eq!(got, reg),
            PortResponse::NotFound { result } => {
                panic!("expected Found, got NotFound {{ result: {result} }}")
            }
        }
    }

    // PortResponse::NotFound -- non-zero result byte.
    #[test]
    fn roundtrip_port_response_not_found(result in 1u8..=u8::MAX) {
        let bytes = encode_port_response_not_found(result);
        let decoded = decode_port_response(&bytes)
            .unwrap_or_else(|e| panic!("decode failed for result={result}: {e}"));
        match decoded {
            PortResponse::NotFound { result: got } => prop_assert_eq!(got, result),
            PortResponse::Found(_) => panic!("expected NotFound, got Found"),
        }
    }

    // NamesResponse -- epmd_port + zero or more name/port entries.
    #[test]
    fn roundtrip_names_response(resp in arb_names_response()) {
        let bytes = encode_names_response(&resp);
        let decoded = decode_names_response(&bytes)
            .unwrap_or_else(|e| panic!("decode failed for {:?}: {e}", resp));
        prop_assert_eq!(decoded, resp);
    }

    // KillResponse -- exhaustive over both variants via proptest.
    #[test]
    fn roundtrip_kill_response(resp in arb_kill_response()) {
        let bytes = encode_kill_response(resp);
        let decoded = decode_kill_response(&bytes)
            .unwrap_or_else(|e| panic!("decode failed for {:?}: {e}", resp));
        prop_assert_eq!(decoded, resp);
    }
}
