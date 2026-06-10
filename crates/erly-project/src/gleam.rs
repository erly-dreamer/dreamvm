//! Gleam project detection (`gleam.toml`).
//!
//! Parses `gleam.toml` via the `toml` crate to extract the `name` field.
//! Does not invoke the Gleam toolchain; all discovery is filesystem.
//!
//! ## Build environments
//!
//! Gleam defaults to the `dev` environment. Artefacts live at:
//!   `build/<env>/erlang/<pkg>/ebin`
//!   `build/<env>/erlang/<pkg>/_gleam_artefacts`
//!
//! We enumerate all `build/*/erlang/<pkg>/` grandchild directories that
//! exist on disk (any environment, not just `dev`) so that `prod` builds
//! are also visible. If nothing is built yet we report the canonical `dev`
//! path so callers have a watch target.
//!
//! ## Source dir
//!
//! Always `src/`. Gleam projects have a single source root by convention.

use std::path::Path;

use crate::error::{ProjectError, io_err};
use crate::types::{App, BeamDir, BuildTool, GleamArtefactDir, Project, SourceRoot};

/// Detect a Gleam project at `root`.
///
/// Returns `Ok(Some(project))` when `gleam.toml` is present and parseable.
/// Returns `Ok(None)` when `gleam.toml` is absent.
/// Returns `Err(GleamConfigParse)` when `gleam.toml` is present but unparseable.
/// Returns `Err(Io)` when `gleam.toml` is present but unreadable.
pub fn detect_gleam(root: &Path) -> Result<Option<Project>, ProjectError> {
    let toml_path = root.join("gleam.toml");
    if !toml_path.is_file() {
        return Ok(None);
    }

    let content = std::fs::read_to_string(&toml_path).map_err(|e| io_err(toml_path.clone(), e))?;

    // Parse `gleam.toml`. A parse failure is a hard error: the file exists
    // but is malformed.
    let pkg_name = match parse_gleam_toml(&content)? {
        Some(name) => name,
        None => {
            // `name` key absent -- fall back to the directory name. If the
            // directory name is non-UTF-8 we cannot form a valid name and
            // must fail loud (same posture as Mix / rebar3).
            root.file_name()
                .and_then(|n| n.to_str())
                .map(str::to_string)
                .ok_or_else(|| ProjectError::GleamAppNameUnknown {
                    dir: root.to_path_buf(),
                })?
        }
    };

    let build_dir = root.join("build");
    let envs = discover_build_envs(&build_dir, &pkg_name)?;

    let mut beam_dirs = Vec::new();
    let mut gleam_artefact_dirs = Vec::new();

    if envs.is_empty() {
        // No build yet -- provide the canonical `dev` paths as watch targets.
        let base = build_dir.join("dev").join("erlang").join(&pkg_name);
        beam_dirs.push(BeamDir {
            path: base.join("ebin"),
            app: pkg_name.clone(),
        });
        gleam_artefact_dirs.push(GleamArtefactDir {
            path: base.join("_gleam_artefacts"),
            app: Some(pkg_name.clone()),
        });
    } else {
        for env_name in &envs {
            let base = build_dir.join(env_name).join("erlang").join(&pkg_name);
            beam_dirs.push(BeamDir {
                path: base.join("ebin"),
                app: pkg_name.clone(),
            });
            gleam_artefact_dirs.push(GleamArtefactDir {
                path: base.join("_gleam_artefacts"),
                app: Some(pkg_name.clone()),
            });
        }
    }

    Ok(Some(Project {
        name: pkg_name.clone(),
        root: root.to_path_buf(),
        build_tool: BuildTool::Gleam,
        apps: vec![App {
            name: pkg_name.clone(),
            root: root.to_path_buf(),
        }],
        deps: Vec::new(),
        source_roots: vec![SourceRoot {
            path: root.join("src"),
            app: Some(pkg_name),
        }],
        beam_dirs,
        gleam_artefact_dirs,
    }))
}

// -- internal helpers ---------------------------------------------------------

/// Parse `gleam.toml` and return the `name` field if present.
///
/// Returns `Err(GleamConfigParse)` when the content is not valid TOML.
/// Returns `Ok(None)` when the TOML is valid but the `name` key is absent
/// (caller falls back to directory name).
fn parse_gleam_toml(content: &str) -> Result<Option<String>, ProjectError> {
    let table: toml::Table =
        content
            .parse()
            .map_err(|e: toml::de::Error| ProjectError::GleamConfigParse {
                detail: e.to_string(),
            })?;
    Ok(table
        .get("name")
        .and_then(|v| v.as_str())
        .map(str::to_string))
}

/// Discover build environment names by scanning `build/*/erlang/<pkg>/`.
///
/// Returns sorted names so output is deterministic across runs.
/// Returns `Err(ProjectError::Io)` if the `build/` directory exists but
/// cannot be read (permission denied, etc.) -- callers can distinguish
/// "no build yet" (`build/` absent) from an I/O failure.
fn discover_build_envs(build_dir: &Path, pkg_name: &str) -> Result<Vec<String>, ProjectError> {
    if !build_dir.is_dir() {
        return Ok(Vec::new());
    }

    let rd = std::fs::read_dir(build_dir).map_err(|e| io_err(build_dir.to_path_buf(), e))?;

    let mut envs = Vec::new();
    for entry in rd.flatten() {
        let path = entry.path();
        if !path.is_dir() {
            continue;
        }
        let env_name = match path.file_name().and_then(|n| n.to_str()) {
            Some(n) => n.to_string(),
            None => continue,
        };
        if env_name.starts_with('.') {
            continue;
        }
        // Confirm `erlang/<pkg>` exists under this env to avoid false positives
        // from unrelated directories.
        if path.join("erlang").join(pkg_name).is_dir() {
            envs.push(env_name);
        }
    }

    envs.sort();
    Ok(envs)
}

// -- unit tests ---------------------------------------------------------------

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    // parse_gleam_toml ---------------------------------------------------------

    #[test]
    fn parse_gleam_toml_basic() {
        let src = "name = \"hello_world\"\nversion = \"1.0.0\"\n";
        assert_eq!(
            parse_gleam_toml(src).unwrap(),
            Some("hello_world".to_string())
        );
    }

    #[test]
    fn parse_gleam_toml_name_missing_key() {
        let src = "version = \"1.0.0\"\n";
        assert_eq!(parse_gleam_toml(src).unwrap(), None);
    }

    #[test]
    fn parse_gleam_toml_invalid_toml() {
        let src = "name = [not valid toml\n";
        assert!(matches!(
            parse_gleam_toml(src),
            Err(ProjectError::GleamConfigParse { .. })
        ));
    }

    // detect_gleam -------------------------------------------------------------

    #[test]
    fn detect_gleam_absent() {
        let dir = tempfile::tempdir().unwrap();
        assert!(detect_gleam(dir.path()).unwrap().is_none());
    }

    #[test]
    fn detect_gleam_no_build_dir() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("gleam.toml"),
            "name = \"my_pkg\"\nversion = \"0.1.0\"\n",
        )
        .unwrap();

        let project = detect_gleam(dir.path()).unwrap().unwrap();
        assert_eq!(project.name, "my_pkg");
        assert_eq!(project.build_tool, BuildTool::Gleam);
        assert_eq!(project.apps.len(), 1);
        assert_eq!(project.source_roots.len(), 1);
        assert_eq!(project.source_roots[0].path, dir.path().join("src"));
        // Canonical dev path as watch target.
        assert_eq!(project.beam_dirs.len(), 1);
        assert_eq!(
            project.beam_dirs[0].path,
            dir.path()
                .join("build")
                .join("dev")
                .join("erlang")
                .join("my_pkg")
                .join("ebin")
        );
        assert_eq!(project.gleam_artefact_dirs.len(), 1);
        assert_eq!(
            project.gleam_artefact_dirs[0].path,
            dir.path()
                .join("build")
                .join("dev")
                .join("erlang")
                .join("my_pkg")
                .join("_gleam_artefacts")
        );
    }

    #[test]
    fn detect_gleam_with_dev_build() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("gleam.toml"),
            "name = \"my_pkg\"\nversion = \"0.1.0\"\n",
        )
        .unwrap();

        let pkg_build = dir
            .path()
            .join("build")
            .join("dev")
            .join("erlang")
            .join("my_pkg");
        std::fs::create_dir_all(pkg_build.join("ebin")).unwrap();
        std::fs::create_dir_all(pkg_build.join("_gleam_artefacts")).unwrap();

        let project = detect_gleam(dir.path()).unwrap().unwrap();
        assert_eq!(project.beam_dirs.len(), 1);
        assert_eq!(project.gleam_artefact_dirs.len(), 1);
        assert_eq!(project.beam_dirs[0].path, pkg_build.join("ebin"));
        assert_eq!(
            project.gleam_artefact_dirs[0].path,
            pkg_build.join("_gleam_artefacts")
        );
    }

    #[test]
    fn detect_gleam_with_multiple_envs() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("gleam.toml"),
            "name = \"my_pkg\"\nversion = \"0.1.0\"\n",
        )
        .unwrap();

        for env in &["dev", "prod"] {
            let pkg_build = dir
                .path()
                .join("build")
                .join(env)
                .join("erlang")
                .join("my_pkg");
            std::fs::create_dir_all(pkg_build.join("ebin")).unwrap();
        }

        let project = detect_gleam(dir.path()).unwrap().unwrap();
        assert_eq!(project.beam_dirs.len(), 2);
        assert_eq!(project.gleam_artefact_dirs.len(), 2);

        let env_names: Vec<_> = project
            .beam_dirs
            .iter()
            .filter_map(|b| {
                b.path
                    .parent()? // ebin -> <pkg>
                    .parent()? // <pkg> -> erlang
                    .parent()? // erlang -> <env>
                    .file_name()?
                    .to_str()
                    .map(str::to_string)
            })
            .collect();
        assert!(env_names.contains(&"dev".to_string()));
        assert!(env_names.contains(&"prod".to_string()));
    }

    #[test]
    fn detect_gleam_fallback_name_from_dir() {
        let dir = tempfile::tempdir().unwrap();
        // gleam.toml without `name`.
        std::fs::write(dir.path().join("gleam.toml"), "version = \"0.1.0\"\n").unwrap();

        let project = detect_gleam(dir.path()).unwrap().unwrap();
        // Falls back to dir name -- just check it is non-empty.
        assert!(!project.name.is_empty());
    }

    #[test]
    fn detect_gleam_malformed_toml_returns_error() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("gleam.toml"), "name = [not valid\n").unwrap();

        let err = detect_gleam(dir.path()).unwrap_err();
        assert!(matches!(err, ProjectError::GleamConfigParse { .. }));
    }
}
