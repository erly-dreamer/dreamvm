//! Differential oracle test for `dreamvm-bif-asn1` BER TLV codec.
//!
//! Loads `tests/oracles/asn1_ber_oracle.toml`, which was verified against
//! OTP 28.3 `asn1rt_nif:decode_ber_tlv/1` and `asn1rt_nif:encode_ber_tlv/1`.
//! Each entry is replayed against DREAM's codec and the result is asserted
//! to match the OTP-verified expected value.
//!
//! # Design
//!
//! The oracle tests the BER codec at the BIF level (direct function calls),
//! not through the full VM pipeline. `dreamvm-bif-asn1` sits at layer 6
//! and the BIF surface is the unit under test.
//!
//! Roundtrip entries verify that `decode -> encode` produces byte-equal output
//! to the original DER input, which is the strongest correctness guarantee
//! available without a running OTP node.
//!
//! # OTP citations
//!
//! All oracle values are cited against OTP 28.3. The session transcripts are
//! in the TOML file comments. OTP source: `lib/asn1/c_src/asn1_erl_nif.c`
//! (OTP 28.3), `ber_decode_begin` (line 841) and `ber_decode_tag` (line 895).

use dreamvm_bif_asn1::BifTable;
use dreamvm_term::{Repr, Term};

// ---------------------------------------------------------------------------
// Oracle entry types -- custom schema for the BER oracle.
// ---------------------------------------------------------------------------

#[derive(Debug, serde::Deserialize)]
struct BerOracleProvenance {
    otp_version: String,
    #[allow(dead_code)]
    generated_at: String,
    #[allow(dead_code)]
    xtask_command: String,
}

#[derive(Debug, serde::Deserialize)]
struct BerOracleEntry {
    name: String,
    bif: String,
    /// Input bytes as lowercase hex (no spaces).
    input_hex: String,
    /// For "decode_ber_tlv": expected tag uint.
    expected_tag: Option<i64>,
    /// For "decode_ber_tlv" primitive: expected value bytes as hex.
    expected_value_hex: Option<String>,
    /// "primitive" or "constructed".
    expected_value_kind: Option<String>,
    /// For "decode_ber_tlv" constructed: expected number of children.
    expected_child_count: Option<usize>,
    /// Expected rest bytes as hex.
    expected_rest_hex: Option<String>,
    /// For "roundtrip": expected re-encoded bytes as hex.
    expected_roundtrip_hex: Option<String>,
}

#[derive(Debug, serde::Deserialize)]
struct BerOracleFile {
    provenance: BerOracleProvenance,
    entries: Vec<BerOracleEntry>,
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

/// Decode a lowercase hex string to bytes. Ignores spaces.
fn hex_to_bytes(s: &str) -> Vec<u8> {
    let s: String = s.chars().filter(|c| !c.is_whitespace()).collect();
    (0..s.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&s[i..i + 2], 16).expect("valid hex"))
        .collect()
}

/// Collect a proper Erlang list term into a Vec<Term>.
fn collect_list(list: &Term) -> Vec<Term> {
    let mut result = Vec::new();
    let mut node = list;
    loop {
        match &node.0 {
            Repr::Nil => break,
            Repr::Cons(cell) => {
                result.push(cell.0.clone());
                node = &cell.1;
            }
            _ => panic!("expected proper list, got: {:?}", node),
        }
    }
    result
}

// ---------------------------------------------------------------------------
// Main oracle test
// ---------------------------------------------------------------------------

#[test]
fn ber_oracle_passes() {
    let oracle_path = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/tests/oracles/asn1_ber_oracle.toml"
    );
    let raw =
        std::fs::read_to_string(oracle_path).unwrap_or_else(|e| panic!("read {oracle_path}: {e}"));
    let oracle: BerOracleFile =
        toml::from_str(&raw).unwrap_or_else(|e| panic!("parse {oracle_path}: {e}"));

    let table = BifTable::new();

    for entry in &oracle.entries {
        run_entry(&table, entry);
    }

    eprintln!(
        "ber_oracle_passes: {} entries verified against OTP {}",
        oracle.entries.len(),
        oracle.provenance.otp_version,
    );
}

/// Run a single oracle entry.
fn run_entry(table: &BifTable, entry: &BerOracleEntry) {
    let input_bytes = hex_to_bytes(&entry.input_hex);
    let input_term = Term(Repr::Binary(input_bytes.clone()));

    match entry.bif.as_str() {
        "decode_ber_tlv" => {
            let bif_ref = table
                .lookup("asn1rt_nif", "decode_ber_tlv", 1)
                .expect("decode_ber_tlv must be registered");
            let result = table.dispatch(bif_ref, &[input_term]).unwrap_or_else(|e| {
                panic!(
                    "oracle entry {:?}: decode_ber_tlv failed unexpectedly: {:?}",
                    entry.name, e
                )
            });

            // Unpack {TLV, Rest}.
            let (tlv, rest) = match result.0 {
                Repr::Tuple(ref e) if e.len() == 2 => (e[0].clone(), e[1].clone()),
                _ => panic!(
                    "oracle entry {:?}: expected {{TLV, Rest}} tuple",
                    entry.name
                ),
            };

            // Check rest bytes.
            if let Some(ref rest_hex) = entry.expected_rest_hex {
                let expected_rest = hex_to_bytes(rest_hex);
                match rest.0 {
                    Repr::Binary(ref b) => assert_eq!(
                        b, &expected_rest,
                        "oracle entry {:?}: rest mismatch",
                        entry.name
                    ),
                    _ => panic!("oracle entry {:?}: rest must be Binary", entry.name),
                }
            }

            // Unpack {Tag, Value}.
            let (tag_term, value_term) = match tlv.0 {
                Repr::Tuple(ref e) if e.len() == 2 => (e[0].clone(), e[1].clone()),
                _ => panic!(
                    "oracle entry {:?}: TLV must be {{Tag, Value}} tuple",
                    entry.name
                ),
            };

            // Check tag.
            if let Some(expected_tag) = entry.expected_tag {
                assert_eq!(
                    tag_term,
                    Term(Repr::Int(expected_tag)),
                    "oracle entry {:?}: tag mismatch",
                    entry.name
                );
            }

            // Check value.
            match entry.expected_value_kind.as_deref() {
                Some("primitive") => {
                    let expected_bytes = entry
                        .expected_value_hex
                        .as_ref()
                        .map(|h| hex_to_bytes(h))
                        .unwrap_or_default();
                    match value_term.0 {
                        Repr::Binary(ref b) => assert_eq!(
                            b, &expected_bytes,
                            "oracle entry {:?}: primitive value mismatch",
                            entry.name
                        ),
                        _ => panic!(
                            "oracle entry {:?}: expected primitive (Binary) value",
                            entry.name
                        ),
                    }
                }
                Some("constructed") => {
                    let children = collect_list(&value_term);
                    if let Some(count) = entry.expected_child_count {
                        assert_eq!(
                            children.len(),
                            count,
                            "oracle entry {:?}: child count mismatch",
                            entry.name
                        );
                    }
                }
                Some(kind) => panic!(
                    "oracle entry {:?}: unknown value_kind {:?}",
                    entry.name, kind
                ),
                None => {} // no value check
            }
        }

        "roundtrip" => {
            // Decode then re-encode; result must be byte-equal to input.
            let decode_ref = table
                .lookup("asn1rt_nif", "decode_ber_tlv", 1)
                .expect("decode_ber_tlv must be registered");
            let encode_ref = table
                .lookup("asn1rt_nif", "encode_ber_tlv", 1)
                .expect("encode_ber_tlv must be registered");

            let decoded = table
                .dispatch(decode_ref, &[input_term])
                .unwrap_or_else(|e| {
                    panic!("oracle entry {:?}: decode failed: {:?}", entry.name, e)
                });

            let tlv = match decoded.0 {
                Repr::Tuple(ref e) => e[0].clone(),
                _ => panic!("oracle entry {:?}: decode result not a tuple", entry.name),
            };

            let encoded = table.dispatch(encode_ref, &[tlv]).unwrap_or_else(|e| {
                panic!("oracle entry {:?}: encode failed: {:?}", entry.name, e)
            });

            let encoded_bytes = match encoded.0 {
                Repr::Binary(b) => b,
                _ => panic!("oracle entry {:?}: encode result not Binary", entry.name),
            };

            let expected = entry
                .expected_roundtrip_hex
                .as_ref()
                .map(|h| hex_to_bytes(h))
                .unwrap_or_else(|| input_bytes.clone());

            assert_eq!(
                encoded_bytes, expected,
                "oracle entry {:?}: roundtrip mismatch",
                entry.name
            );
        }

        bif => panic!("oracle entry {:?}: unknown bif {:?}", entry.name, bif),
    }
}

// ---------------------------------------------------------------------------
// Smoke test: oracle file loads and parses cleanly.
// ---------------------------------------------------------------------------

#[test]
fn ber_oracle_file_loads_cleanly() {
    let oracle_path = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/tests/oracles/asn1_ber_oracle.toml"
    );
    let raw =
        std::fs::read_to_string(oracle_path).unwrap_or_else(|e| panic!("read {oracle_path}: {e}"));
    let oracle: BerOracleFile =
        toml::from_str(&raw).unwrap_or_else(|e| panic!("parse {oracle_path}: {e}"));
    assert!(
        !oracle.entries.is_empty(),
        "oracle must contain at least one entry"
    );
    assert_eq!(
        oracle.provenance.otp_version, "28.3",
        "oracle must target OTP 28.3"
    );
}
