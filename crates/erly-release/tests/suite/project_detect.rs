//! Fixture-based integration tests for `erly_release::project::detect` and the
//! per-tool detectors.
//!
//! The per-fixture tests run detection on a committed fixture directory and
//! assert the build tool and app inventory, plus whichever of the project
//! name, source roots, and BEAM directories that fixture pins. Further
//! tests cover detector precedence on temporary directories, declared
//! dependency extraction, and `detect(empty_dir)` returning `Ok(None)`.

use std::path::{Path, PathBuf};

use erly_release::project::{
    BuildTool, Dep, DepSource, ProjectError, detect, detect_gleam, detect_mix, detect_rebar3,
};

fn fixture(name: &str) -> std::path::PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests")
        .join("fixtures")
        .join("project")
        .join(name)
}

/// Pull the named dep out of a list, panicking with the full list on a miss
/// so a failure shows what was actually extracted.
fn dep<'a>(deps: &'a [Dep], name: &str) -> &'a Dep {
    deps.iter()
        .find(|d| d.name == name)
        .unwrap_or_else(|| panic!("dep `{name}` not found; got {deps:?}"))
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
    // Each app owns its `src` and `include` roots and one BEAM directory.
    let mut roots: Vec<(Option<&str>, PathBuf)> = project
        .source_roots
        .iter()
        .map(|r| (r.app.as_deref(), r.path.clone()))
        .collect();
    roots.sort();
    let app_dir = |app: &str| root.join("apps").join(app);
    assert_eq!(
        roots,
        [
            (Some("bar"), app_dir("bar").join("include")),
            (Some("bar"), app_dir("bar").join("src")),
            (Some("foo"), app_dir("foo").join("include")),
            (Some("foo"), app_dir("foo").join("src")),
        ]
    );
    let mut beams: Vec<(&str, PathBuf)> = project
        .beam_dirs
        .iter()
        .map(|b| (b.app.as_str(), b.path.clone()))
        .collect();
    beams.sort();
    let ebin = |app: &str| {
        root.join("_build")
            .join("default")
            .join("lib")
            .join(app)
            .join("ebin")
    };
    assert_eq!(beams, [("bar", ebin("bar")), ("foo", ebin("foo"))]);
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

/// A malformed higher-priority marker is an error, not a fall-through to
/// the next detector: an unparseable gleam.toml beside a valid mix.exs
/// fails detection.
#[test]
fn detect_reports_gleam_parse_error_before_trying_mix() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("gleam.toml"), "name = [not valid\n").unwrap();
    std::fs::write(
        dir.path().join("mix.exs"),
        "[app: :my_mix, version: \"0.1.0\"]\n",
    )
    .unwrap();

    let err = detect(dir.path()).unwrap_err();
    assert!(
        matches!(err, ProjectError::GleamConfigParse { .. }),
        "expected GleamConfigParse, got {err:?}"
    );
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

// -- Declared-dependency extraction (against committed fixtures) ---------------

/// The mix_single fixture declares a `deps/0` function with these Mix dep
/// forms: version requirement, requirement-with-options, path, github
/// shorthand, git-with-tag, and a bare atom.
#[test]
fn mix_single_fixture_extracts_declared_deps() {
    let project = detect(&fixture("mix_single")).unwrap().unwrap();
    let deps = &project.deps;

    assert_eq!(deps.len(), 7, "expected 7 declared deps, got {deps:?}");

    assert_eq!(dep(deps, "phoenix").requirement.as_deref(), Some("~> 1.7"));
    assert_eq!(dep(deps, "phoenix").source, DepSource::Registry);

    // Requirement string containing "and" must survive intact.
    assert_eq!(
        dep(deps, "jason").requirement.as_deref(),
        Some(">= 1.0.0 and < 2.0.0")
    );

    // `only: :prod` option is ignored; the version requirement is still read.
    assert_eq!(
        dep(deps, "plug_cowboy").requirement.as_deref(),
        Some("~> 2.5")
    );

    assert_eq!(
        dep(deps, "my_lib").source,
        DepSource::Path(PathBuf::from("../my_lib"))
    );
    assert!(dep(deps, "my_lib").requirement.is_none());

    // `github:` shorthand: the owner/repo slug is reported verbatim.
    assert_eq!(
        dep(deps, "gitdep").source,
        DepSource::Git {
            url: "example/gitdep".to_string(),
            reference: None,
        }
    );

    // Explicit `git:` + `tag:`.
    assert_eq!(
        dep(deps, "gitdep_ref").source,
        DepSource::Git {
            url: "https://github.com/example/gitdep_ref.git".to_string(),
            reference: Some("v1.2.3".to_string()),
        }
    );

    // Bare atom dep.
    assert_eq!(dep(deps, "ranch").source, DepSource::Registry);
    assert!(dep(deps, "ranch").requirement.is_none());
}

/// The rebar3_single fixture declares these rebar3 dep forms: pinned hex,
/// bare atom, git-with-tag, hg-with-branch, and path.
#[test]
fn rebar3_single_fixture_extracts_declared_deps() {
    let project = detect(&fixture("rebar3_single")).unwrap().unwrap();
    let deps = &project.deps;

    assert_eq!(deps.len(), 6, "expected 6 declared deps, got {deps:?}");

    assert_eq!(dep(deps, "cowboy").requirement.as_deref(), Some("2.9.0"));
    assert_eq!(dep(deps, "cowboy").source, DepSource::Registry);
    assert_eq!(dep(deps, "jsx").requirement.as_deref(), Some("3.1.0"));

    assert_eq!(dep(deps, "ranch").source, DepSource::Registry);
    assert!(dep(deps, "ranch").requirement.is_none());

    assert_eq!(
        dep(deps, "mylib").source,
        DepSource::Git {
            url: "https://github.com/example/mylib.git".to_string(),
            reference: Some("1.0.0".to_string()),
        }
    );

    assert_eq!(
        dep(deps, "hgdep").source,
        DepSource::Hg {
            url: "https://example.com/hg/hgdep".to_string(),
            reference: Some("stable".to_string()),
        }
    );

    assert_eq!(
        dep(deps, "localdep").source,
        DepSource::Path(PathBuf::from("../localdep"))
    );
}

/// The rebar3_multi fixture declares project-level deps in the root
/// rebar.config (a pinned hex dep and a git dep on a branch).
#[test]
fn rebar3_multi_fixture_extracts_root_deps() {
    let project = detect(&fixture("rebar3_multi")).unwrap().unwrap();
    let deps = &project.deps;

    assert_eq!(deps.len(), 2, "expected 2 root deps, got {deps:?}");
    assert_eq!(dep(deps, "cowboy").requirement.as_deref(), Some("2.9.0"));
    assert_eq!(
        dep(deps, "gproc").source,
        DepSource::Git {
            url: "https://github.com/uwiger/gproc.git".to_string(),
            reference: Some("master".to_string()),
        }
    );
}

/// The gleam_deps fixture declares version-requirement, path, and git deps
/// across `[dependencies]` and a `[dev-dependencies]` entry. It is a
/// detection-only fixture (ineligible for `gleam check`); gleam_minimal stays
/// the stdlib-only, gleam-checkable fixture.
#[test]
fn gleam_deps_fixture_extracts_declared_deps() {
    let project = detect(&fixture("gleam_deps")).unwrap().unwrap();
    let deps = &project.deps;

    assert_eq!(deps.len(), 5, "expected 5 declared deps, got {deps:?}");

    assert_eq!(
        dep(deps, "gleam_stdlib").requirement.as_deref(),
        Some(">= 0.34.0 and < 2.0.0")
    );
    assert_eq!(dep(deps, "gleam_stdlib").source, DepSource::Registry);

    assert_eq!(
        dep(deps, "my_local").source,
        DepSource::Path(PathBuf::from("../my_local"))
    );

    assert_eq!(
        dep(deps, "gleam_http").source,
        DepSource::Git {
            url: "https://github.com/gleam-lang/http.git".to_string(),
            reference: Some("v3.7.0".to_string()),
        }
    );

    // Dev-dependency is included in the enumeration.
    assert_eq!(
        dep(deps, "gleeunit").requirement.as_deref(),
        Some(">= 1.0.0 and < 2.0.0")
    );
}

/// A project that declares no dependencies yields an empty `deps` vec -- the
/// case the audit flagged: "no deps" must be distinguishable, and IS, because
/// the projects that DO declare deps now report them.
#[test]
fn mix_umbrella_fixture_has_no_root_deps() {
    // The umbrella root mix.exs declares no `deps/0` function.
    let project = detect(&fixture("mix_umbrella")).unwrap().unwrap();
    assert!(
        project.deps.is_empty(),
        "umbrella root declares no deps; got {:?}",
        project.deps
    );
}
