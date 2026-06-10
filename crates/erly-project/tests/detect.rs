//! Fixture-based integration tests for `erly_project::detect` and the
//! per-tool detectors.
//!
//! Each test exercises a committed fixture directory and asserts:
//!   - `project.name` is correct
//!   - `project.build_tool` is correct
//!   - `project.apps.len()` is correct
//!   - `project.source_roots.len()` is correct and at least one expected path is present
//!
//! One additional negative test: `detect(empty_dir)` returns `Ok(None)`.

use std::path::Path;

use erly_project::{BuildTool, detect, detect_gleam, detect_mix, detect_rebar3};

fn fixture(name: &str) -> std::path::PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests")
        .join("fixtures")
        .join(name)
}

// -- Per-fixture happy-path tests ----------------------------------------------

#[test]
fn detect_mix_single_fixture() {
    let root = fixture("mix_single");
    let project = detect(&root).unwrap().unwrap();

    assert_eq!(project.name, "mix_single");
    assert_eq!(project.build_tool, BuildTool::Mix);
    assert_eq!(project.apps.len(), 1);
    assert_eq!(project.apps[0].name, "mix_single");
    // Single-app: one source root pointing at `lib/`.
    assert_eq!(project.source_roots.len(), 1);
    assert_eq!(project.source_roots[0].path, root.join("lib"));
    // One beam dir.
    assert_eq!(project.beam_dirs.len(), 1);
    assert_eq!(
        project.beam_dirs[0].path,
        root.join("_build")
            .join("dev")
            .join("lib")
            .join("mix_single")
            .join("ebin")
    );
    // Gleam artefact dirs are empty for Mix projects.
    assert!(project.gleam_artefact_dirs.is_empty());
}

#[test]
fn detect_mix_umbrella_fixture() {
    let root = fixture("mix_umbrella");
    let project = detect(&root).unwrap().unwrap();

    assert_eq!(project.build_tool, BuildTool::Mix);
    // Two child apps: foo and bar.
    assert_eq!(project.apps.len(), 2);
    let names: Vec<&str> = project.apps.iter().map(|a| a.name.as_str()).collect();
    assert!(
        names.contains(&"foo"),
        "expected app 'foo', got {:?}",
        names
    );
    assert!(
        names.contains(&"bar"),
        "expected app 'bar', got {:?}",
        names
    );
    // Two source roots (one per app).
    assert_eq!(project.source_roots.len(), 2);
    let src_paths: Vec<_> = project.source_roots.iter().map(|r| &r.path).collect();
    assert!(
        src_paths.contains(&&root.join("apps").join("foo").join("lib")),
        "missing foo lib source root"
    );
    assert!(
        src_paths.contains(&&root.join("apps").join("bar").join("lib")),
        "missing bar lib source root"
    );
    // Two beam dirs.
    assert_eq!(project.beam_dirs.len(), 2);
}

#[test]
fn detect_rebar3_single_fixture() {
    let root = fixture("rebar3_single");
    let project = detect(&root).unwrap().unwrap();

    assert_eq!(project.name, "rebar3_single");
    assert_eq!(project.build_tool, BuildTool::Rebar3);
    assert_eq!(project.apps.len(), 1);
    assert_eq!(project.apps[0].name, "rebar3_single");
    // src + include = two source roots.
    assert_eq!(project.source_roots.len(), 2);
    let src_paths: Vec<_> = project.source_roots.iter().map(|r| &r.path).collect();
    assert!(
        src_paths.contains(&&root.join("src")),
        "missing src source root"
    );
    assert!(
        src_paths.contains(&&root.join("include")),
        "missing include source root"
    );
    assert_eq!(project.beam_dirs.len(), 1);
    assert_eq!(
        project.beam_dirs[0].path,
        root.join("_build")
            .join("default")
            .join("lib")
            .join("rebar3_single")
            .join("ebin")
    );
}

#[test]
fn detect_rebar3_multi_fixture() {
    let root = fixture("rebar3_multi");
    let project = detect(&root).unwrap().unwrap();

    assert_eq!(project.build_tool, BuildTool::Rebar3);
    // Two child apps: foo and bar.
    assert_eq!(project.apps.len(), 2);
    let names: Vec<&str> = project.apps.iter().map(|a| a.name.as_str()).collect();
    assert!(
        names.contains(&"foo"),
        "expected app 'foo', got {:?}",
        names
    );
    assert!(
        names.contains(&"bar"),
        "expected app 'bar', got {:?}",
        names
    );
    // 2 apps * 2 roots (src + include) = 4 source roots.
    assert_eq!(project.source_roots.len(), 4);
    assert_eq!(project.beam_dirs.len(), 2);
}

#[test]
fn detect_gleam_minimal_fixture() {
    let root = fixture("gleam_minimal");
    let project = detect(&root).unwrap().unwrap();

    assert_eq!(project.name, "gleam_minimal");
    assert_eq!(project.build_tool, BuildTool::Gleam);
    assert_eq!(project.apps.len(), 1);
    assert_eq!(project.apps[0].name, "gleam_minimal");
    assert_eq!(project.source_roots.len(), 1);
    assert_eq!(project.source_roots[0].path, root.join("src"));
    // No build exists in the fixture; canonical dev paths reported.
    assert_eq!(project.beam_dirs.len(), 1);
    assert_eq!(
        project.beam_dirs[0].path,
        root.join("build")
            .join("dev")
            .join("erlang")
            .join("gleam_minimal")
            .join("ebin")
    );
    assert_eq!(project.gleam_artefact_dirs.len(), 1);
    assert_eq!(
        project.gleam_artefact_dirs[0].path,
        root.join("build")
            .join("dev")
            .join("erlang")
            .join("gleam_minimal")
            .join("_gleam_artefacts")
    );
}

// -- Negative test -------------------------------------------------------------

#[test]
fn detect_empty_dir_returns_none() {
    let dir = tempfile::tempdir().unwrap();
    let result = detect(dir.path()).unwrap();
    assert!(
        result.is_none(),
        "expected None for empty dir, got {result:?}"
    );
}

// -- Per-tool fixture tests ----------------------------------------------------

#[test]
fn detect_mix_directly_on_mix_single_fixture() {
    let root = fixture("mix_single");
    let project = detect_mix(&root).unwrap().unwrap();
    assert_eq!(project.name, "mix_single");
    assert_eq!(project.build_tool, BuildTool::Mix);
}

#[test]
fn detect_mix_returns_none_on_rebar3_fixture() {
    let root = fixture("rebar3_single");
    assert!(detect_mix(&root).unwrap().is_none());
}

#[test]
fn detect_rebar3_directly_on_rebar3_single_fixture() {
    let root = fixture("rebar3_single");
    let project = detect_rebar3(&root).unwrap().unwrap();
    assert_eq!(project.name, "rebar3_single");
    assert_eq!(project.build_tool, BuildTool::Rebar3);
}

#[test]
fn detect_rebar3_returns_none_on_mix_fixture() {
    let root = fixture("mix_single");
    assert!(detect_rebar3(&root).unwrap().is_none());
}

#[test]
fn detect_gleam_directly_on_gleam_minimal_fixture() {
    let root = fixture("gleam_minimal");
    let project = detect_gleam(&root).unwrap().unwrap();
    assert_eq!(project.name, "gleam_minimal");
    assert_eq!(project.build_tool, BuildTool::Gleam);
}

#[test]
fn detect_gleam_returns_none_on_mix_fixture() {
    let root = fixture("mix_single");
    assert!(detect_gleam(&root).unwrap().is_none());
}

// -- Precedence test -----------------------------------------------------------

/// Gleam wins over Mix when both gleam.toml and mix.exs are present at the
/// same root (Gleam generates mix.exs for Erlang interop).
#[test]
fn detect_prefers_gleam_over_mix() {
    let dir = tempfile::tempdir().unwrap();
    // Write both markers.
    std::fs::write(
        dir.path().join("gleam.toml"),
        "name = \"my_gleam\"\nversion = \"0.1.0\"\n",
    )
    .unwrap();
    std::fs::write(
        dir.path().join("mix.exs"),
        "[app: :my_mix, version: \"0.1.0\"]\n",
    )
    .unwrap();

    let project = detect(dir.path()).unwrap().unwrap();
    assert_eq!(project.build_tool, BuildTool::Gleam);
    assert_eq!(project.name, "my_gleam");
}

/// Mix wins over rebar3 when both mix.exs and rebar.config are present.
/// A project using Mix does not become a rebar3 project because a rebar.config
/// also exists (e.g. for Erlang dep compatibility shims).
#[test]
fn detect_prefers_mix_over_rebar3() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join("mix.exs"),
        "defmodule MyApp.MixProject do\n  def project do\n    [app: :my_mix, version: \"0.1.0\"]\n  end\nend\n",
    )
    .unwrap();
    std::fs::write(
        dir.path().join("rebar.config"),
        "{erl_opts, [debug_info]}.\n",
    )
    .unwrap();

    let project = detect(dir.path()).unwrap().unwrap();
    assert_eq!(project.build_tool, BuildTool::Mix);
    assert_eq!(project.name, "my_mix");
}

/// Gleam wins over rebar3 when both gleam.toml and rebar.config are present.
#[test]
fn detect_prefers_gleam_over_rebar3() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join("gleam.toml"),
        "name = \"my_gleam\"\nversion = \"0.1.0\"\n",
    )
    .unwrap();
    std::fs::write(
        dir.path().join("rebar.config"),
        "{erl_opts, [debug_info]}.\n",
    )
    .unwrap();

    let project = detect(dir.path()).unwrap().unwrap();
    assert_eq!(project.build_tool, BuildTool::Gleam);
    assert_eq!(project.name, "my_gleam");
}
