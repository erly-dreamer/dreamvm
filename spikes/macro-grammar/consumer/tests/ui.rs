//! Compile-fail matrix. Run `TRYBUILD=overwrite cargo test --test ui` to
//! regenerate the .stderr snapshots after intentional message changes.

#[test]
fn ui() {
    let t = trybuild::TestCases::new();
    t.compile_fail("tests/ui/*.rs");
}
