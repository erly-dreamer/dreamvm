//! Mix project detection (`mix.exs`).
//!
//! Recognises single-app and umbrella Mix projects. Does not invoke Mix or
//! Elixir; all discovery is filesystem + heuristic string scan of `mix.exs`.
//!
//! ## App name heuristic
//!
//! We scan `mix.exs` for a line containing `app: :<name>`. Mix project
//! names are Elixir atoms; the canonical form is `app: :my_app`.  After
//! the colon we grab the contiguous alphanumeric/underscore token. If not
//! found we fall back to the directory name.
//!
//! ## Umbrella detection heuristic
//!
//! Either `apps_path:` appearing on a non-comment line in `mix.exs` OR an
//! `apps/` subdirectory existing at the project root is sufficient.
//!
//! ## Source and BEAM dirs
//!
//! Single-app:
//!   source roots = `["lib"]`
//!   beam dirs    = `["_build/dev/lib/<app>/ebin"]`
//!
//! Umbrella:
//!   source roots = one `SourceRoot` per subdirectory of `apps/`
//!   beam dirs    = one `BeamDir` per subdirectory of `apps/`, named
//!                  `_build/dev/lib/<dir_name>/ebin` (Mix uses the
//!                  filesystem directory name in the build tree).

use std::path::Path;

use crate::error::{ProjectError, io_err};
use crate::types::{App, BeamDir, BuildTool, Project, SourceRoot};

/// Detect a Mix project at `root`.
///
/// Returns `Ok(Some(project))` when `mix.exs` is present.
/// Returns `Ok(None)` when `mix.exs` is absent (not a Mix project).
/// Returns `Err(_)` when `mix.exs` is present but cannot be read.
pub fn detect_mix(root: &Path) -> Result<Option<Project>, ProjectError> {
    let mix_exs = root.join("mix.exs");
    if !mix_exs.is_file() {
        return Ok(None);
    }

    let content = std::fs::read_to_string(&mix_exs).map_err(|e| io_err(mix_exs.clone(), e))?;

    let is_umbrella = sniff_umbrella(root, &content);

    let project = if is_umbrella {
        load_umbrella(root)?
    } else {
        load_single_app(root, &content)?
    };

    Ok(Some(project))
}

// -- internal helpers ---------------------------------------------------------

/// Umbrella if `apps_path:` with a non-`nil` value appears on a non-comment
/// line in `mix.exs` OR an `apps/` subdirectory exists at the project root.
///
/// Mix's `umbrella?/1` tests `config[:apps_path] != nil`; an explicit
/// `apps_path: nil` is therefore NOT an umbrella project.
///
/// Lines whose first non-whitespace character is `#` (Elixir line comments)
/// are excluded so a commented-out `# apps_path: "custom_apps"` in a
/// single-app project does not trigger a false umbrella detection.
fn sniff_umbrella(root: &Path, content: &str) -> bool {
    // A non-nil `apps_path:` value is a non-whitespace token that is not
    // the bare atom `nil`.  We accept anything that is not `nil` (or absent).
    let has_apps_path_key = content
        .lines()
        .filter(|l| !l.trim_start().starts_with('#'))
        .any(|l| {
            if let Some(idx) = l.find("apps_path:") {
                let after = l[idx + "apps_path:".len()..].trim_start();
                // Reject the bare `nil` atom as the value.  Accept everything
                // else (a string path, another atom, etc.).
                !after.is_empty() && !after.starts_with("nil")
            } else {
                false
            }
        });
    has_apps_path_key || root.join("apps").is_dir()
}

/// Extract the app atom literal from `mix.exs` content.
///
/// Scans each line for the substring `app: :`. After the colon we accept:
///
/// - The contiguous alphanumeric/underscore token (`app: :my_app,`,
///   `app: :my_app]`) -- the conventional shape.
/// - A double-quoted atom (`app: :"my-app",`) -- the non-standard but
///   syntactically valid hyphenated form.
///
/// Two structural guards are applied to reduce common false matches:
///
/// 1. **Line-comment stripping.** Each line is truncated at the first `#`
///    character.  Elixir treats `#` as a comment delimiter outside strings;
///    this removes `app: :old` from inline comment tails.  Residual gap:
///    `"string with # app: :x"` -- string boundaries are not tracked; this is
///    an acceptable heuristic limit for a substring scanner.
///
/// 2. **Curly-brace depth.** A running count of `{` / `}` depth is maintained
///    as we scan the line.  An `app: :` found inside curly braces (depth > 0)
///    is nested in a tuple -- the shape a dependency option takes, e.g.
///    `{:dep, "~> 1.0", app: :other}`.  The project-level `app:` key is part
///    of the keyword list returned by `project/0`, which uses `[...]` not
///    `{...}`, so it appears at curly-brace depth 0.
///    Square-bracket depth is intentionally NOT tracked; `[app: :my_app]`
///    (the project keyword-list form) must be accepted at `[` depth 1.
///    The depth counter does NOT cross line boundaries; a multi-line dep block
///    opening on a prior line is a residual gap.
///
/// Lines whose first non-whitespace character is `#` (Elixir line comments)
/// are skipped entirely.
///
/// Returns `None` when the pattern is absent (caller falls back to dir name).
fn sniff_app_name(content: &str) -> Option<String> {
    for line in content.lines() {
        if line.trim_start().starts_with('#') {
            continue;
        }

        // Strip inline comment: everything from the first `#` onward.
        let effective = match line.find('#') {
            Some(pos) => &line[..pos],
            None => line,
        };

        // Scan the effective portion, tracking curly-brace depth.
        let mut brace_depth: usize = 0;
        let mut remaining = effective;
        while let Some(idx) = remaining.find("app: :") {
            // Update brace depth from the characters before this match.
            for ch in remaining[..idx].chars() {
                match ch {
                    '{' => brace_depth = brace_depth.saturating_add(1),
                    '}' => brace_depth = brace_depth.saturating_sub(1),
                    _ => {}
                }
            }

            // Only accept `app: :` outside curly-brace context (depth == 0).
            // This rejects `{:dep, "~> 1.0", app: :other}` patterns.
            if brace_depth == 0 {
                let after_colon = &remaining[idx + "app: :".len()..];
                if let Some(rest) = after_colon.strip_prefix('"') {
                    if let Some(end) = rest.find('"') {
                        let name = &rest[..end];
                        if !name.is_empty() {
                            return Some(name.to_string());
                        }
                    }
                    // Malformed or empty quoted atom -- keep scanning.
                    remaining = &remaining[idx + "app: :".len()..];
                    continue;
                }
                let name: String = after_colon
                    .chars()
                    .take_while(|c| c.is_alphanumeric() || *c == '_')
                    .collect();
                if !name.is_empty() {
                    return Some(name);
                }
            }

            // Advance past this occurrence and continue scanning the line.
            remaining = &remaining[idx + "app: :".len()..];
        }
    }
    None
}

/// Resolve the project name from `mix.exs` content or the directory name.
///
/// Returns `Err(MixAppNameUnknown)` only when both heuristics fail (i.e.
/// no `app:` atom literal found AND the directory name is non-UTF-8).
fn resolve_name(root: &Path, content: &str) -> Result<String, ProjectError> {
    if let Some(name) = sniff_app_name(content) {
        return Ok(name);
    }
    dir_name_str(root).ok_or_else(|| ProjectError::MixAppNameUnknown {
        root: root.to_path_buf(),
    })
}

/// Return the last component of `path` as a `String`, or `None` if it is
/// not valid UTF-8.
fn dir_name_str(path: &Path) -> Option<String> {
    path.file_name()?.to_str().map(str::to_string)
}

fn load_single_app(root: &Path, content: &str) -> Result<Project, ProjectError> {
    let name = resolve_name(root, content)?;

    // Mix's default `erlc_paths` is `["src"]`, so Mix projects with Erlang
    // sources in `src/` (NIFs, performance-critical code, etc.) are common.
    // Emit `src/` alongside `lib/` when the directory exists.
    let mut source_roots = vec![SourceRoot {
        path: root.join("lib"),
        app: Some(name.clone()),
    }];
    if root.join("src").is_dir() {
        source_roots.push(SourceRoot {
            path: root.join("src"),
            app: Some(name.clone()),
        });
    }

    Ok(Project {
        name: name.clone(),
        root: root.to_path_buf(),
        build_tool: BuildTool::Mix,
        apps: vec![App {
            name: name.clone(),
            root: root.to_path_buf(),
        }],
        deps: Vec::new(),
        source_roots,
        beam_dirs: vec![BeamDir {
            path: root
                .join("_build")
                .join("dev")
                .join("lib")
                .join(&name)
                .join("ebin"),
            app: Some(name),
        }],
        gleam_artefact_dirs: Vec::new(),
    })
}

fn load_umbrella(root: &Path) -> Result<Project, ProjectError> {
    let apps_dir = root.join("apps");

    // Attempt to read the root mix.exs for the umbrella project name.
    // Fallback to dir name; errors on non-UTF-8 directory name.
    let mix_exs = root.join("mix.exs");
    let umbrella_name: String = if mix_exs.is_file() {
        let content = std::fs::read_to_string(&mix_exs).map_err(|e| io_err(mix_exs.clone(), e))?;
        // Umbrella mix.exs rarely declares `app:` (it's not an OTP app), so
        // fall back to directory name.
        sniff_app_name(&content)
            .or_else(|| dir_name_str(root))
            .ok_or_else(|| ProjectError::MixAppNameUnknown {
                root: root.to_path_buf(),
            })?
    } else {
        dir_name_str(root).ok_or_else(|| ProjectError::MixAppNameUnknown {
            root: root.to_path_buf(),
        })?
    };

    let mut apps = Vec::new();
    let mut source_roots = Vec::new();
    let mut beam_dirs = Vec::new();

    // If the `apps/` directory does not exist yet (e.g. fresh checkout before
    // first build), return a valid umbrella with no child apps.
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
                None => continue, // skip non-UTF-8 dir names in umbrella apps
            };
            if dir_str.starts_with('.') {
                continue;
            }

            // Try to sniff the app name from the child mix.exs; fall back to
            // directory name. We do not propagate child-read errors: if the
            // child mix.exs is unreadable, we fall back to the directory name.
            let app_mix_exs = entry_path.join("mix.exs");
            let child_name: String = app_mix_exs
                .is_file()
                .then(|| {
                    std::fs::read_to_string(&app_mix_exs)
                        .ok()
                        .and_then(|c| sniff_app_name(&c))
                })
                .flatten()
                .unwrap_or_else(|| dir_str.clone());

            apps.push(App {
                name: child_name.clone(),
                root: entry_path.clone(),
            });

            source_roots.push(SourceRoot {
                path: entry_path.join("lib"),
                app: Some(child_name.clone()),
            });
            // Mix's default `erlc_paths` includes `src/`; emit it when present.
            if entry_path.join("src").is_dir() {
                source_roots.push(SourceRoot {
                    path: entry_path.join("src"),
                    app: Some(child_name.clone()),
                });
            }

            // Mix uses the filesystem directory name under `apps/` for the
            // build tree, not the atom name from `mix.exs`.
            beam_dirs.push(BeamDir {
                path: root
                    .join("_build")
                    .join("dev")
                    .join("lib")
                    .join(&dir_str)
                    .join("ebin"),
                app: Some(child_name),
            });
        }
    }

    Ok(Project {
        name: umbrella_name,
        root: root.to_path_buf(),
        build_tool: BuildTool::Mix,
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

    // sniff_app_name -----------------------------------------------------------

    #[test]
    fn sniff_app_name_basic() {
        let src = "defmodule MyApp.MixProject do\n  def project do\n    [\n      app: :my_app,\n      version: \"0.1.0\",\n    ]\n  end\nend\n";
        assert_eq!(sniff_app_name(src), Some("my_app".to_string()));
    }

    #[test]
    fn sniff_app_name_no_trailing_comma() {
        let src = "    app: :hello_world\n";
        assert_eq!(sniff_app_name(src), Some("hello_world".to_string()));
    }

    #[test]
    fn sniff_app_name_missing() {
        let src = "defmodule X do\nend\n";
        assert_eq!(sniff_app_name(src), None);
    }

    #[test]
    fn sniff_app_name_inline_bracket() {
        // `[app: :my_app, version: ...]` form.
        let src = "    [app: :inline_app, version: \"0.1.0\"]\n";
        assert_eq!(sniff_app_name(src), Some("inline_app".to_string()));
    }

    #[test]
    fn sniff_app_name_quoted_hyphenated() {
        // Non-standard but syntactically valid: `:"my-app"` admits
        // characters bare-atom syntax does not (hyphen, dot, etc.).
        let src = "      app: :\"my-app\",\n";
        assert_eq!(sniff_app_name(src), Some("my-app".to_string()));
    }

    #[test]
    fn sniff_app_name_quoted_empty_falls_through() {
        let src = "      app: :\"\",\n";
        assert_eq!(sniff_app_name(src), None);
    }

    #[test]
    fn sniff_app_name_comment_before_real_declaration() {
        // A commented-out `# app: :deprecated_app` must not shadow the real
        // `app: :real_app` below it.
        let src = "# app: :deprecated_app\ndefmodule MyApp.MixProject do\n  def project do\n    [app: :real_app, version: \"0.1.0\"]\n  end\nend\n";
        assert_eq!(sniff_app_name(src), Some("real_app".to_string()));
    }

    #[test]
    fn sniff_app_name_only_comment_returns_none() {
        // Only a comment line -- no live declaration -- must return None.
        let src = "# app: :ghost_app\ndefmodule X do\nend\n";
        assert_eq!(sniff_app_name(src), None);
    }

    // sniff_umbrella -----------------------------------------------------------

    #[test]
    fn sniff_umbrella_via_apps_path() {
        let dir = tempfile::tempdir().unwrap();
        assert!(sniff_umbrella(dir.path(), "apps_path: \"apps\""));
    }

    #[test]
    fn sniff_umbrella_apps_path_commented_out_not_umbrella() {
        // A commented-out `# apps_path: "custom_apps"` must not trigger
        // umbrella detection on a plain single-app project.
        let dir = tempfile::tempdir().unwrap();
        assert!(!sniff_umbrella(
            dir.path(),
            "# apps_path: \"custom_apps\"  # planning to move to umbrella\ndefmodule MyApp.MixProject do\n  def project do\n    [app: :my_app, version: \"0.1.0\"]\n  end\nend\n"
        ));
    }

    #[test]
    fn sniff_umbrella_via_apps_dir() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir(dir.path().join("apps")).unwrap();
        assert!(sniff_umbrella(dir.path(), ""));
    }

    #[test]
    fn sniff_not_umbrella() {
        let dir = tempfile::tempdir().unwrap();
        assert!(!sniff_umbrella(dir.path(), "[app: :my_app]"));
    }

    #[test]
    fn sniff_umbrella_apps_path_nil_is_not_umbrella() {
        // Mix's umbrella?/1 checks config[:apps_path] != nil.
        // `apps_path: nil` must NOT trigger umbrella detection.
        let dir = tempfile::tempdir().unwrap();
        assert!(!sniff_umbrella(dir.path(), "apps_path: nil"));
    }

    // sniff_app_name: inline comment guard ----------------------------------

    #[test]
    fn sniff_app_name_inline_comment_ignored() {
        // The `# app: :old_name` after the `#` is a comment in Elixir.
        // Only the part before `#` is live code; no app: key is present.
        let src = "[version: \"0.1.0\"] # app: :old_name\n";
        assert_eq!(sniff_app_name(src), None);
    }

    #[test]
    fn sniff_app_name_real_key_before_inline_comment() {
        // The real key appears before the `#`; the text after is a comment.
        let src = "  app: :real_app,  # was :old_app\n";
        assert_eq!(sniff_app_name(src), Some("real_app".to_string()));
    }

    // sniff_app_name: brace-depth guard (F-0001 / F-0004) -------------------

    #[test]
    fn sniff_app_name_skips_app_key_inside_dep_tuple() {
        // `app: :wrong_dep` is nested inside a `{...}` dep tuple.
        // The real `app: :real_app` is at the top level (depth 0).
        let src = "  deps: [{:foo, \"~> 1.0\", app: :wrong_dep}]\n  app: :real_app\n";
        assert_eq!(sniff_app_name(src), Some("real_app".to_string()));
    }

    #[test]
    fn sniff_app_name_skips_app_in_string_via_brace_depth() {
        // An `app: :x` that happens to appear at depth 0 but inside a string
        // literal is a residual gap (string-boundary awareness is out of scope
        // for this heuristic).  This test documents the inline-comment guard
        // only: `# app: :old` is stripped and the live key is found.
        let src = "  app: :live_app  # doc: app: :old\n";
        assert_eq!(sniff_app_name(src), Some("live_app".to_string()));
    }

    // detect_mix ---------------------------------------------------------------

    #[test]
    fn detect_mix_absent() {
        let dir = tempfile::tempdir().unwrap();
        assert!(detect_mix(dir.path()).unwrap().is_none());
    }

    #[test]
    fn detect_mix_single_app_explicit_name() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("mix.exs"),
            "defmodule MyApp.MixProject do\n  def project do\n    [app: :my_app, version: \"0.1.0\"]\n  end\nend\n",
        )
        .unwrap();

        let project = detect_mix(dir.path()).unwrap().unwrap();
        assert_eq!(project.name, "my_app");
        assert_eq!(project.build_tool, BuildTool::Mix);
        assert_eq!(project.apps.len(), 1);
        assert_eq!(project.apps[0].name, "my_app");
        assert_eq!(project.source_roots.len(), 1);
        assert_eq!(project.source_roots[0].path, dir.path().join("lib"));
        assert_eq!(project.beam_dirs.len(), 1);
        assert_eq!(
            project.beam_dirs[0].path,
            dir.path()
                .join("_build")
                .join("dev")
                .join("lib")
                .join("my_app")
                .join("ebin")
        );
    }

    #[test]
    fn detect_mix_single_app_fallback_dir_name() {
        // Empty mix.exs -- app name falls back to directory name.
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("mix.exs"), "").unwrap();
        let project = detect_mix(dir.path()).unwrap().unwrap();
        assert_eq!(project.apps.len(), 1);
        // The tempdir name may be arbitrary; just verify it is non-empty.
        assert!(!project.apps[0].name.is_empty());
    }

    #[test]
    fn detect_mix_umbrella_via_apps_path_no_apps_dir() {
        // apps_path: key present but apps/ dir missing -- valid umbrella
        // with no child apps discovered.
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("mix.exs"),
            "defmodule Umbrella.MixProject do\n  def project do\n    [apps_path: \"apps\"]\n  end\nend\n",
        )
        .unwrap();

        let project = detect_mix(dir.path()).unwrap().unwrap();
        assert_eq!(project.build_tool, BuildTool::Mix);
        assert!(project.apps.is_empty());
    }

    #[test]
    fn detect_mix_umbrella_with_apps() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("mix.exs"),
            "defmodule Umbrella.MixProject do\n  def project do\n    [apps_path: \"apps\"]\n  end\nend\n",
        )
        .unwrap();

        for app in &["alpha", "bravo"] {
            let app_dir = dir.path().join("apps").join(app);
            std::fs::create_dir_all(&app_dir).unwrap();
            std::fs::write(
                app_dir.join("mix.exs"),
                format!(
                    "defmodule {cap}.MixProject do\n  def project do\n    [app: :{app}, version: \"0.1.0\"]\n  end\nend\n",
                    cap = app.chars().next().unwrap().to_uppercase().collect::<String>() + &app[1..]
                ),
            )
            .unwrap();
        }

        let project = detect_mix(dir.path()).unwrap().unwrap();
        assert_eq!(project.apps.len(), 2);
        let names: Vec<&str> = project.apps.iter().map(|a| a.name.as_str()).collect();
        assert!(names.contains(&"alpha"));
        assert!(names.contains(&"bravo"));
        assert_eq!(project.source_roots.len(), 2);
        assert_eq!(project.beam_dirs.len(), 2);

        let beam_paths: Vec<_> = project.beam_dirs.iter().map(|b| &b.path).collect();
        let expected_alpha = dir
            .path()
            .join("_build")
            .join("dev")
            .join("lib")
            .join("alpha")
            .join("ebin");
        assert!(beam_paths.contains(&&expected_alpha));
    }

    #[test]
    fn detect_mix_single_app_with_src_dir() {
        // A Mix project with both `lib/` (Elixir) and `src/` (Erlang/NIF)
        // should report both as source roots. Mix's default erlc_paths is
        // ["src"]; .erl files in src/ are invisible without this.
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("mix.exs"),
            "defmodule MyNif.MixProject do\n  def project do\n    [app: :my_nif, version: \"0.1.0\"]\n  end\nend\n",
        )
        .unwrap();
        std::fs::create_dir(dir.path().join("lib")).unwrap();
        std::fs::create_dir(dir.path().join("src")).unwrap();

        let project = detect_mix(dir.path()).unwrap().unwrap();
        assert_eq!(project.name, "my_nif");
        // Both lib/ and src/ must appear as source roots.
        let root_paths: Vec<_> = project.source_roots.iter().map(|r| &r.path).collect();
        assert!(
            root_paths.iter().any(|p| p.ends_with("lib")),
            "expected lib/ in source roots"
        );
        assert!(
            root_paths.iter().any(|p| p.ends_with("src")),
            "expected src/ in source roots"
        );
        assert_eq!(project.source_roots.len(), 2);
        // All source roots belong to the app.
        assert!(
            project
                .source_roots
                .iter()
                .all(|r| r.app.as_deref() == Some("my_nif"))
        );
    }
}
