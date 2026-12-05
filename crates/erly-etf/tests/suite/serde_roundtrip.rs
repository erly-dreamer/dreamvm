//! Serde round-trip tests under the `serde` feature.
//!
//! Validates ADR 0014's contract: types with construction invariants
//! must deserialize via their validating constructors.
//!
//! Skipped (compiles to no tests) when the `serde` feature is off.

use erly_etf::{BitBinary, EtfFloat};
use serde::Deserialize as _;

#[test]
fn etffloat_roundtrip() {
    let f = EtfFloat::try_from(1.5).unwrap();
    let json = serde_json::to_string(&f).unwrap();
    assert_eq!(json, "1.5");
    let back: EtfFloat = serde_json::from_str(&json).unwrap();
    assert_eq!(f, back);
}

#[test]
fn etffloat_deserialize_rejects_non_finite() {
    // serde_json rejects f64::NAN / f64::INFINITY at the JSON level
    // (JSON has no representation for them), but we can construct a
    // deserializer that yields those values directly via serde::value.
    use serde::de::IntoDeserializer;
    let inf_de: serde::de::value::F64Deserializer<serde::de::value::Error> =
        f64::INFINITY.into_deserializer();
    let result = EtfFloat::deserialize(inf_de);
    assert!(result.is_err(), "EtfFloat should reject Infinity");

    let nan_de: serde::de::value::F64Deserializer<serde::de::value::Error> =
        f64::NAN.into_deserializer();
    let result = EtfFloat::deserialize(nan_de);
    assert!(result.is_err(), "EtfFloat should reject NaN");
}

#[test]
fn bitbinary_roundtrip() {
    let bb = BitBinary::new(vec![0xff, 0x80], 1).unwrap();
    let json = serde_json::to_string(&bb).unwrap();
    let back: BitBinary = serde_json::from_str(&json).unwrap();
    assert_eq!(bb, back);
}

#[test]
fn bitbinary_deserialize_rejects_invalid_bits() {
    // bits_in_last_byte = 9 is out of range for a non-empty buffer.
    let json = r#"{"bytes":[255,128],"bits_in_last_byte":9}"#;
    let result = serde_json::from_str::<BitBinary>(json);
    assert!(
        result.is_err(),
        "BitBinary should reject bits_in_last_byte = 9"
    );
    // bits_in_last_byte = 0 is only valid for the empty bitstring.
    let json = r#"{"bytes":[255],"bits_in_last_byte":0}"#;
    let result = serde_json::from_str::<BitBinary>(json);
    assert!(
        result.is_err(),
        "BitBinary should reject bits_in_last_byte = 0 on a non-empty buffer"
    );
    // An empty buffer cannot carry significant bits.
    let json = r#"{"bytes":[],"bits_in_last_byte":1}"#;
    let result = serde_json::from_str::<BitBinary>(json);
    assert!(
        result.is_err(),
        "BitBinary should reject bits on an empty buffer"
    );
    // The full-byte boundary stays valid.
    let json = r#"{"bytes":[255],"bits_in_last_byte":8}"#;
    let bb: BitBinary = serde_json::from_str(json).expect("full byte is valid");
    assert_eq!(bb, BitBinary::new(vec![255], 8).unwrap());
}
