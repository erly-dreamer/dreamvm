//! The tribunal. rustc is the reviewer.
//!
//! PASS cases (tests/compile/pass) MUST compile -- the marquee ergonomics.
//! FAIL cases (tests/compile/fail) MUST NOT compile -- the design's
//! type-forbidden set. The captured .stderr shows how good the diagnostic is.

#[test]
fn tribunal() {
    let t = trybuild::TestCases::new();
    t.pass("tests/compile/pass/*.rs");
    t.compile_fail("tests/compile/fail/*.rs");
}
