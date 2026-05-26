//! `dreamvm-test-fixtures`: committed `.beam` fixtures + `.erl` sources + loader API.
//!
//! Test-only crate; consumed via `[dev-dependencies]` of other DREAM crates.
//! Per ADR 0001, exempt from the layer rule.
//!
//! The five v0.1 fixtures cover: factorial recursion, basic arithmetic,
//! comparison operators, type-test guards, and exception paths. The v0.2
//! `ring.beam` fixture exercises multi-process spawn and message passing.
//! The v0.3 `gc_stress.beam` fixture runs an integer-arithmetic loop over
//! 500 iterations to exercise the scheduler's slot-boundary GC trigger.
//! All `.beam` bytes are embedded at compile time via `include_bytes!`; no
//! I/O at runtime.
//!
//! Regenerate the committed `.beam` files (and update `fixtures/.provenance.toml`)
//! with `cargo xtask gen-fixtures`.

#![forbid(unsafe_code)]
#![warn(missing_docs)]

use std::path::PathBuf;

// ---------------------------------------------------------------------------
// Embedded fixture bytes (compile-time; O(1) access at runtime).
// ---------------------------------------------------------------------------

static ARITH_BEAM: &[u8] = include_bytes!("../fixtures/arith.beam");
static COMPARE_BEAM: &[u8] = include_bytes!("../fixtures/compare.beam");
static EXCEPTIONS_BEAM: &[u8] = include_bytes!("../fixtures/exceptions.beam");
static FACTORIAL_BEAM: &[u8] = include_bytes!("../fixtures/factorial.beam");
static GC_STRESS_BEAM: &[u8] = include_bytes!("../fixtures/gc_stress.beam");
static GUARDS_BEAM: &[u8] = include_bytes!("../fixtures/guards.beam");
static RING_BEAM: &[u8] = include_bytes!("../fixtures/ring.beam");

// ---------------------------------------------------------------------------
// Public API
// ---------------------------------------------------------------------------

/// Returns the committed `.beam` bytes for the named fixture.
///
/// Bytes are embedded at compile time via `include_bytes!`; the call is a
/// table lookup plus a pointer return -- O(1), no I/O.
///
/// # Panics
///
/// Panics if `name` is not a known fixture. This is test-only infrastructure;
/// an unknown fixture name is a test-author error, not a recoverable condition.
/// Call `list_fixtures()` to enumerate valid names.
pub fn fixture_bytes(name: &str) -> &'static [u8] {
    match name {
        "arith" => ARITH_BEAM,
        "compare" => COMPARE_BEAM,
        "exceptions" => EXCEPTIONS_BEAM,
        "factorial" => FACTORIAL_BEAM,
        "gc_stress" => GC_STRESS_BEAM,
        "guards" => GUARDS_BEAM,
        "ring" => RING_BEAM,
        other => panic!(
            "unknown fixture: {other:?}; known fixtures: {known:?}",
            known = list_fixtures()
        ),
    }
}

/// Returns the on-disk path to the named fixture's `.beam` file.
///
/// The path is derived from `CARGO_MANIFEST_DIR` at build time and is stable
/// across `cargo` invocations. Useful for tests that load via the filesystem
/// rather than embedded bytes.
///
/// O(1): constructs a `PathBuf` from a compile-time string; no filesystem
/// access occurs.
///
/// # Panics
///
/// Panics if `name` is not a known fixture (same discipline as `fixture_bytes`).
pub fn fixture_path(name: &str) -> PathBuf {
    // Validate that the name is known before constructing the path.
    // This keeps the failure mode consistent with fixture_bytes.
    let _ = fixture_bytes(name);
    let manifest_dir = env!("CARGO_MANIFEST_DIR");
    PathBuf::from(manifest_dir)
        .join("fixtures")
        .join(format!("{name}.beam"))
}

/// Returns all fixture names in deterministic (sorted) order.
///
/// O(1): returns a reference to a `&'static` slice of string literals.
pub fn list_fixtures() -> &'static [&'static str] {
    &[
        "arith",
        "compare",
        "exceptions",
        "factorial",
        "gc_stress",
        "guards",
        "ring",
    ]
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn list_fixtures_returns_seven_names_in_sorted_order() {
        let names = list_fixtures();
        assert_eq!(names.len(), 7);
        // Verify sorted order.
        let mut sorted = names.to_vec();
        sorted.sort_unstable();
        assert_eq!(names, sorted.as_slice());
        // Verify exact contents.
        assert_eq!(
            names,
            &[
                "arith",
                "compare",
                "exceptions",
                "factorial",
                "gc_stress",
                "guards",
                "ring"
            ]
        );
    }

    #[test]
    fn fixture_bytes_factorial_starts_with_beam_magic() {
        let bytes = fixture_bytes("factorial");
        assert!(!bytes.is_empty(), "factorial.beam must be non-empty");
        assert!(
            bytes.starts_with(b"FOR1"),
            "factorial.beam must start with BEAM IFF magic b\"FOR1\", got {:?}",
            &bytes[..bytes.len().min(4)]
        );
    }

    #[test]
    fn fixture_bytes_all_fixtures_are_non_empty_and_valid_beam() {
        for &name in list_fixtures() {
            let bytes = fixture_bytes(name);
            assert!(!bytes.is_empty(), "{name}.beam must be non-empty");
            assert!(
                bytes.starts_with(b"FOR1"),
                "{name}.beam must start with BEAM IFF magic b\"FOR1\""
            );
        }
    }

    #[test]
    fn fixture_path_factorial_ends_with_expected_suffix_and_file_exists() {
        let path = fixture_path("factorial");
        assert!(
            path.ends_with("fixtures/factorial.beam"),
            "fixture_path(\"factorial\") should end with fixtures/factorial.beam, got {path:?}"
        );
        assert!(
            path.exists(),
            "fixture_path(\"factorial\") must point to an existing file: {path:?}"
        );
    }

    #[test]
    fn fixture_path_all_fixtures_exist_on_disk() {
        for &name in list_fixtures() {
            let path = fixture_path(name);
            assert!(
                path.exists(),
                "fixture_path({name:?}) must point to an existing file: {path:?}"
            );
        }
    }

    #[test]
    #[should_panic(expected = "unknown fixture")]
    fn fixture_bytes_panics_on_unknown_name() {
        let _ = fixture_bytes("unknown");
    }

    #[test]
    #[should_panic(expected = "unknown fixture")]
    fn fixture_path_panics_on_unknown_name() {
        let _ = fixture_path("unknown");
    }
}
