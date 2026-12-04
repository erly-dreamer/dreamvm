//! Serde round-trip tests under the `serde` feature.
//!
//! Validates the `serde` feature's contract for the cover typed
//! projection: `CoverData`, `CoverItem` (both variants), and `Bump`
//! survive JSON serialize-then-deserialize unchanged, and the
//! embedded `Atom` enforces OTP's 255-character name cap on
//! deserialize (via `erly-symbols`'s `TryFrom<String>`), so an
//! over-long name fails rather than constructing a value the
//! constructor would refuse. Empty atom names are legal and carry
//! through unchanged.
//!
//! Skipped (compiles to no tests) when the `serde` feature is off.

#![cfg(feature = "serde")]

use erly_symbols::Atom;
use erly_trace::cover::{Bump, CoverData, CoverItem};

fn sample_bump() -> Bump {
    Bump {
        module: Atom::known("my_mod"),
        function: Atom::known("handle"),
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
        module: Atom::known("my_mod"),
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
fn cover_data_roundtrip_json() {
    let data = CoverData::from_items(vec![
        CoverItem::FileDecl {
            module: Atom::known("my_mod"),
            source_path: "src/my_mod.erl".to_string(),
        },
        CoverItem::Bump(sample_bump()),
    ]);
    let json = serde_json::to_string(&data).unwrap();
    let back: CoverData = serde_json::from_str(&json).unwrap();
    assert_eq!(data.path(), back.path());
    assert_eq!(data.items(), back.items());
}

#[test]
fn bump_deserialize_rejects_over_long_atom() {
    // The `module` field is an `Atom`. Identity-type invariants must
    // survive a deserialize round trip: `Atom`'s `TryFrom<String>`
    // enforces OTP's 255-character cap, so a Bump payload carrying a
    // 256-character module atom must fail to deserialize rather than
    // constructing a value the constructor would have refused. The
    // error is attributed to that cap message, not to a JSON syntax
    // or column position.
    const ATOM_CAP_MESSAGE: &str = "atom exceeds OTP's 255-character cap";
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
    let err = serde_json::from_str::<Bump>(&json)
        .expect_err("over-long Atom should be rejected on deserialize");
    assert!(
        err.to_string().contains(ATOM_CAP_MESSAGE),
        "deserialize error should carry the atom-cap message {ATOM_CAP_MESSAGE:?}, got: {err}"
    );
}
