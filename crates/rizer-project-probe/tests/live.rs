//! Live smoke tests: shell out to each tool against the fixture projects.
//!
//! Tests remain `#[ignore]`-gated because they shell out to `mix`, `rebar3`,
//! and `gleam` with no programmatic self-skip path (unlike the OtpFixture
//! family, which detects a missing binary and returns without failing).
//! TODO: add a `tool_available("mix")` / `tool_available("rebar3")` /
//! `tool_available("gleam")` guard to each test body so they can run in
//! standard `cargo test --workspace` without the gate.
//!
//! Run with:
//!
//!   cargo test --test live -- --ignored
//!
//! Requirements:
//!
//! - `mise install` has been run (fetches pinned mix/rebar3/gleam).
//! - Fixture deps have been fetched:
//!   - `mix deps.get` (in tests/fixtures/projects/mix_demo/)
//!   - `rebar3 get-deps` (in tests/fixtures/projects/rebar3_demo/)
//!   - `gleam deps download` (in tests/fixtures/projects/gleam_demo/)

use std::path::PathBuf;

use rizer_project_probe::{
    SourceTag, VersionSpec, gleam_deps_list, gleam_deps_tree, mix_deps_tree, rebar3_tree,
};

fn fixture_path(name: &str) -> PathBuf {
    let manifest = env!("CARGO_MANIFEST_DIR");
    PathBuf::from(manifest)
        .join("tests")
        .join("fixtures")
        .join("projects")
        .join(name)
}

// ---------------------------------------------------------------------------
// Mix live smoke
// ---------------------------------------------------------------------------

#[test]
#[ignore]
fn live_mix() {
    let root = fixture_path("mix_demo");
    let tree = mix_deps_tree(&root).expect("mix deps.tree should succeed");

    assert_eq!(tree.root.name, "mix_demo");
    // At minimum: jason and plug as direct deps.
    let names: Vec<&str> = tree.root.children.iter().map(|n| n.name.as_str()).collect();
    assert!(names.contains(&"jason"), "jason not found in {names:?}");
    assert!(names.contains(&"plug"), "plug not found in {names:?}");

    let plug = tree
        .root
        .children
        .iter()
        .find(|n| n.name == "plug")
        .unwrap();
    assert!(matches!(plug.source, SourceTag::Hex));
    assert!(
        !plug.children.is_empty(),
        "plug should have transitive deps"
    );
}

// ---------------------------------------------------------------------------
// rebar3 live smoke
// ---------------------------------------------------------------------------

#[test]
#[ignore]
fn live_rebar3() {
    let root = fixture_path("rebar3_demo");
    let tree = rebar3_tree(&root).expect("rebar3 tree should succeed");

    assert_eq!(tree.root.name, "probe_demo");
    assert!(matches!(tree.root.source, SourceTag::ProjectApp));

    let cowboy = tree
        .root
        .children
        .iter()
        .find(|n| n.name == "cowboy")
        .expect("cowboy not found");
    assert!(matches!(cowboy.source, SourceTag::Hex));
    assert_eq!(cowboy.version, VersionSpec::Pinned("2.12.0".into()));
    assert!(
        !cowboy.children.is_empty(),
        "cowboy should have transitive deps"
    );
}

// ---------------------------------------------------------------------------
// Gleam live smoke
// ---------------------------------------------------------------------------

#[test]
#[ignore]
fn live_gleam_tree() {
    let root = fixture_path("gleam_demo");
    let tree = gleam_deps_tree(&root).expect("gleam deps tree should succeed");

    assert_eq!(tree.root.name, "probe_demo");
    let names: Vec<&str> = tree.root.children.iter().map(|n| n.name.as_str()).collect();
    assert!(names.contains(&"gleam_stdlib"), "gleam_stdlib not found");
    assert!(names.contains(&"wisp"), "wisp not found");
}

#[test]
#[ignore]
fn live_gleam_list() {
    let root = fixture_path("gleam_demo");
    let deps = gleam_deps_list(&root).expect("gleam deps list should succeed");

    let names: Vec<&str> = deps.iter().map(|d| d.name.as_str()).collect();
    assert!(names.contains(&"gleam_stdlib"), "gleam_stdlib not found");
    assert!(names.contains(&"wisp"), "wisp not found");
    assert!(names.contains(&"gleeunit"), "gleeunit not found");
}
