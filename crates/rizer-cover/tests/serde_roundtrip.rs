//! Serde round-trip tests under the `serde` feature.
//!
//! Validates ADR 0014's contract for `rizer-cover`'s typed
//! projection: `CoverItem` (both variants) and `Bump` survive
//! JSON serialize-then-deserialize unchanged, and the embedded
//! `Atom` carries its non-empty invariant through the round trip
//! via `rizer-symbols`'s `try_from = "String"` derive.
//!
//! Skipped (compiles to no tests) when the `serde` feature is off.

#![cfg(feature = "serde")]

use std::str::FromStr;

use rizer_cover::{Bump, CoverItem};
use rizer_symbols::Atom;

fn atom(s: &str) -> Atom {
    Atom::from_str(s).expect("atom should parse")
}

fn sample_bump() -> Bump {
    Bump {
        module: atom("my_mod"),
        function: atom("handle"),
        arity: 2,
        clause: 1,
        line: 42,
        count: 12345,
    }
}

#[test]
fn bump_roundtrip_json() {
    let b = sample_bump();
    let json = serde_json::to_string(&b).unwrap();
    let back: Bump = serde_json::from_str(&json).unwrap();
    assert_eq!(b, back);
}

#[test]
fn cover_item_filedecl_roundtrip_json() {
    let item = CoverItem::FileDecl {
        module: atom("my_mod"),
        source_path: "src/my_mod.erl".to_string(),
    };
    let json = serde_json::to_string(&item).unwrap();
    let back: CoverItem = serde_json::from_str(&json).unwrap();
    assert_eq!(item, back);
}

#[test]
fn cover_item_bump_roundtrip_json() {
    let item = CoverItem::Bump(sample_bump());
    let json = serde_json::to_string(&item).unwrap();
    let back: CoverItem = serde_json::from_str(&json).unwrap();
    assert_eq!(item, back);
}

#[test]
fn bump_deserialize_rejects_over_long_atom() {
    // The `module` field is an `Atom`. ADR 0014 requires that
    // identity-type invariants survive a deserialize round trip;
    // `Atom`'s `try_from = "String"` derive enforces OTP's
    // 255-character cap, so a Bump payload carrying a 256-character
    // module atom must fail to deserialize rather than constructing
    // a value the type's constructor would have refused.
    let long_module: String = "a".repeat(256);
    let json = format!(
        r#"{{
            "module": "{long_module}",
            "function": "handle",
            "arity": 2,
            "clause": 1,
            "line": 42,
            "count": 1
        }}"#
    );
    let err = serde_json::from_str::<Bump>(&json);
    assert!(
        err.is_err(),
        "over-long Atom should be rejected on deserialize"
    );
}
