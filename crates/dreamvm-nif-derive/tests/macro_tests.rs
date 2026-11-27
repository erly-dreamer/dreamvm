//! Compile-time contract tests for `#[beam_module]` cfg-gated collisions.

#[test]
fn cfg_collision_fixtures() {
    let t = trybuild::TestCases::new();
    t.pass("tests/fixtures/cfg_collision_exclusive.rs");
    t.compile_fail("tests/fixtures/cfg_collision_active.rs");
}
