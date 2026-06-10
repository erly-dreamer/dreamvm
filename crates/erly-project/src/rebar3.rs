//! rebar3 project detection (`rebar.config`).
//!
//! Recognises single-app and multi-app rebar3 projects. Does not invoke
//! rebar3 or the Erlang VM; all discovery is filesystem + heuristic string
//! scan of `rebar.config` and `src/*.app.src`.
//!
//! ## App name heuristic (single-app, in order)
//!
//! 1. `{application, my_app, [...]}` in `src/*.app.src`.
//! 2. Directory name fallback.
//!
//! rebar3 derives the app name exclusively from `.app.src` per
//! `rebar_app_discover.erl::create_app_info/3`; `{app_name, _}` is not a
//! recognised `rebar.config` key and is not used as a heuristic here.
//!
//! ## Multi-app detection heuristic
//!
//! `project_app_dirs` appearing in `rebar.config` (the canonical rebar3 key;
//! see `rebar_dir:project_app_dirs/2`), OR an `apps/` subdirectory existing
//! at the project root.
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

/// Multi-app if `project_app_dirs` appears on a non-comment line in
/// `rebar.config` OR an `apps/` subdirectory exists at the project root.
///
/// `project_app_dirs` is the canonical rebar3 multi-app config key
/// (`rebar_dir:project_app_dirs/2`; default `["apps/*", "lib/*", "."]`).
///
/// Lines whose first non-whitespace character is `%` (Erlang line comment)
/// are excluded, mirroring the comment-skip in `parse_app_tuple_name`.
fn sniff_multi_app(root: &Path, content: &str) -> bool {
    let key_present = content
        .lines()
        .filter(|l| !l.trim_start().starts_with('%'))
        .any(|l| l.contains("project_app_dirs"));
    key_present || root.join("apps").is_dir()
}

/// Scan `src/*.app.src` for the application name in
/// `{application, <name>, [...]}`.
///
/// Returns `None` when:
/// - `src_dir` does not exist (normal for a project without a `src/` dir yet).
/// - `src_dir` is not readable (I/O error -- graceful degradation; the caller
///   falls back to the directory name, which is the correct rebar3 fallback
///   for the vast majority of projects).
/// - No `.app.src` file is found or none contains an `{application, ...}` tuple.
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
///
/// Accepts both unquoted atoms (`my_app`) and Erlang quoted atoms
/// (`'My-App'`, `'my_app@host'`). Quoted atoms may contain any character
/// except a closing single-quote; the surrounding quotes are stripped.
/// Unquoted atoms are validated to contain only alphanumeric characters and
/// underscores (the set `file:consult/1` emits for bare atom literals).
fn parse_app_tuple_name(content: &str) -> Option<String> {
    for line in content.lines() {
        if line.trim_start().starts_with('%') {
            continue;
        }
        let Some(idx) = line.find("{application,") else {
            continue;
        };
        let rest = &line[idx + "{application,".len()..];
        let candidate = rest
            .split_whitespace()
            .next()?
            .trim_end_matches(',')
            .trim_end_matches('}')
            .trim();

        // Quoted atom: `'...'`. Extract the content between the quotes,
        // honoring `\'` escape sequences (Erlang allows escaped single-quotes
        // inside quoted atoms, e.g. `'It\'s_Mine'` is the atom `It's_Mine`).
        if let Some(inner) = candidate.strip_prefix('\'') {
            let end = find_closing_quote(inner)?;
            let raw = &inner[..end];
            // Unescape `\'` -> `'`.
            let name = raw.replace("\\'", "'");
            if !name.is_empty() {
                return Some(name);
            }
            continue;
        }

        // Unquoted atom: alphanumeric + underscore only.
        if !candidate.is_empty() && candidate.chars().all(|c| c.is_alphanumeric() || c == '_') {
            return Some(candidate.to_string());
        }
    }
    None
}

/// Find the byte offset of the unescaped closing `'` in `s`.
///
/// `s` is the content *after* the opening quote has been stripped.
/// An escaped quote `\'` does NOT terminate the atom; scan past it.
/// Returns `None` if no unescaped `'` is found.
fn find_closing_quote(s: &str) -> Option<usize> {
    let bytes = s.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'\\' {
            // Skip the escape character and the character it escapes.
            i += 2;
        } else if bytes[i] == b'\'' {
            return Some(i);
        } else {
            i += 1;
        }
    }
    None
}

fn dir_name_str(path: &Path) -> Option<String> {
    path.file_name()?.to_str().map(str::to_string)
}

/// Resolve the app name for a single-app project. Priority:
/// 1. `{application, ...}` in src/*.app.src
/// 2. Directory name
///
/// Returns `Err(Rebar3AppNameUnknown)` only when both fail (non-UTF-8
/// directory name).
fn resolve_app_name(root: &Path, _config_content: &str) -> Result<String, ProjectError> {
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
            app: name,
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

            // Resolve: app.src -> dir name. rebar3 derives app name from
            // .app.src exclusively; {app_name, _} in rebar.config is not
            // a recognised key.
            let app_name: String = sniff_app_name_from_app_src(&entry_path.join("src"))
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
                app: app_name,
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

    #[test]
    fn parse_app_tuple_name_quoted_atom_hyphenated() {
        // Erlang quoted atom with a hyphen -- valid but rejected by unquoted path.
        let src = "{application, 'My-App', [{vsn, \"1.0.0\"}]}.\n";
        assert_eq!(parse_app_tuple_name(src), Some("My-App".to_string()));
    }

    #[test]
    fn parse_app_tuple_name_quoted_atom_at_sign() {
        // Quoted atom with '@' -- another character outside unquoted range.
        let src = "{application, 'my_app@host', [{vsn, \"1.0.0\"}]}.\n";
        assert_eq!(parse_app_tuple_name(src), Some("my_app@host".to_string()));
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
    fn detect_rebar3_multi_app_via_project_app_dirs_key_no_dir() {
        // project_app_dirs key present, no apps/ dir -- multi-app but no children.
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("rebar.config"),
            "{project_app_dirs, [\"apps/*\"]}.\n",
        )
        .unwrap();

        let project = detect_rebar3(dir.path()).unwrap().unwrap();
        assert!(project.apps.is_empty());
    }

    // sniff_multi_app comment-skip (F-0005 issue 1) ---------------------------

    #[test]
    fn sniff_multi_app_commented_project_app_dirs_not_multi() {
        // A `%`-commented `project_app_dirs` line must NOT trigger multi-app
        // detection.  Mirror of the comment-skip in parse_app_tuple_name.
        let dir = tempfile::tempdir().unwrap();
        // No apps/ dir, so the is_dir() fallback also returns false.
        assert!(!sniff_multi_app(
            dir.path(),
            "% {project_app_dirs, [\"apps/*\"]}.\n{erl_opts, [debug_info]}.\n"
        ));
    }

    // parse_app_tuple_name: escaped-quote handling (F-0006) -------------------

    #[test]
    fn parse_app_tuple_name_quoted_atom_escaped_single_quote() {
        // Erlang quoted atom containing an escaped single-quote:
        // `'It\'s_Mine'` is the atom `It's_Mine`.
        let src = "{application, 'It\\'s_Mine', [{vsn, \"1.0.0\"}]}.\n";
        assert_eq!(parse_app_tuple_name(src), Some("It's_Mine".to_string()));
    }
}
