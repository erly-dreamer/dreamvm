//! Serde round-trip tests under the `serde` feature.
//!
//! Validates ADR 0014's contract: identity types with construction
//! invariants must deserialize via their validating constructors.
//!
//! Skipped (compiles to no tests) when the `serde` feature is off.

#![cfg(feature = "serde")]

use std::str::FromStr;

use erly_symbols::{Atom, Mfa, MonitorTarget, NodeName, Pid, Port, Ref};

#[test]
fn atom_roundtrip_via_string() {
    let a = Atom::from_str("hello_atom").unwrap();
    let json = serde_json::to_string(&a).unwrap();
    assert_eq!(json, "\"hello_atom\"");
    let back: Atom = serde_json::from_str(&json).unwrap();
    assert_eq!(a, back);
}

#[test]
fn atom_deserialize_rejects_too_long() {
    let s: String = "a".repeat(256);
    let json = serde_json::to_string(&s).unwrap();
    let err = serde_json::from_str::<Atom>(&json);
    assert!(err.is_err(), "256-char atom should be rejected");
}

#[test]
fn pid_roundtrip_struct_form() {
    let node = Atom::from_str("nonode@nohost").unwrap();
    let p = Pid::new(node, 42, 0, 0);
    let json = serde_json::to_string(&p).unwrap();
    let back: Pid = serde_json::from_str(&json).unwrap();
    assert_eq!(p, back);
}

#[test]
fn port_roundtrip_struct_form() {
    let node = Atom::from_str("nonode@nohost").unwrap();
    let p = Port::new(node, 5, 0);
    let json = serde_json::to_string(&p).unwrap();
    let back: Port = serde_json::from_str(&json).unwrap();
    assert_eq!(p, back);
}

#[test]
fn nodename_roundtrip_via_string() {
    let n = NodeName::parse("foo@bar").unwrap();
    let json = serde_json::to_string(&n).unwrap();
    assert_eq!(json, "\"foo@bar\"");
    let back: NodeName = serde_json::from_str(&json).unwrap();
    assert_eq!(n, back);
}

#[test]
fn nodename_deserialize_rejects_invalid() {
    // No `@` separator -- should fail validation.
    let json = "\"no_at_separator\"";
    assert!(serde_json::from_str::<NodeName>(json).is_err());
    // Two `@` separators -- should fail validation.
    let json2 = "\"a@b@c\"";
    assert!(serde_json::from_str::<NodeName>(json2).is_err());
}

#[test]
fn ref_roundtrip_preserves_encoded_words() {
    let node = Atom::from_str("nonode@nohost").unwrap();
    let r = Ref::new(node, 1, &[10, 20, 0, 0, 0]).unwrap();
    let json = serde_json::to_string(&r).unwrap();
    let back: Ref = serde_json::from_str(&json).unwrap();
    assert_eq!(r, back);
    assert_eq!(back.ids(), &[10, 20, 0, 0, 0]);
}

#[test]
fn ref_serializes_the_shape_it_deserializes() {
    // `Ref` has a hand-written `Serialize` (to avoid allocating a `Vec<u32>`
    // per reference) paired with a derived `Deserialize` on the private
    // `RefRepr`. Pin the emitted shape so the two cannot drift: field names,
    // field order, and `ids` carrying only the encoded words.
    let node = Atom::from_str("nonode@nohost").unwrap();
    let r = Ref::new(node, 1, &[10, 20]).unwrap();
    assert_eq!(
        serde_json::to_string(&r).unwrap(),
        r#"{"node":"nonode@nohost","creation":1,"ids":[10,20]}"#
    );
}

#[test]
fn ref_deserialize_rejects_zero_ids() {
    // RefRepr with empty ids -> Ref::new returns InvalidRefLen
    let json = r#"{"node":"foo@bar","creation":1,"ids":[]}"#;
    assert!(serde_json::from_str::<Ref>(json).is_err());
}

#[test]
fn monitor_target_roundtrip() {
    let mt = MonitorTarget::Name(Atom::from_str("registered_proc").unwrap());
    let json = serde_json::to_string(&mt).unwrap();
    let back: MonitorTarget = serde_json::from_str(&json).unwrap();
    assert_eq!(mt, back);
}

#[test]
fn mfa_roundtrip_struct_form() {
    let m = Mfa::new(
        Atom::from_str("lists").unwrap(),
        Atom::from_str("reverse").unwrap(),
        1,
    );
    let json = serde_json::to_string(&m).unwrap();
    let back: Mfa = serde_json::from_str(&json).unwrap();
    assert_eq!(m, back);
}
