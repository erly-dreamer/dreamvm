//! Differential oracle tests against OTP's `erlang:decode_packet/3`.

use erly_etf::packet::{Options, PacketType, PacketValue, decode_packet, parse_packet};
use erly_etf::{BigInt, Sign, Term, decode_term};
use serde::Deserialize;

const ORACLE_TOML: &str = include_str!("../fixtures/packet_oracle.toml");

#[derive(Debug, Deserialize)]
struct OracleFile {
    otp_version: String,
    cases: Vec<OracleCase>,
}

#[derive(Debug, Deserialize)]
struct OracleCase {
    name: String,
    ptype: String,
    input_hex: String,
    #[serde(default)]
    packet_size: usize,
    #[serde(default)]
    line_length: usize,
    #[serde(default = "default_delimiter")]
    delimiter: u8,
    expected_etf_hex: String,
}

const fn default_delimiter() -> u8 {
    b'\n'
}

fn decode_hex(hex: &str) -> Vec<u8> {
    assert_eq!(hex.len() % 2, 0, "odd hex length");
    let bytes = hex.as_bytes();
    let mut out = Vec::with_capacity(bytes.len() / 2);
    let mut i = 0;
    while i < bytes.len() {
        let s = std::str::from_utf8(&bytes[i..i + 2]).expect("ascii hex");
        out.push(u8::from_str_radix(s, 16).expect("valid hex byte"));
        i += 2;
    }
    out
}

fn parse_ptype(spec: &str) -> PacketType {
    match spec {
        "0" => PacketType::from_int(0).unwrap(),
        "1" => PacketType::from_int(1).unwrap(),
        "2" => PacketType::from_int(2).unwrap(),
        "4" => PacketType::from_int(4).unwrap(),
        other => PacketType::from_atom(other)
            .unwrap_or_else(|| panic!("unknown packet type in oracle: {other}")),
    }
}

fn i64_to_term(n: i64) -> Term {
    if let Ok(small) = u8::try_from(n) {
        Term::SmallInteger(small)
    } else if let Ok(int) = i32::try_from(n) {
        Term::Integer(int)
    } else {
        let digits = n.unsigned_abs().to_le_bytes();
        let len = digits.iter().rposition(|&d| d != 0).map_or(1, |i| i + 1);
        Term::BigInt(BigInt {
            sign: if n < 0 {
                Sign::Negative
            } else {
                Sign::Positive
            },
            digits: digits[..len].to_vec(),
        })
    }
}

fn packet_value_to_term(val: PacketValue, input: &[u8]) -> Term {
    match val {
        PacketValue::Atom(a) => Term::Atom(a),
        PacketValue::Integer(n) => i64_to_term(n),
        PacketValue::Binary(b) => Term::Binary(b),
        PacketValue::InputRange { start, len } => Term::Binary(input[start..start + len].to_vec()),
        PacketValue::ByteList(b) => {
            if b.is_empty() {
                Term::Nil
            } else {
                Term::List {
                    elements: b.into_iter().map(Term::SmallInteger).collect(),
                    tail: Box::new(Term::Nil),
                }
            }
        }
        PacketValue::Nil => Term::Nil,
        PacketValue::Tuple(elems) => Term::Tuple(
            elems
                .into_iter()
                .map(|elem| packet_value_to_term(elem, input))
                .collect(),
        ),
    }
}

#[test]
fn decode_packet_matches_pinned_otp_oracle() {
    let oracle: OracleFile = toml::from_str(ORACLE_TOML).expect("valid packet_oracle.toml");
    // Presence check: the header must name its OTP producer; fixture
    // lineage and capture history live in the file header itself.
    assert!(
        !oracle.otp_version.is_empty(),
        "packet oracle must record its OTP producer version"
    );
    assert!(
        oracle.cases.len() >= 30,
        "expected comprehensive oracle coverage across all 15 grammars"
    );
    // Every grammar must appear, so a future corpus edit cannot silently
    // drop one while the total count stays past the floor.
    const ALL_GRAMMARS: [&str; 15] = [
        "0",
        "1",
        "2",
        "4",
        "asn1",
        "sunrm",
        "cdr",
        "fcgi",
        "tpkt",
        "ssl_tls",
        "line",
        "http",
        "http_bin",
        "httph",
        "httph_bin",
    ];
    for grammar in ALL_GRAMMARS {
        assert!(
            oracle.cases.iter().any(|case| case.ptype == grammar),
            "packet oracle has no case for grammar {grammar:?}"
        );
    }

    for case in &oracle.cases {
        let ptype = parse_ptype(&case.ptype);
        let input = decode_hex(&case.input_hex);
        let opts = Options {
            packet_size: (case.packet_size != 0).then_some(case.packet_size),
            line_length: (case.line_length != 0).then_some(case.line_length),
            delimiter: case.delimiter,
        };

        let structured = decode_packet(ptype, &input, &opts);
        let parsed = parse_packet(ptype, &input, &opts);
        assert_eq!(
            structured.into_packet_value(&input),
            parsed,
            "structured vs parse_packet mismatch on case {}",
            case.name
        );

        let got_term = packet_value_to_term(parsed, &input);
        let expected_bytes = decode_hex(&case.expected_etf_hex);
        assert_eq!(expected_bytes.first(), Some(&131));
        let (expected_term, rest) = decode_term(&expected_bytes[1..])
            .unwrap_or_else(|e| panic!("failed to decode oracle ETF for {}: {e}", case.name));
        assert!(
            rest.is_empty(),
            "trailing oracle ETF bytes on {}",
            case.name
        );

        assert_eq!(
            got_term, expected_term,
            "OTP decode_packet/3 oracle mismatch on case {}",
            case.name
        );
    }
}
