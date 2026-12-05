//! Gleam project detection (`gleam.toml`).
//!
//! Parses `gleam.toml` via the `toml` crate to extract the `name` field and
//! the declared dependencies (`[dependencies]` / `[dev-dependencies]`).
//! Does not invoke the Gleam toolchain; all discovery is filesystem.
//!
//! ## Build environments
//!
//! Gleam defaults to the `dev` environment. Artefacts live at:
//!   `build/<env>/erlang/<pkg>/ebin`
//!   `build/<env>/erlang/<pkg>/_gleam_artefacts`
//!
//! We enumerate the environments under `build/` (any environment, not just
//! `dev`) so that `prod` builds are also visible. An environment counts
//! when its name is UTF-8 and not hidden (no leading `.`), it is a
//! directory, and `build/<env>/erlang/<pkg>/` is a directory. The reported
//! `ebin` and `_gleam_artefacts` paths sit under those environments and
//! need not exist yet. If no environment qualifies we report the canonical
//! `dev` paths so callers have a watch target.
//!
//! ## Source dir
//!
//! Always `src/`. Gleam projects have a single source root by convention.

use std::path::{Path, PathBuf};

use super::error::{ProjectError, io_err, metadata_or_none};
use super::types::{
    App, BeamDir, BuildTool, Dep, DepSource, GleamArtefactDir, Project, SourceRoot,
};

/// Detect a Gleam project at `root`.
///
/// Returns `Ok(Some(project))` when `gleam.toml` is present and parseable.
/// Returns `Ok(None)` when `gleam.toml` is absent.
/// Returns `Err(GleamConfigParse)` when `gleam.toml` is present but unparseable.
/// Returns `Err(Io)` when `gleam.toml` is present but unreadable.
pub fn detect_gleam(root: &Path) -> Result<Option<Project>, ProjectError> {
    let toml_path = root.join("gleam.toml");
    let Some(meta) = metadata_or_none(&toml_path)? else {
        return Ok(None);
    };
    if !meta.is_file() {
        // A deliberate non-file (e.g. a directory named gleam.toml) is
        // not a Gleam project.
        return Ok(None);
    }

    let content = std::fs::read_to_string(&toml_path).map_err(|e| io_err(toml_path.clone(), e))?;

    // Parse `gleam.toml`. A parse failure is a hard error: the file exists
    // but is malformed.
    let table: toml::Table = content
        .parse()
        .map_err(|source| ProjectError::GleamConfigParse {
            path: toml_path.clone(),
            source,
        })?;

    let pkg_name = match table.get("name").and_then(|v| v.as_str()) {
        Some(name) => name.to_string(),
        None => {
            // `name` absent or not a string: fall back to the UTF-8 basename
            // of the supplied `root`. This is a discovery heuristic, not
            // schema validation; the Gleam toolchain reports a malformed
            // `name` itself. A root with no UTF-8 basename (such as `.` or a
            // non-UTF-8 name) fails loud (same posture as Mix / rebar3).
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
        deps: parse_deps(&table),
        source_roots: vec![SourceRoot {
            path: root.join("src"),
            app: Some(pkg_name),
        }],
        beam_dirs,
        gleam_artefact_dirs,
    }))
}

// -- internal helpers ---------------------------------------------------------

/// Discover build environment names by scanning `build/*/erlang/<pkg>/`.
///
/// Returns sorted names so output is deterministic across runs.
/// Returns `Err(ProjectError::Io)` when metadata cannot be read: the
/// `build/` directory or an entry inside it exists but is unreadable
/// (permission denied, I/O error). Callers can distinguish "no build
/// yet" (`build/` absent) from an I/O failure.
fn discover_build_envs(build_dir: &Path, pkg_name: &str) -> Result<Vec<String>, ProjectError> {
    let Some(build_meta) = metadata_or_none(build_dir)? else {
        return Ok(Vec::new());
    };
    if !build_meta.is_dir() {
        return Ok(Vec::new());
    }

    let rd = std::fs::read_dir(build_dir).map_err(|e| io_err(build_dir.to_path_buf(), e))?;

    let mut envs = Vec::new();
    for entry in rd {
        let entry = entry.map_err(|e| io_err(build_dir.to_path_buf(), e))?;
        let path = entry.path();
        // Filter by name before any metadata call: hidden entries and
        // non-UTF-8 names are skipped without statting them, so a broken
        // symlink named `.foo` cannot abort discovery.
        let env_name = match path.file_name().and_then(|n| n.to_str()) {
            Some(n) => n.to_string(),
            None => continue,
        };
        if env_name.starts_with('.') {
            continue;
        }
        let Some(env_meta) = metadata_or_none(&path)? else {
            continue;
        };
        if !env_meta.is_dir() {
            continue;
        }
        // Confirm `erlang/<pkg>` exists under this env to avoid false
        // positives from unrelated directories.
        if metadata_or_none(&path.join("erlang").join(pkg_name))?.is_some_and(|m| m.is_dir()) {
            envs.push(env_name);
        }
    }

    envs.sort();
    Ok(envs)
}

// -- dependency extraction ----------------------------------------------------

/// Extract declared dependencies from the `[dependencies]` and
/// `[dev-dependencies]` tables of `gleam.toml`.
///
/// Each entry's value is one of:
///
/// - A version-requirement string: `gleam_stdlib = ">= 0.34.0 and < 2.0.0"`.
/// - A registry inline-table: `foo = { version = ">= 1.0.0 and < 2.0.0" }`.
/// - A path inline-table: `foo = { path = "../foo" }`.
/// - A git inline-table: `foo = { git = "url", ref = "v1.0" }`.
///
/// A section that is not a table, and an entry value that is neither a
/// string nor a table (a number, array, or boolean), is skipped without a
/// warning: Gleam itself rejects such a manifest. An inline table with none
/// of `version`, `path`, or `git` as a string is reported as
/// [`DepSource::Unknown`].
///
/// Dev-dependencies are included: a tool builder enumerating "what this
/// project declares" wants both. The `Dep` shape does not carry a dev /
/// runtime flag; both kinds are returned in the same list.
///
/// Entries are returned sorted by name for deterministic output (TOML tables
/// have no inherent order).
fn parse_deps(table: &toml::Table) -> Vec<Dep> {
    let mut deps = Vec::new();
    for section in ["dependencies", "dev-dependencies"] {
        if let Some(toml::Value::Table(t)) = table.get(section) {
            for (name, value) in t {
                if let Some(dep) = dep_from_value(name, value) {
                    deps.push(dep);
                }
            }
        }
    }
    deps.sort_by(|a, b| a.name.cmp(&b.name));
    deps
}

/// Interpret one `[dependencies]` entry as a [`Dep`].
fn dep_from_value(name: &str, value: &toml::Value) -> Option<Dep> {
    match value {
        // Version-requirement string.
        toml::Value::String(req) => Some(Dep {
            name: name.to_string(),
            requirement: Some(req.clone()),
            source: DepSource::Registry,
            root: None,
        }),
        // Inline table: path or git source.
        toml::Value::Table(t) => {
            if let Some(req) = t.get("version").and_then(|v| v.as_str()) {
                return Some(Dep {
                    name: name.to_string(),
                    requirement: Some(req.to_string()),
                    source: DepSource::Registry,
                    root: None,
                });
            }
            if let Some(p) = t.get("path").and_then(|v| v.as_str()) {
                return Some(Dep {
                    name: name.to_string(),
                    requirement: None,
                    source: DepSource::Path(PathBuf::from(p)),
                    root: None,
                });
            }
            if let Some(url) = t.get("git").and_then(|v| v.as_str()) {
                let reference = t.get("ref").and_then(|v| v.as_str()).map(str::to_string);
                return Some(Dep {
                    name: name.to_string(),
                    requirement: None,
                    source: DepSource::Git {
                        url: url.to_string(),
                        reference,
                    },
                    root: None,
                });
            }
            // An inline table whose keys we do not recognise. Surface it with
            // the unknown source so the dep is not silently dropped. The tag
            // is one key from the table (empty for `{}`); it records what was
            // written, not a source kind Gleam knows.
            let tag = t.keys().next().cloned().unwrap_or_default();
            Some(Dep {
                name: name.to_string(),
                requirement: None,
                source: DepSource::Unknown(tag),
                root: None,
            })
        }
        // Any other value shape (number, array, bool) is not a valid Gleam
        // dependency declaration; skip it.
        _ => None,
    }
}

// -- unit tests ---------------------------------------------------------------

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    // parse_deps ---------------------------------------------------------------

    fn deps_of(src: &str) -> Vec<Dep> {
        let table: toml::Table = src.parse().unwrap();
        parse_deps(&table)
    }

    #[test]
    fn parse_deps_version_requirement() {
        let deps = deps_of("[dependencies]\ngleam_stdlib = \">= 0.34.0 and < 2.0.0\"\n");
        assert_eq!(deps.len(), 1);
        assert_eq!(deps[0].name, "gleam_stdlib");
        assert_eq!(
            deps[0].requirement.as_deref(),
            Some(">= 0.34.0 and < 2.0.0")
        );
        assert_eq!(deps[0].source, DepSource::Registry);
    }

    #[test]
    fn parse_deps_registry_inline_table() {
        let deps = deps_of("[dependencies]\nfoo = { version = \">= 1.0.0 and < 2.0.0\" }\n");
        assert_eq!(deps.len(), 1);
        assert_eq!(deps[0].name, "foo");
        assert_eq!(deps[0].requirement.as_deref(), Some(">= 1.0.0 and < 2.0.0"));
        assert_eq!(deps[0].source, DepSource::Registry);
    }

    #[test]
    fn parse_deps_path_inline_table() {
        let deps = deps_of("[dependencies]\nfoo = { path = \"../foo\" }\n");
        assert_eq!(deps.len(), 1);
        assert_eq!(deps[0].source, DepSource::Path(PathBuf::from("../foo")));
        assert!(deps[0].requirement.is_none());
    }

    #[test]
    fn parse_deps_git_inline_table() {
        let deps = deps_of("[dependencies]\nfoo = { git = \"https://x/y.git\", ref = \"v1.0\" }\n");
        assert_eq!(
            deps[0].source,
            DepSource::Git {
                url: "https://x/y.git".to_string(),
                reference: Some("v1.0".to_string()),
            }
        );
    }

    #[test]
    fn parse_deps_includes_dev_dependencies() {
        let deps =
            deps_of("[dependencies]\nfoo = \"1.0\"\n[dev-dependencies]\ngleeunit = \"1.0\"\n");
        let names: Vec<&str> = deps.iter().map(|d| d.name.as_str()).collect();
        assert!(names.contains(&"foo"));
        assert!(names.contains(&"gleeunit"));
    }

    #[test]
    fn parse_deps_empty_when_no_section() {
        assert!(deps_of("name = \"x\"\nversion = \"1.0\"\n").is_empty());
    }

    #[test]
    fn parse_deps_sorted_by_name() {
        let deps = deps_of("[dependencies]\nzeta = \"1.0\"\nalpha = \"2.0\"\n");
        assert_eq!(deps[0].name, "alpha");
        assert_eq!(deps[1].name, "zeta");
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
        // A missing `name` and a non-string `name` both fall back to the
        // directory basename.
        for manifest in ["version = \"0.1.0\"\n", "name = 1\n"] {
            let dir = tempfile::tempdir().unwrap();
            std::fs::write(dir.path().join("gleam.toml"), manifest).unwrap();

            let project = detect_gleam(dir.path()).unwrap().unwrap();
            let basename = dir.path().file_name().unwrap().to_str().unwrap();
            assert_eq!(project.name, basename, "manifest {manifest:?}");
        }
    }

    #[test]
    fn detect_gleam_malformed_toml_returns_error() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("gleam.toml"), "name = [not valid\n").unwrap();

        let err = detect_gleam(dir.path()).unwrap_err();
        let toml_path = dir.path().join("gleam.toml");
        assert!(
            matches!(&err, ProjectError::GleamConfigParse { path, .. } if *path == toml_path),
            "expected GleamConfigParse for {toml_path:?}, got {err:?}"
        );
        assert!(std::error::Error::source(&err).is_some());
    }
}
