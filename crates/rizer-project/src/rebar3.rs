//! rebar3 project detection (`rebar.config`).
//!
//! Recognises single-app and multi-app rebar3 projects. Does not invoke
//! rebar3 or the Erlang VM; all discovery is filesystem + heuristic string
//! scan of `rebar.config` and `src/*.app.src`.
//!
//! ## App name heuristic (single-app, in order)
//!
//! 1. `{app_name, my_app}.` in `rebar.config`.
//! 2. `{application, my_app, [...]}` in `src/*.app.src`.
//! 3. Directory name fallback.
//!
//! ## Multi-app detection heuristic
//!
//! Either `apps_dirs` or `libs_dirs` appearing in `rebar.config`, OR
//! an `apps/` subdirectory existing at the project root.
//!
//! ## Source and BEAM dirs
//!
//! Single-app:
//!   source roots = `["src", "include"]`
//!   beam dirs    = `["_build/default/lib/<app>/ebin"]`
//!
//! Multi-app:
//!   source roots = `["src", "include"]` per app under `apps/`
//!   beam dirs    = one per app under `apps/`

use std::path::Path;

use crate::error::{ProjectError, io_err};
use crate::types::{App, BeamDir, BuildTool, Project, SourceRoot};

/// Detect a rebar3 project at `root`.
///
/// Returns `Ok(Some(project))` when `rebar.config` is present.
/// Returns `Ok(None)` when `rebar.config` is absent (not a rebar3 project).
/// Returns `Err(_)` when `rebar.config` is present but cannot be read.
pub fn detect_rebar3(root: &Path) -> Result<Option<Project>, ProjectError> {
    let rebar_config = root.join("rebar.config");
    if !rebar_config.is_file() {
        return Ok(None);
    }

    let content =
        std::fs::read_to_string(&rebar_config).map_err(|e| io_err(rebar_config.clone(), e))?;

    let is_multi = sniff_multi_app(root, &content);

    let project = if is_multi {
        load_multi_app(root)?
    } else {
        load_single_app(root, &content)?
    };

    Ok(Some(project))
}

// -- internal helpers ---------------------------------------------------------

/// Multi-app if `apps_dirs` or `libs_dirs` appears in `rebar.config` OR an
/// `apps/` subdirectory exists at the project root.
fn sniff_multi_app(root: &Path, content: &str) -> bool {
    content.contains("apps_dirs") || content.contains("libs_dirs") || root.join("apps").is_dir()
}

/// Scan `rebar.config` for `{app_name, <name>}.` at the top level.
fn sniff_app_name_from_config(content: &str) -> Option<String> {
    for line in content.lines() {
        let trimmed = line.trim();
        if let Some(rest) = trimmed.strip_prefix("{app_name,") {
            let name = rest
                .trim()
                .trim_end_matches("}.")
                .trim_end_matches('}')
                .trim()
                .to_string();
            if !name.is_empty() && name.chars().all(|c| c.is_alphanumeric() || c == '_') {
                return Some(name);
            }
        }
    }
    None
}

/// Scan `src/*.app.src` for the application name in
/// `{application, <name>, [...]}`.
fn sniff_app_name_from_app_src(src_dir: &Path) -> Option<String> {
    let rd = std::fs::read_dir(src_dir).ok()?;
    for entry in rd.flatten() {
        let path = entry.path();
        // Match files like `my_app.app.src`: extension is `src`, stem ends with `.app`.
        if path.extension().and_then(|e| e.to_str()) == Some("src")
            && path
                .file_stem()
                .and_then(|s| s.to_str())
                .map(|s| s.ends_with(".app"))
                .unwrap_or(false)
            && let Ok(content) = std::fs::read_to_string(&path)
            && let Some(name) = parse_app_tuple_name(&content)
        {
            return Some(name);
        }
    }
    None
}

/// Pull the atom name from `{application, <name>, [...]}`.
///
/// Iterates lines and skips those whose first non-whitespace character is `%`
/// (Erlang line comment) so a commented-out `% {application, old_app, ...}.`
/// above the live tuple does not shadow the real declaration.
fn parse_app_tuple_name(content: &str) -> Option<String> {
    for line in content.lines() {
        if line.trim_start().starts_with('%') {
            continue;
        }
        let Some(idx) = line.find("{application,") else {
            continue;
        };
        let rest = &line[idx + "{application,".len()..];
        let name = rest
            .split_whitespace()
            .next()?
            .trim_end_matches(',')
            .trim_end_matches('}')
            .trim()
            .to_string();
        if !name.is_empty() && name.chars().all(|c| c.is_alphanumeric() || c == '_') {
            return Some(name);
        }
    }
    None
}

fn dir_name_str(path: &Path) -> Option<String> {
    path.file_name()?.to_str().map(str::to_string)
}

/// Resolve the app name for a single-app project. Priority:
/// 1. `{app_name, ...}` in rebar.config
/// 2. `{application, ...}` in src/*.app.src
/// 3. Directory name
///
/// Returns `Err(Rebar3AppNameUnknown)` only when all three fail (non-UTF-8
/// directory name).
fn resolve_app_name(root: &Path, config_content: &str) -> Result<String, ProjectError> {
    if let Some(name) = sniff_app_name_from_config(config_content) {
        return Ok(name);
    }
    if let Some(name) = sniff_app_name_from_app_src(&root.join("src")) {
        return Ok(name);
    }
    dir_name_str(root).ok_or_else(|| ProjectError::Rebar3AppNameUnknown {
        root: root.to_path_buf(),
    })
}

fn load_single_app(root: &Path, config_content: &str) -> Result<Project, ProjectError> {
    let name = resolve_app_name(root, config_content)?;

    Ok(Project {
        name: name.clone(),
        root: root.to_path_buf(),
        build_tool: BuildTool::Rebar3,
        apps: vec![App {
            name: name.clone(),
            root: root.to_path_buf(),
        }],
        deps: Vec::new(),
        source_roots: vec![
            SourceRoot {
                path: root.join("src"),
                app: Some(name.clone()),
            },
            SourceRoot {
                path: root.join("include"),
                app: Some(name.clone()),
            },
        ],
        beam_dirs: vec![BeamDir {
            path: root
                .join("_build")
                .join("default")
                .join("lib")
                .join(&name)
                .join("ebin"),
            app: Some(name),
        }],
        gleam_artefact_dirs: Vec::new(),
    })
}

fn load_multi_app(root: &Path) -> Result<Project, ProjectError> {
    let apps_dir = root.join("apps");

    // Umbrella project name falls back to directory name of the root.
    let project_name = dir_name_str(root).ok_or_else(|| ProjectError::Rebar3AppNameUnknown {
        root: root.to_path_buf(),
    })?;

    let mut apps = Vec::new();
    let mut source_roots = Vec::new();
    let mut beam_dirs = Vec::new();

    if apps_dir.is_dir() {
        let mut entries = std::fs::read_dir(&apps_dir)
            .map_err(|e| io_err(apps_dir.clone(), e))?
            .collect::<Result<Vec<_>, _>>()
            .map_err(|e| io_err(apps_dir.clone(), e))?;
        entries.sort_by_key(|e| e.file_name());

        for entry in entries {
            let entry_path = entry.path();
            if !entry_path.is_dir() {
                continue;
            }
            let dir_str = match dir_name_str(&entry_path) {
                Some(s) => s,
                None => continue,
            };
            if dir_str.starts_with('.') {
                continue;
            }

            // Resolve: child rebar.config -> app.src -> dir name.
            let child_rebar = entry_path.join("rebar.config");
            let app_name: String = child_rebar
                .is_file()
                .then(|| {
                    std::fs::read_to_string(&child_rebar)
                        .ok()
                        .and_then(|c| sniff_app_name_from_config(&c))
                })
                .flatten()
                .or_else(|| sniff_app_name_from_app_src(&entry_path.join("src")))
                .unwrap_or_else(|| dir_str.clone());

            apps.push(App {
                name: app_name.clone(),
                root: entry_path.clone(),
            });

            source_roots.push(SourceRoot {
                path: entry_path.join("src"),
                app: Some(app_name.clone()),
            });
            source_roots.push(SourceRoot {
                path: entry_path.join("include"),
                app: Some(app_name.clone()),
            });

            // rebar3 builds into `_build/default/lib/<dir_name>/ebin`.
            beam_dirs.push(BeamDir {
                path: root
                    .join("_build")
                    .join("default")
                    .join("lib")
                    .join(&dir_str)
                    .join("ebin"),
                app: Some(app_name),
            });
        }
    }

    Ok(Project {
        name: project_name,
        root: root.to_path_buf(),
        build_tool: BuildTool::Rebar3,
        apps,
        deps: Vec::new(),
        source_roots,
        beam_dirs,
        gleam_artefact_dirs: Vec::new(),
    })
}

// -- unit tests ---------------------------------------------------------------

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    // parse_app_tuple_name -----------------------------------------------------

    #[test]
    fn parse_app_tuple_name_basic() {
        let src = "{application, my_app, [\n  {vsn, \"1.0.0\"}\n]}.\n";
        assert_eq!(parse_app_tuple_name(src), Some("my_app".to_string()));
    }

    #[test]
    fn parse_app_tuple_name_missing() {
        let src = "{erl_opts, [debug_info]}.\n";
        assert_eq!(parse_app_tuple_name(src), None);
    }

    #[test]
    fn parse_app_tuple_name_comment_before_real_tuple() {
        // A commented-out `% {application, old_app, ...}.` must not shadow
        // the real `{application, new_app, [...]}` below it.
        let src = "% {application, old_app, [{vsn, \"0.1.0\"}]}.\n{application, new_app, [\n  {vsn, \"1.0.0\"}\n]}.\n";
        assert_eq!(parse_app_tuple_name(src), Some("new_app".to_string()));
    }

    #[test]
    fn parse_app_tuple_name_only_comment_returns_none() {
        // Only a comment line -- no live declaration -- must return None.
        let src = "% {application, ghost_app, [{vsn, \"0.1.0\"}]}.\n{erl_opts, [debug_info]}.\n";
        assert_eq!(parse_app_tuple_name(src), None);
    }

    // sniff_app_name_from_config -----------------------------------------------

    #[test]
    fn sniff_app_name_from_config_basic() {
        let src = "{app_name, my_app}.\n{erl_opts, [debug_info]}.\n";
        assert_eq!(sniff_app_name_from_config(src), Some("my_app".to_string()));
    }

    #[test]
    fn sniff_app_name_from_config_missing() {
        let src = "{erl_opts, [debug_info]}.\n";
        assert_eq!(sniff_app_name_from_config(src), None);
    }

    // detect_rebar3 ------------------------------------------------------------

    #[test]
    fn detect_rebar3_absent() {
        let dir = tempfile::tempdir().unwrap();
        assert!(detect_rebar3(dir.path()).unwrap().is_none());
    }

    #[test]
    fn detect_rebar3_single_app_fallback_dir_name() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("rebar.config"),
            "{erl_opts, [debug_info]}.\n",
        )
        .unwrap();

        let project = detect_rebar3(dir.path()).unwrap().unwrap();
        assert_eq!(project.build_tool, BuildTool::Rebar3);
        assert_eq!(project.apps.len(), 1);
        assert!(!project.apps[0].name.is_empty());
        assert_eq!(project.source_roots.len(), 2);
        assert!(project.source_roots.iter().any(|r| r.path.ends_with("src")));
        assert!(
            project
                .source_roots
                .iter()
                .any(|r| r.path.ends_with("include"))
        );
        assert_eq!(project.beam_dirs.len(), 1);
    }

    #[test]
    fn detect_rebar3_single_app_explicit_name_from_app_src() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("rebar.config"),
            "{erl_opts, [debug_info]}.\n",
        )
        .unwrap();

        let src_dir = dir.path().join("src");
        std::fs::create_dir(&src_dir).unwrap();
        std::fs::write(
            src_dir.join("my_lib.app.src"),
            "{application, my_lib, [{vsn, \"1.0.0\"}]}.\n",
        )
        .unwrap();

        let project = detect_rebar3(dir.path()).unwrap().unwrap();
        assert_eq!(project.apps[0].name, "my_lib");
        assert_eq!(
            project.beam_dirs[0].path,
            dir.path()
                .join("_build")
                .join("default")
                .join("lib")
                .join("my_lib")
                .join("ebin")
        );
    }

    #[test]
    fn detect_rebar3_multi_app_via_apps_dir() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("rebar.config"),
            "{erl_opts, [debug_info]}.\n",
        )
        .unwrap();

        for app in &["core", "web"] {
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
        let names: Vec<&str> = project.apps.iter().map(|a| a.name.as_str()).collect();
        assert!(names.contains(&"core"));
        assert!(names.contains(&"web"));
        // 2 apps * 2 source roots each.
        assert_eq!(project.source_roots.len(), 4);
        assert_eq!(project.beam_dirs.len(), 2);
    }

    #[test]
    fn detect_rebar3_multi_app_via_apps_dirs_key_no_dir() {
        // apps_dirs key present, no apps/ dir -- multi-app but no children.
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("rebar.config"),
            "{apps_dirs, [\"apps/*\"]}.\n",
        )
        .unwrap();

        let project = detect_rebar3(dir.path()).unwrap().unwrap();
        assert!(project.apps.is_empty());
    }
}
