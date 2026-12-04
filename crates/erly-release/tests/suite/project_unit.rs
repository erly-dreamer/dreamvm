//! Unit tests for `erly-project`: per-error-variant tests and edge cases.
//!
//! These tests use `tempfile` to construct in-memory project trees rather
//! than committed fixtures. They cover:
//!   - Happy path per detector with explicit name
//!   - Fallback to directory name
//!   - Umbrella / multi-app detection
//!   - Error variants: `GleamConfigParse`, I/O errors
//!   - Non-UTF-8 directory name fallback in the Gleam detector

use erly_release::project::{BuildTool, ProjectError, detect_gleam, detect_mix, detect_rebar3};

// == Mix =======================================================================

#[test]
fn mix_happy_path_explicit_name() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join("mix.exs"),
        "defmodule A.MixProject do\n  def project do\n    [app: :explicit_name, version: \"0.1.0\"]\n  end\nend\n",
    )
    .unwrap();

    let project = detect_mix(dir.path()).unwrap().unwrap();
    assert_eq!(project.name, "explicit_name");
    assert_eq!(project.build_tool, BuildTool::Mix);
    assert_eq!(project.apps.len(), 1);
    assert_eq!(project.apps[0].name, "explicit_name");
}

#[test]
fn mix_fallback_to_dir_name() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("mix.exs"), "# no app: key\n").unwrap();

    let project = detect_mix(dir.path()).unwrap().unwrap();
    // Should fall back to the temp dir name, which is non-empty.
    assert!(!project.name.is_empty());
    assert_eq!(project.apps.len(), 1);
}

#[test]
fn mix_umbrella_detection_via_apps_path_key() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join("mix.exs"),
        "defmodule U.MixProject do\n  def project, do: [apps_path: \"apps\"]\nend\n",
    )
    .unwrap();
    // No apps/ dir yet.
    let project = detect_mix(dir.path()).unwrap().unwrap();
    assert_eq!(project.build_tool, BuildTool::Mix);
    assert!(project.apps.is_empty(), "umbrella with no apps/ dir");
}

#[test]
fn mix_umbrella_detection_via_apps_dir() {
    let dir = tempfile::tempdir().unwrap();
    // mix.exs has no literal `project/0` keyword list to read `apps_path`
    // from, so the apps/ dir is the umbrella signal.
    std::fs::write(dir.path().join("mix.exs"), "[version: \"0.1.0\"]\n").unwrap();
    std::fs::create_dir(dir.path().join("apps")).unwrap();

    // Create one child app.
    let app_dir = dir.path().join("apps").join("myapp");
    std::fs::create_dir_all(&app_dir).unwrap();
    std::fs::write(
        app_dir.join("mix.exs"),
        "[app: :myapp, version: \"0.1.0\"]\n",
    )
    .unwrap();

    let project = detect_mix(dir.path()).unwrap().unwrap();
    assert_eq!(project.build_tool, BuildTool::Mix);
    assert_eq!(project.apps.len(), 1);
    assert_eq!(project.apps[0].name, "myapp");
}

// == rebar3 ====================================================================

#[test]
fn rebar3_app_name_key_in_config_is_not_recognised() {
    // {app_name, _} is not a rebar.config key rebar3 recognises; it derives
    // the app name from .app.src exclusively (rebar_app_discover.erl).
    // A rebar.config containing only {app_name, ...} falls through to the
    // directory-name fallback.
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join("rebar.config"),
        "{app_name, my_explicit_app}.\n{erl_opts, [debug_info]}.\n",
    )
    .unwrap();

    let project = detect_rebar3(dir.path()).unwrap().unwrap();
    // Falls back to directory name, NOT to "my_explicit_app".
    assert_ne!(project.name, "my_explicit_app");
    assert!(!project.name.is_empty());
    assert_eq!(project.build_tool, BuildTool::Rebar3);
    assert_eq!(project.apps.len(), 1);
}

#[test]
fn rebar3_fallback_to_app_src() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join("rebar.config"),
        "{erl_opts, [debug_info]}.\n",
    )
    .unwrap();
    let src_dir = dir.path().join("src");
    std::fs::create_dir(&src_dir).unwrap();
    std::fs::write(
        src_dir.join("from_src.app.src"),
        "{application, from_src, [{vsn, \"0.1.0\"}]}.\n",
    )
    .unwrap();

    let project = detect_rebar3(dir.path()).unwrap().unwrap();
    assert_eq!(project.name, "from_src");
}

#[test]
fn rebar3_fallback_to_dir_name() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join("rebar.config"),
        "{erl_opts, [debug_info]}.\n",
    )
    .unwrap();
    // No src/ or app_name key.
    let project = detect_rebar3(dir.path()).unwrap().unwrap();
    assert!(!project.name.is_empty());
}

#[test]
fn rebar3_multi_app_detection_via_project_app_dirs_key() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join("rebar.config"),
        "{project_app_dirs, [\"apps/*\"]}.\n",
    )
    .unwrap();
    // No apps/ dir -- multi-app is detected via the config key alone.
    let project = detect_rebar3(dir.path()).unwrap().unwrap();
    assert_eq!(project.build_tool, BuildTool::Rebar3);
    assert!(project.apps.is_empty());
}

#[test]
fn rebar3_multi_app_detection_via_apps_dir() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join("rebar.config"),
        "{erl_opts, [debug_info]}.\n",
    )
    .unwrap();
    for app in &["alpha", "beta"] {
        let app_dir = dir.path().join("apps").join(app);
        let src_dir = app_dir.join("src");
        std::fs::create_dir_all(&src_dir).unwrap();
        std::fs::write(
            src_dir.join(format!("{app}.app.src")),
            format!("{{application, {app}, [{{vsn, \"0.1.0\"}}]}}.\n"),
        )
        .unwrap();
    }

    let project = detect_rebar3(dir.path()).unwrap().unwrap();
    assert_eq!(project.apps.len(), 2);
    assert_eq!(project.source_roots.len(), 4); // 2 apps * (src + include)
    assert_eq!(project.beam_dirs.len(), 2);
}

// == Gleam =====================================================================

#[test]
fn gleam_happy_path_explicit_name() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join("gleam.toml"),
        "name = \"my_gleam_pkg\"\nversion = \"0.1.0\"\n",
    )
    .unwrap();

    let project = detect_gleam(dir.path()).unwrap().unwrap();
    assert_eq!(project.name, "my_gleam_pkg");
    assert_eq!(project.build_tool, BuildTool::Gleam);
    assert_eq!(project.apps.len(), 1);
}

#[test]
fn gleam_fallback_to_dir_name_on_missing_name_key() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("gleam.toml"), "version = \"0.1.0\"\n").unwrap();

    let project = detect_gleam(dir.path()).unwrap().unwrap();
    assert!(!project.name.is_empty());
}

#[test]
fn gleam_fallback_placeholder_when_no_build_dir() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join("gleam.toml"),
        "name = \"watch_me\"\nversion = \"0.1.0\"\n",
    )
    .unwrap();

    let project = detect_gleam(dir.path()).unwrap().unwrap();
    // Should report canonical dev paths even when build/ does not exist.
    assert_eq!(project.beam_dirs.len(), 1);
    assert_eq!(project.gleam_artefact_dirs.len(), 1);
    assert_eq!(
        project.beam_dirs[0].path,
        dir.path()
            .join("build")
            .join("dev")
            .join("erlang")
            .join("watch_me")
            .join("ebin")
    );
}

// == Error variants ============================================================

#[test]
fn gleam_config_parse_error_on_malformed_toml() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("gleam.toml"), "name = [not valid\n").unwrap();

    let err = detect_gleam(dir.path()).unwrap_err();
    assert!(
        matches!(err, ProjectError::GleamConfigParse { .. }),
        "expected GleamConfigParse, got {err:?}"
    );
}

/// Returns true (after restoring permissions) when the process can
/// still read the path despite mode bits -- a privileged process such as
/// root bypasses permission checks, and the tests below need a real
/// denial to exercise the error paths. For files.
#[cfg(unix)]
fn can_read_despite_mode(path: &std::path::Path) -> bool {
    std::fs::read(path).is_ok()
}

/// Same precondition probe for paths whose read would fail regardless of
/// privileges (a directory reads as EISDIR): stat something beneath the
/// unsearchable directory instead.
#[cfg(unix)]
fn can_stat_despite_mode(path: &std::path::Path) -> bool {
    std::fs::metadata(path).is_ok()
}

#[cfg(unix)]
#[test]
fn mix_io_error_on_unreadable_file() {
    use std::os::unix::fs::PermissionsExt;

    let dir = tempfile::tempdir().unwrap();
    let mix_path = dir.path().join("mix.exs");
    std::fs::write(&mix_path, "[app: :unreadable]\n").unwrap();
    // Remove read permission.
    std::fs::set_permissions(&mix_path, std::fs::Permissions::from_mode(0o000)).unwrap();
    if can_read_despite_mode(&mix_path) {
        std::fs::set_permissions(&mix_path, std::fs::Permissions::from_mode(0o644)).unwrap();
        eprintln!("process bypasses mode-bit denial -- skipping");
        return;
    }

    let result = detect_mix(dir.path());
    // Restore permissions so tempdir cleanup succeeds.
    std::fs::set_permissions(&mix_path, std::fs::Permissions::from_mode(0o644)).unwrap();

    let err = result.unwrap_err();
    assert!(
        matches!(err, ProjectError::Io { .. }),
        "expected Io error, got {err:?}"
    );
}

#[cfg(unix)]
#[test]
fn rebar3_io_error_on_unreadable_config() {
    use std::os::unix::fs::PermissionsExt;

    let dir = tempfile::tempdir().unwrap();
    let rebar_path = dir.path().join("rebar.config");
    std::fs::write(&rebar_path, "{erl_opts, [debug_info]}.\n").unwrap();
    std::fs::set_permissions(&rebar_path, std::fs::Permissions::from_mode(0o000)).unwrap();
    if can_read_despite_mode(&rebar_path) {
        std::fs::set_permissions(&rebar_path, std::fs::Permissions::from_mode(0o644)).unwrap();
        eprintln!("process bypasses mode-bit denial -- skipping");
        return;
    }

    let result = detect_rebar3(dir.path());
    std::fs::set_permissions(&rebar_path, std::fs::Permissions::from_mode(0o644)).unwrap();

    let err = result.unwrap_err();
    assert!(
        matches!(err, ProjectError::Io { .. }),
        "expected Io error, got {err:?}"
    );
}

#[cfg(unix)]
#[test]
fn gleam_io_error_on_unreadable_toml() {
    use std::os::unix::fs::PermissionsExt;

    let dir = tempfile::tempdir().unwrap();
    let toml_path = dir.path().join("gleam.toml");
    std::fs::write(&toml_path, "name = \"ok\"\n").unwrap();
    std::fs::set_permissions(&toml_path, std::fs::Permissions::from_mode(0o000)).unwrap();
    if can_read_despite_mode(&toml_path) {
        std::fs::set_permissions(&toml_path, std::fs::Permissions::from_mode(0o644)).unwrap();
        eprintln!("process bypasses mode-bit denial -- skipping");
        return;
    }

    let result = detect_gleam(dir.path());
    std::fs::set_permissions(&toml_path, std::fs::Permissions::from_mode(0o644)).unwrap();

    let err = result.unwrap_err();
    assert!(
        matches!(err, ProjectError::Io { .. }),
        "expected Io error, got {err:?}"
    );
}

// == Marker metadata errors ====================================================

/// When the project root itself cannot be inspected, the detector cannot
/// tell an absent marker from an unreadable one and must surface `Io`
/// rather than reporting "not a project". The fixture makes the root
/// directory unsearchable; a privileged process bypasses that denial and
/// the test skips instead.
#[cfg(unix)]
#[test]
fn unreadable_project_root_surfaces_io_error() {
    use std::os::unix::fs::PermissionsExt;

    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("mix.exs"), "[app: :locked]\n").unwrap();
    std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o000)).unwrap();
    if can_read_despite_mode(&dir.path().join("mix.exs")) {
        std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o755)).unwrap();
        eprintln!("process bypasses mode-bit denial -- skipping");
        return;
    }

    let result = detect_mix(dir.path());
    std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o755)).unwrap();

    let err = result.unwrap_err();
    assert!(
        matches!(err, ProjectError::Io { .. }),
        "expected Io error, got {err:?}"
    );
}

/// The Gleam build scan must propagate entry metadata errors instead of
/// dropping them: an env directory that cannot be inspected is an I/O
/// failure, not a missing environment.
#[cfg(unix)]
#[test]
fn gleam_build_scan_surfaces_env_metadata_error() {
    use std::os::unix::fs::PermissionsExt;

    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("gleam.toml"), "name = \"p\"\n").unwrap();
    let env_dir = dir.path().join("build").join("dev");
    std::fs::create_dir_all(env_dir.join("erlang").join("p")).unwrap();
    std::fs::set_permissions(&env_dir, std::fs::Permissions::from_mode(0o000)).unwrap();
    // Reading a directory fails as EISDIR regardless of privileges; the
    // precondition is established by statting a path beneath the
    // unsearchable directory.
    if can_stat_despite_mode(&env_dir.join("erlang").join("p")) {
        std::fs::set_permissions(&env_dir, std::fs::Permissions::from_mode(0o755)).unwrap();
        eprintln!("process bypasses mode-bit denial -- skipping");
        return;
    }

    let result = detect_gleam(dir.path());
    std::fs::set_permissions(&env_dir, std::fs::Permissions::from_mode(0o755)).unwrap();

    let err = result.unwrap_err();
    assert!(
        matches!(err, ProjectError::Io { .. }),
        "expected Io error, got {err:?}"
    );
}

/// A hidden entry under `build/` is skipped by name before any metadata
/// call, so a self-referential symlink named `.loop` cannot abort
/// detection.
#[cfg(unix)]
#[test]
fn gleam_build_scan_skips_hidden_entries_before_stat() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("gleam.toml"), "name = \"p\"\n").unwrap();
    let pkg_build = dir
        .path()
        .join("build")
        .join("dev")
        .join("erlang")
        .join("p");
    std::fs::create_dir_all(pkg_build.join("ebin")).unwrap();
    std::os::unix::fs::symlink(".loop", dir.path().join("build").join(".loop")).unwrap();

    let project = detect_gleam(dir.path())
        .expect("hidden self-symlink must not abort detection")
        .expect("gleam.toml present so a project is detected");
    let envs: Vec<_> = project
        .beam_dirs
        .iter()
        .filter_map(|b| {
            b.path
                .parent()?
                .parent()?
                .parent()?
                .file_name()?
                .to_str()
                .map(str::to_string)
        })
        .collect();
    assert_eq!(envs, vec!["dev".to_string()]);
}

// == Edge cases ================================================================

/// Non-UTF-8 directory name: when gleam.toml has no `name` key and the
/// directory name is non-UTF-8, `detect_gleam` returns `GleamAppNameUnknown`.
/// This aligns with Mix (`MixAppNameUnknown`) and rebar3 (`Rebar3AppNameUnknown`):
/// fail loud at the format boundary when neither the config nor the filesystem
/// can supply a valid name.
#[cfg(unix)]
#[test]
fn gleam_non_utf8_dir_name_without_name_key_is_error() {
    use std::ffi::OsStr;
    use std::os::unix::ffi::OsStrExt;

    let parent = tempfile::tempdir().unwrap();
    let non_utf8_name = OsStr::from_bytes(b"bad\xff\xfename");
    let child = parent.path().join(non_utf8_name);
    std::fs::create_dir(&child).unwrap();
    std::fs::write(child.join("gleam.toml"), "version = \"0.1.0\"\n").unwrap();

    let err = detect_gleam(&child).unwrap_err();
    assert!(
        matches!(err, ProjectError::GleamAppNameUnknown { .. }),
        "expected GleamAppNameUnknown, got {err:?}"
    );
}

/// Mix with a non-UTF-8 directory name and no app: key returns
/// MixAppNameUnknown.
#[cfg(unix)]
#[test]
fn mix_non_utf8_dir_name_without_app_key_is_error() {
    use std::ffi::OsStr;
    use std::os::unix::ffi::OsStrExt;

    let parent = tempfile::tempdir().unwrap();
    let non_utf8_name = OsStr::from_bytes(b"bad\xff\xfemix");
    let child = parent.path().join(non_utf8_name);
    std::fs::create_dir(&child).unwrap();
    // No app: key.
    std::fs::write(child.join("mix.exs"), "# nothing here\n").unwrap();

    let err = detect_mix(&child).unwrap_err();
    assert!(
        matches!(err, ProjectError::MixAppNameUnknown { .. }),
        "expected MixAppNameUnknown, got {err:?}"
    );
}

/// rebar3 with a non-UTF-8 directory name and no resolvable app name returns
/// Rebar3AppNameUnknown.
#[cfg(unix)]
#[test]
fn rebar3_non_utf8_dir_name_without_app_name_is_error() {
    use std::ffi::OsStr;
    use std::os::unix::ffi::OsStrExt;

    let parent = tempfile::tempdir().unwrap();
    let non_utf8_name = OsStr::from_bytes(b"bad\xff\xferebar");
    let child = parent.path().join(non_utf8_name);
    std::fs::create_dir(&child).unwrap();
    // No app_name key, no src/*.app.src.
    std::fs::write(child.join("rebar.config"), "{erl_opts, [debug_info]}.\n").unwrap();

    let err = detect_rebar3(&child).unwrap_err();
    assert!(
        matches!(err, ProjectError::Rebar3AppNameUnknown { .. }),
        "expected Rebar3AppNameUnknown, got {err:?}"
    );
}
