//! The derive error-quality matrix (v0.8 B1, `02-terms-and-codec.md`):
//! misuse of the codec derives must fail with a message that reads like
//! documentation. Diagnostics are part of the codec contract, so these
//! `.stderr` snapshots are the contract's assertions.
//!
//! Regenerate the snapshots after an INTENTIONAL message change with
//! `TRYBUILD=overwrite cargo test -p dreamvm-nif --test ui`.
//!
//! Both halves of the spike's 9-case matrix live here: the codec-derive cases
//! (B1) and the 5 `#[beam_module]` / `#[import]` cases (C4 -- `import_async`,
//! `import_receiver`, `import_unknown_option`, `import_inline_eval_conflict`,
//! `beam_module_bad_string`).

#[test]
fn derive_error_quality() {
    let t = trybuild::TestCases::new();
    t.compile_fail("tests/ui/*.rs");
}
