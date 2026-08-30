//! Default-backend legacy conversion coverage.
#![cfg(all(
    feature = "legacy-term-tests",
    not(feature = "term-heap-kernel-migration")
))]

//! Compile-fail coverage for codec and import diagnostics.
//!
//! Misusing a derive or import declaration should produce a message that
//! explains the mistake and how to correct it. The `.stderr` snapshots keep
//! those diagnostics part of the public contract.
//!
//! Regenerate the snapshots after an intentional message change with
//! `TRYBUILD=overwrite cargo test -p dreamvm-nif --test ui`.
//!
//! The import cases cover invalid modules and signatures, conflicting options,
//! privacy, and declarations that pretend BEAM has a universal `Result` wire
//! shape. Codec derive diagnostics live in the same matrix.

#[test]
fn derive_error_quality() {
    let t = trybuild::TestCases::new();
    t.compile_fail("tests/ui/*.rs");
}
