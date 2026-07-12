//! The derive error-quality matrix (v0.8 B1, `02-terms-and-codec.md`):
//! misuse of the codec derives must fail with a message that reads like
//! documentation. Diagnostics are part of the codec contract, so these
//! `.stderr` snapshots are the contract's assertions.
//!
//! Regenerate the snapshots after an INTENTIONAL message change with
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
